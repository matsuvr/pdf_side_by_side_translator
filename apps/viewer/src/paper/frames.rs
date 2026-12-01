use std::{
    collections::VecDeque,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Arc,
    thread,
};

use async_channel::{Receiver, Sender, bounded};
use gpui::{Bounds, Pixels, RenderImage, Window};
use image::{Frame, RgbaImage};
use pdf_reader::{Document, PageRenderer, PdfRect};

use super::Projection;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Request {
    page: u32,
    angle: i32,
    scale: f64,
    rect: PdfRect,
}

impl Request {
    pub(super) fn visible(
        page: u32,
        position: Projection,
        bounds: Bounds<Pixels>,
        device_scale: f32,
    ) -> Option<Self> {
        let (w, h) = position.page;
        let scale = f64::from(position.scale * device_scale);
        if page == 0 || w <= 0. || h <= 0. || !scale.is_finite() || scale <= 0. {
            return None;
        }
        let (x0, y0) = position.to_pdf(bounds.origin);
        let (x1, y1) = position.to_pdf(bounds.bottom_right());
        // Snap to blocks of device pixels so short pans can reuse the uploaded region.
        let span = |a: f64, b: f64, limit: f32| {
            let block = 128. / scale;
            let lo = ((a.min(b) / block).floor() * block).clamp(0., limit.into());
            let hi = ((a.max(b) / block).ceil() * block).clamp(0., limit.into());
            (lo, hi - lo)
        };
        let (x, width) = span(x0, x1, w);
        let (y, height) = span(y0, y1, h);
        (width > 0. && height > 0.).then_some(Self {
            page,
            angle: position.angle,
            scale,
            rect: PdfRect {
                x,
                y,
                width,
                height,
            },
        })
    }

    fn render(self, renderer: &PageRenderer<'_>) -> Result<Arc<RenderImage>, String> {
        profiling::scope!("PDF raster and BGRA conversion");
        let mut raw =
            renderer.render((self.page - 1) as usize, self.rect, self.scale, self.angle)?;
        // GPUI uploads BGRA. Transfer ownership of the raster buffer into its frame.
        for pixel in raw.rgba.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        let buffer = RgbaImage::from_raw(raw.width, raw.height, raw.rgba).unwrap();
        Ok(Arc::new(RenderImage::new([Frame::new(buffer)])))
    }
}

type Reply = (Request, Result<Arc<RenderImage>, String>);

struct RasterSession {
    doc: Arc<Document>,
    jobs: Receiver<Option<Request>>,
    replies: Sender<Reply>,
}

struct RasterThread {
    sessions: Sender<RasterSession>,
    handle: thread::JoinHandle<()>,
}

impl RasterThread {
    fn start() -> std::io::Result<Self> {
        let (sessions, rx) = bounded::<RasterSession>(1);
        let handle = thread::Builder::new()
            .name("pdf-raster".into())
            .spawn(move || {
                profiling::register_thread!("pdf-raster");
                while let Ok(session) = rx.recv_blocking() {
                    let renderer = session.doc.renderer();
                    while let Ok(job) = session.jobs.recv_blocking() {
                        if session.jobs.is_closed() {
                            break;
                        }
                        let Some(job) = job else {
                            continue;
                        };
                        let result = catch_unwind(AssertUnwindSafe(|| job.render(&renderer)))
                            .unwrap_or_else(|_| Err("ページを描画できません。".into()));
                        if session.replies.force_send((job, result)).is_err() {
                            break;
                        }
                    }
                }
            })?;
        Ok(Self { sessions, handle })
    }
}

#[derive(Default)]
pub(super) struct Frames {
    worker: Option<RasterThread>,
    jobs: Option<Sender<Option<Request>>>,
    wanted: Option<Request>,
    images: VecDeque<(Request, Arc<RenderImage>)>,
    error: Option<String>,
}

impl Frames {
    pub(super) fn start(&mut self, doc: Arc<Document>) -> Receiver<Reply> {
        let (send, jobs) = bounded(1);
        let (replies, receive) = bounded(1);
        if self.worker.is_none() {
            match RasterThread::start() {
                Ok(worker) => self.worker = Some(worker),
                Err(error) => {
                    self.error = Some(format!("描画処理を開始できません。{error}"));
                    return receive;
                }
            }
        }
        let session = RasterSession { doc, jobs, replies };
        if self
            .worker
            .as_ref()
            .unwrap()
            .sessions
            .force_send(session)
            .is_ok()
        {
            self.jobs = Some(send);
        } else {
            self.error = Some("描画処理が停止しました。".into());
        }
        receive
    }

