mod frames;

use frames::{Frames, Request};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

use gpui::{prelude::*, *};
use pdf_reader::{Document, PdfRect};
#[cfg(windows)]
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
#[cfg(windows)]
use windows::Win32::{Foundation::HWND, Graphics::Gdi::InvalidateRect};

#[cfg(windows)]
fn wake_paint(window: &Window) {
    if let Ok(handle) = HasWindowHandle::window_handle(window)
        && let RawWindowHandle::Win32(handle) = handle.as_raw()
    {
        unsafe {
            let _ = InvalidateRect(Some(HWND(handle.hwnd.get() as _)), None, false);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Zoom {
    Page,
    Width,
    Manual(f32),
}

#[derive(Clone, Copy, Debug)]
pub struct Projection {
    pub origin: Point<Pixels>,
    pub scale: f32,
    pub angle: i32,
    pub page: (f32, f32),
}

impl Projection {
    pub fn to_pdf(self, position: Point<Pixels>) -> (f64, f64) {
        let (w, h) = self.page;
        let x = f32::from(position.x - self.origin.x) / self.scale;
        let y = f32::from(position.y - self.origin.y) / self.scale;
        let (x, y) = match self.angle {
            90 => (y, h - x),
            180 => (w - x, h - y),
            270 => (w - y, x),
            _ => (x, y),
        };
        (x.into(), y.into())
    }

    pub fn rect(self, rect: PdfRect) -> Bounds<Pixels> {
        let (w, h) = self.page;
        let (x, y, rw, rh) = (
            rect.x as f32,
            rect.y as f32,
            rect.width as f32,
            rect.height as f32,
        );
        let (x, y, rw, rh) = match self.angle {
            90 => (h - y - rh, x, rh, rw),
            180 => (w - x - rw, h - y - rh, rw, rh),
            270 => (y, w - x - rw, rh, rw),
            _ => (x, y, rw, rh),
        };
        Bounds::new(
            self.origin + point(px(x * self.scale), px(y * self.scale)),
            size(px(rw * self.scale), px(rh * self.scale)),
        )
    }
}

pub struct Paper {
    pub bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub page: (f32, f32),
    pub zoom: Zoom,
    pub angle: i32,
    pub pan: Point<Pixels>,
    pub selection: Option<(usize, usize)>,
    pub selecting: bool,
    pub pan_start: Option<(Point<Pixels>, Point<Pixels>)>,
    pub search: Arc<[PdfRect]>,
    page_number: u32,
    frames: Rc<RefCell<Frames>>,
    updates: Option<Task<()>>,
}

impl Paper {
    pub fn new() -> Self {
        Self {
            bounds: Rc::new(Cell::new(None)),
            page: (0., 0.),
            zoom: Zoom::Page,
            angle: 0,
            pan: point(px(0.), px(0.)),
            selection: None,
            selecting: false,
            pan_start: None,
            search: Arc::default(),
            page_number: 0,
            frames: Rc::default(),
            updates: None,
        }
    }

    pub fn set_document<T: 'static>(
        &mut self,
        doc: Option<Arc<Document>>,
        window: &mut Window,
        cx: &mut Context<T>,
    ) {
        self.updates = None;
        let mut frames = self.frames.borrow_mut();
        frames.clear(window);
        if let Some(doc) = doc {
            let replies = frames.start(doc);
            let cache = self.frames.clone();
            self.updates = Some(cx.spawn_in(window, async move |this, cx| {
                while let Ok((request, result)) = replies.recv().await {
                    if this
                        .update_in(cx, |_, window, cx| {
                            if cache.borrow_mut().accept(request, result, window) {
                                cx.notify();
                                #[cfg(windows)]
                                wake_paint(window);
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }
    }

    pub fn set_page(&mut self, page_number: u32, size: (f64, f64)) {
        self.page_number = page_number;
        self.page = (size.0 as f32, size.1 as f32);
        self.selection = None;
        self.selecting = false;
        self.pan_start = None;
        self.pan = point(px(0.), px(0.));
    }

    pub fn rotate(&mut self, degrees: i32) {
        self.angle = (self.angle + degrees).rem_euclid(360);
        self.pan = point(px(0.), px(0.));
    }

    pub fn ready(&self) -> bool {
        self.page.0 > 0. && self.page.1 > 0.
    }

    pub fn render_error(&self) -> Option<String> {
        self.frames.borrow().error().map(str::to_owned)
    }

    fn dimensions(&self) -> (f32, f32) {
        if self.angle % 180 == 0 {
            self.page
        } else {
            (self.page.1, self.page.0)
        }
    }

    fn projection_for(&self, bounds: Bounds<Pixels>) -> Projection {
        projection(bounds, self.page, self.zoom, self.angle, self.pan)
    }

    pub fn projection(&self) -> Option<Projection> {
        self.bounds.get().map(|bounds| self.projection_for(bounds))
    }

    pub fn magnification(&self) -> f32 {
        self.projection()
            .map_or(100., |projection| projection.scale * 75.)
    }

    pub fn scroll_to(&mut self, pan: Point<Pixels>) {
        if let Some(bounds) = self.bounds.get() {
            let scale = self.projection_for(bounds).scale;
            let (w, h) = self.dimensions();
            self.pan = point(
                pan.x.clamp(
                    px(0.),
                    (px(w * scale + 16.) - bounds.size.width).max(px(0.)),
                ),
                pan.y.clamp(
                    px(0.),
                    (px(h * scale + 16.) - bounds.size.height).max(px(0.)),
                ),
            );
        }
    }

    pub fn reveal(&mut self, rect: PdfRect) {
        if let Some(bounds) = self.bounds.get() {
            let projection = self.projection_for(bounds);
            let dest = projection.rect(rect);
            self.scroll_to(self.pan + (dest.center() - bounds.center()));
        }
    }

    pub fn request_frame(&self, window: &mut Window) {
        if let Some(bounds) = self.bounds.get() {
            let projection = self.projection_for(bounds);
            if let Some(request) =
                Request::visible(self.page_number, projection, bounds, window.scale_factor())
                && self.frames.borrow_mut().prepare(request).is_some()
            {
                #[cfg(windows)]
                wake_paint(window);
                #[cfg(target_os = "macos")]
                window.refresh();
            }
        }
    }

    pub fn surface(
        &self,
        selection: Vec<PdfRect>,
        comment: Arc<[PdfRect]>,
        high_contrast: bool,
    ) -> impl IntoElement + use<> {
        let saved_bounds = self.bounds.clone();
        let frames = self.frames.clone();
        let search = self.search.clone();
        let (page, zoom, angle, pan) = (self.page, self.zoom, self.angle, self.pan);
        let number = self.page_number;
        canvas(
            move |bounds, window, _| {
                profiling::scope!("Paper::prepare visible region");
                saved_bounds.set(Some(bounds));
                let position = projection(bounds, page, zoom, angle, pan);
                let frame = Request::visible(number, position, bounds, window.scale_factor())
                    .and_then(|request| {
                        let mut frames = frames.borrow_mut();
                        let frame = frames.prepare(request);
                        #[cfg(all(windows, feature = "bench-support"))]
                        if number == 1
                            && matches!(zoom, Zoom::Manual(_))
                            && frames.has_exact_image(request)
                        {
                            crate::viewer::benchmark::scroll_zoom_in_frame();
                        }
                        frame
                    });
                (position, frame)
            },
            move |bounds, (position, frame), window, _| {
                profiling::scope!("Paper::paint");
                if page.0 > 0. && page.1 > 0. {
                    let dest = position.rect(PdfRect {
                        width: page.0.into(),
                        height: page.1.into(),
                        ..Default::default()
                    });
                    window.paint_quad(fill(dest, white()));
                }
                if let Some((rect, image)) = frame {
                    let painted = window.paint_image(
                        bounds,
                        position.rect(rect),
                        Corners::default(),
                        image,
                        0,
                        false,
                    );
                    #[cfg(all(windows, feature = "bench-support"))]
                    if number == 1 && painted.is_ok() {
                        crate::viewer::benchmark::first_page_painted();
                    }
                    let _ = painted;
                }
                for &mark in search.iter() {
                    let rect = position.rect(mark);
                    if !high_contrast {
                        window.paint_quad(fill(rect, rgba(0xffcb456b)));
                    }
                    window.paint_quad(outline(rect.dilate(px(2.)), black(), BorderStyle::Dashed));
                }
                for mark in selection {
                    let rect = position.rect(mark);
                    if !high_contrast {
                        window.paint_quad(fill(rect, rgba(0x4099f765)));
                    }
                    let underline = Bounds::new(
                        point(rect.left(), rect.bottom()),
                        size(rect.size.width, px(2.)),
                    );
                    window.paint_quad(fill(underline, black()));
                }
                for &mark in comment.iter() {
                    let rect = position.rect(mark);
                    if high_contrast {
                        window.paint_quad(
                            outline(rect.dilate(px(4.)), black(), BorderStyle::Solid)
                                .border_widths(px(2.)),
                        );
                    } else if mark.width == 0. && mark.height == 0. {
                        let halo = rect.dilate(px(12.));
                        window.paint_drop_shadows(
                            halo,
                            px(12.).into(),
                            &[BoxShadow::new(px(0.), px(0.), rgba(0xffad00d0).into())
                                .blur_radius(px(9.))],
                        );
                        window.paint_quad(
                            fill(rect.dilate(px(3.)), rgba(0xe5930099)).corner_radii(px(3.)),
                        );
                    } else {
                        window.paint_quad(fill(rect.dilate(px(0.5)), rgba(0xffac006e)));
                    }
                }
            },
        )
        .absolute()
        .size_full()
    }
}

fn projection(
    bounds: Bounds<Pixels>,
    page: (f32, f32),
    mode: Zoom,
    angle: i32,
    pan: Point<Pixels>,
) -> Projection {
    let (w, h) = if angle % 180 == 0 {
        page
    } else {
        (page.1, page.0)
    };
    let available = size(
        (bounds.size.width - px(16.)).max(px(1.)),
        (bounds.size.height - px(16.)).max(px(1.)),
    );
    let by_width = f32::from(available.width) / w.max(1.);
    let by_height = f32::from(available.height) / h.max(1.);
    let scale = if w > 0. && h > 0. {
        match mode {
            Zoom::Page => by_width.min(by_height),
            Zoom::Width => by_width,
            Zoom::Manual(s) => s,
        }
    } else {
        4. / 3.
    };
    let offset = |available: Pixels, full: f32, pan: Pixels| {
        let residual = available - px(full * scale);
        if residual >= px(0.) {
            residual / 2.
        } else {
            -pan.clamp(px(0.), -residual)
        }
    };
    let origin = bounds.origin
        + point(
            px(8.) + offset(available.width, w, pan.x),
            px(8.) + offset(available.height, h, pan.y),
        );
    Projection {
        origin,
        scale,
        angle,
        page,
    }
}
