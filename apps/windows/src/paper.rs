use std::{cell::Cell, rc::Rc, sync::Arc};

use gpui::{prelude::*, *};
use image::{Frame, RgbaImage};
use pdf_reader::PdfRect;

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
    pub tile_requested: Option<(f64, PdfRect)>,
    original: Option<RgbaImage>,
    bitmap: Option<Arc<RenderImage>>,
    tile: Option<(Arc<RenderImage>, PdfRect)>,
}

fn raster(image: &RgbaImage, angle: i32) -> Arc<RenderImage> {
    let mut image = match angle {
        90 => image::imageops::rotate90(image),
        180 => image::imageops::rotate180(image),
        270 => image::imageops::rotate270(image),
        _ => image.clone(),
    };
    for pixel in image.pixels_mut() {
        pixel.0.swap(0, 2); // GPUI's render images use BGRA.
    }
    Arc::new(RenderImage::new([Frame::new(image)]))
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
            tile_requested: None,
            original: None,
            bitmap: None,
            tile: None,
        }
    }

    pub fn set_page(&mut self, png: &[u8], size: (f64, f64)) {
        self.page = (size.0 as f32, size.1 as f32);
        self.original = image::load_from_memory_with_format(png, image::ImageFormat::Png)
            .ok()
            .map(|image| image.into_rgba8());
        self.bitmap = self
            .original
            .as_ref()
            .map(|image| raster(image, self.angle));
        self.tile = None;
        self.tile_requested = None;
        self.selection = None;
        self.pan = point(px(0.), px(0.));
    }

    pub fn rotate(&mut self, degrees: i32) {
        self.angle = (self.angle + degrees).rem_euclid(360);
        self.bitmap = self
            .original
            .as_ref()
            .map(|image| raster(image, self.angle));
        self.tile = None;
        self.tile_requested = None;
        self.pan = point(px(0.), px(0.));
    }

    pub fn ready(&self) -> bool {
        self.bitmap.is_some()
    }

    pub fn set_tile(&mut self, png: &[u8], rect: PdfRect) {
        self.tile = image::load_from_memory_with_format(png, image::ImageFormat::Png)
            .ok()
            .map(|image| (raster(&image.into_rgba8(), self.angle), rect));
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

    pub fn tile_request(&self, device_scale: f32) -> Option<(f64, PdfRect)> {
        let bounds = self.bounds.get()?;
        let projection = self.projection_for(bounds);
        let (w, h) = self.page;
        let scale = projection.scale * device_scale;
        if !self.ready() || scale <= (2048. / w.max(h)).min(3.) * 1.12 {
            return None;
        }
        let (x0, y0) = projection.to_pdf(bounds.origin);
        let (x1, y1) = projection.to_pdf(bounds.bottom_right());
        let x = x0.min(x1).clamp(0., f64::from(w));
        let y = y0.min(y1).clamp(0., f64::from(h));
        let width = x0.max(x1).clamp(0., f64::from(w)) - x;
        let height = y0.max(y1).clamp(0., f64::from(h)) - y;
        (width >= 1. && height >= 1.).then_some((
            f64::from(scale),
            PdfRect {
                x,
                y,
                width,
                height,
            },
        ))
    }

    pub fn surface(&self, selection: Vec<PdfRect>) -> impl IntoElement + use<> {
        let saved_bounds = self.bounds.clone();
        let bitmap = self.bitmap.clone();
        let tile = self.tile.clone();
        let search = self.search.clone();
        let (page, zoom, angle, pan) = (self.page, self.zoom, self.angle, self.pan);

        canvas(
            move |bounds, _, _| {
                saved_bounds.set(Some(bounds));
                projection(bounds, page, zoom, angle, pan)
            },
            move |bounds, position, window, _| {
                if let Some(image) = bitmap {
                    let dest = position.rect(PdfRect {
                        x: 0.,
                        y: 0.,
                        width: page.0.into(),
                        height: page.1.into(),
                    });
                    window.paint_quad(fill(dest, white()));
                    let _ = window.paint_image(bounds, dest, Corners::default(), image, 0, false);
                }
                if let Some((image, rect)) = tile {
                    let _ = window.paint_image(
                        bounds,
                        position.rect(rect),
                        Corners::default(),
                        image,
                        0,
                        false,
                    );
                }
                for &mark in search.iter() {
                    window.paint_quad(fill(position.rect(mark), rgba(0xffcb456b)));
                }
                for mark in selection {
                    window.paint_quad(fill(position.rect(mark), rgba(0x4099f765)));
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