    pub(super) fn clear(&mut self, window: &mut Window) {
        self.jobs.take();
        self.wanted = None;
        self.error = None;
        for (_, image) in self.images.drain(..) {
            let _ = window.drop_image(image);
        }
    }

    pub(super) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    #[cfg(all(windows, feature = "bench-support"))]
    pub(super) fn has_exact_image(&self, request: Request) -> bool {
        self.images.front().is_some_and(|(key, _)| *key == request)
    }

    pub(super) fn prepare(&mut self, request: Request) -> Option<(PdfRect, Arc<RenderImage>)> {
        let jobs = self.jobs.as_ref()?;
        if self.wanted != Some(request) {
            self.wanted = Some(request);
            self.error = None;
            if let Some(i) = self.images.iter().position(|(key, _)| *key == request) {
                let hit = self.images.remove(i).unwrap();
                self.images.push_front(hit);
                // A cache hit can also supersede a miss still waiting for the worker.
                if !jobs.is_empty() {
                    let _ = jobs.force_send(None);
                }
            } else if jobs.force_send(Some(request)).is_err() {
                self.error = Some("描画処理が停止しました。".into());
            }
        }
        // Keep the same page visible under the new projection until its sharper raster arrives.
        self.images
            .iter()
            .find(|(key, _)| key.page == request.page && key.angle == request.angle)
            .map(|(key, image)| (key.rect, image.clone()))
    }

    pub(super) fn accept(
        &mut self,
        request: Request,
        result: Result<Arc<RenderImage>, String>,
        window: &mut Window,
    ) -> bool {
        profiling::scope!("Paper::accept raster");
        if self.wanted != Some(request) {
            return false;
        }
        match result {
            Ok(_) if self.images.front().is_some_and(|(key, _)| *key == request) => return false,
            Ok(image) => {
                self.images.push_front((request, image));
                let mut bytes: usize = self
                    .images
                    .iter()
                    .map(|(_, image)| image.as_bytes(0).unwrap().len())
                    .sum();
                while self.images.len() > 8 || bytes > 64 * 1024 * 1024 {
                    let (_, oldest) = self.images.pop_back().unwrap();
                    bytes -= oldest.as_bytes(0).unwrap().len();
                    let _ = window.drop_image(oldest);
                }
            }
            Err(reason) => self.error = Some(reason),
        }
        true
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        self.jobs.take();
        if let Some(RasterThread { sessions, handle }) = self.worker.take() {
            drop(sessions);
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size};

    #[test]
    fn zoom_requests_only_visible_device_pixels_and_reuses_resident_images() {
        let position = Projection {
            origin: point(px(-500.), px(-700.)),
            scale: 10.,
            angle: 0,
            page: (612., 792.),
        };
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(400.), px(600.)));
        let request = Request::visible(1, position, bounds, 2.).unwrap();
        assert_eq!(request.scale, 20.);
        assert!(request.rect.x <= 50. && request.rect.y <= 70.);
        assert!(request.rect.x + request.rect.width >= 90.);
        assert!(request.rect.y + request.rect.height >= 130.);
        assert!(request.rect.width * request.scale <= 800. + 256.);
        assert!(request.rect.height * request.scale <= 1200. + 256.);

        let (send, jobs) = bounded(1);
        let mut frames = Frames::default();
        frames.jobs = Some(send);
        let image = Arc::new(RenderImage::new([Frame::new(RgbaImage::new(1, 1))]));
        frames.images.push_front((request, image.clone()));
        let next = Request { page: 2, ..request };
        let last = Request { page: 3, ..request };
        assert!(frames.prepare(next).is_none());
        assert!(frames.prepare(last).is_none());
        assert_eq!(jobs.try_recv().unwrap(), Some(last));
        assert!(frames.prepare(next).is_none());
        assert!(Arc::ptr_eq(&frames.prepare(request).unwrap().1, &image));
        assert_eq!(jobs.try_recv().unwrap(), None);
    }
}
