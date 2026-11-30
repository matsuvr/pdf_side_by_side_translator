//! Development-only driver for the real Windows window and reader.

use std::{
    cell::{OnceCell, RefCell},
    ffi::{OsStr, OsString},
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::profiler::{self, FrameEvent, FrameTimingCollector};
use serde_json::{Value, json};
use windows_sys::Win32::{
    Foundation::FILETIME,
    System::{
        SystemInformation::GetSystemTimePreciseAsFileTime,
        Threading::{GetCurrentProcess, GetProcessTimes},
    },
};

use super::*;

mod text;

const PAGE_COUNT: u32 = 100;
const SCROLL_EVENTS: u32 = 120;
const SCROLL_HZ: u32 = 60;
const SCROLL_STEP: f32 = 12.;
const ZOOM_PERCENT: f32 = 200.;

#[derive(Default)]
struct PaintMarks {
    first_page: Option<Instant>,
    scroll_zoom: Option<Instant>,
    ocr: Option<Instant>,
    translation: Option<Instant>,
    translation_ready: Option<Instant>,
}

thread_local! {
    static PAINT_MARKS: RefCell<Option<PaintMarks>> = const { RefCell::new(None) };
}

pub(crate) fn first_page_painted() {
    PAINT_MARKS.with_borrow_mut(|marks| {
        if let Some(marks) = marks
            && marks.first_page.is_none()
        {
            profiling::scope!("Benchmark first PDF page in frame");
            marks.first_page = Some(Instant::now());
        }
    });
}

pub(crate) fn scroll_zoom_in_frame() {
    PAINT_MARKS.with_borrow_mut(|marks| {
        if let Some(marks) = marks {
            marks.scroll_zoom.get_or_insert_with(Instant::now);
        }
    });
}

pub(super) fn text_in_frame(view: &View) {
    PAINT_MARKS.with_borrow_mut(|marks| {
        let Some(marks) = marks else { return };
        if view.phase == Phase::Paused
            && !view.ocr_language.is_empty()
            && !view.ocr_pending_language
            && !view.source.trim().is_empty()
        {
            marks.ocr.get_or_insert_with(Instant::now);
        }
        if matches!(view.phase, Phase::Translating | Phase::Ready)
            && !view.translation.trim().is_empty()
        {
            marks.translation.get_or_insert_with(|| {
                profiling::scope!("Benchmark first translated text in frame");
                Instant::now()
            });
            if view.phase == Phase::Ready {
                marks.translation_ready.get_or_insert_with(|| {
                    profiling::scope!("Benchmark completed translation in frame");
                    Instant::now()
                });
            }
        }
    });
}

pub struct Config {
    pub(super) model: PathBuf,
    pdf: PathBuf,
    scan: Option<PathBuf>,
    started: Instant,
    process_age: Duration,
    #[cfg(feature = "tracy")]
    capture: bool,
    frames: FrameTimingCollector,
    result: Rc<OnceCell<Result<Value, String>>>,
}

pub fn run(mut args: impl Iterator<Item = OsString>) -> Result<(), String> {
    let (started, process_age) = process_start()?;
    let pdf = args.next().map(PathBuf::from).filter(|path| path.is_file());
    let model = args.next().map(PathBuf::from).filter(|path| path.is_file());
    let mut scan = None;
    let mut wait = false;
    while let Some(flag) = args.next() {
        match flag.as_os_str() {
            flag if flag == OsStr::new("--scan") && scan.is_none() => {
                scan = Some(
                    args.next()
                        .map(PathBuf::from)
                        .filter(|path| path.is_file())
                        .ok_or("expected an existing scanned PDF after --scan")?,
                );
            }
            flag if flag == OsStr::new("--wait-for-tracy") && !wait => wait = true,
            _ => return Err("expected PDF MODEL [--scan PDF] [--wait-for-tracy]".into()),
        }
    }
    let pdf = pdf.ok_or("benchmark PDF file is required")?;
    let model = model.ok_or("benchmark GGUF file is required")?;
    if wait {
        wait_for_tracy()?;
    }
    let result = Rc::new(OnceCell::new());
    profiler::set_trace_enabled(true);
    PAINT_MARKS.replace(Some(PaintMarks::default()));
    let status = super::run(
        None,
        Some(Config {
            model,
            pdf,
            scan,
            started,
            process_age,
            #[cfg(feature = "tracy")]
            capture: wait,
            frames: FrameTimingCollector::new(),
            result: result.clone(),
        }),
    );
    PAINT_MARKS.replace(None);
    profiler::set_trace_enabled(false);
    status?;
    let report = result
        .get()
        .ok_or("viewer closed before benchmark completed")?
        .as_ref()
        .map_err(Clone::clone)?;
    println!("{report}");
    Ok(())
}

fn process_start() -> Result<(Instant, Duration), String> {
    let (mut creation, mut exit, mut kernel, mut user, mut now) = Default::default();
    unsafe {
        if GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        ) == 0
        {
            return Err(std::io::Error::last_os_error().to_string());
        }
        GetSystemTimePreciseAsFileTime(&mut now);
    }
    let sampled = Instant::now();
    let ticks =
        |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    let elapsed = ticks(now)
        .checked_sub(ticks(creation))
        .ok_or("system clock moved before process creation")?;
    Ok((sampled, Duration::from_nanos(elapsed * 100)))
}

#[cfg(feature = "tracy")]
fn wait_for_tracy() -> Result<(), String> {
    let start = Instant::now();
    while !profiling::tracy_client::Client::is_connected() {
        if start.elapsed() >= Duration::from_secs(20) {
            return Err("Tracy did not connect to 127.0.0.1:8086 within 20 seconds".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

#[cfg(not(feature = "tracy"))]
fn wait_for_tracy() -> Result<(), String> {
    Err("--wait-for-tracy requires the tracy Cargo feature".into())
}

pub(super) fn start(config: Config, window: WindowHandle<Viewer>, cx: &mut App) {
    let clock = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        let mut config = config;
        let report = config.measure(window, cx, &clock).await;
        #[cfg(feature = "tracy")]
        let report = report.and_then(|report| {
            if config.capture && !profiling::tracy_client::Client::is_connected() {
                return Err("Tracy disconnected before the workload finished".into());
            }
            Ok(report)
        });
        cx.update(|cx| config.finish(report, cx));
    })
    .detach();
}

impl Config {
    pub(super) fn finish(self, report: Result<Value, String>, cx: &mut App) {
        let _ = self.result.set(report);
        cx.quit();
    }

    async fn measure(
        &mut self,
        window: WindowHandle<Viewer>,
        cx: &mut AsyncApp,
        clock: &BackgroundExecutor,
    ) -> Result<Value, String> {
        let handle: AnyWindowHandle = window.into();
        let id = handle.window_id();
        let started = self.started;
        let (first, _) = self.present(id, clock, "startup", || Some(started)).await?;
        let startup = self.process_age + first.duration_since(started);
        let (width, height, scale, refresh_ns) = handle
            .update(cx, |_, window, cx| {
                let size = window.viewport_size();
                (
                    f32::from(size.width),
                    f32::from(size.height),
                    window.scale_factor(),
                    window
                        .refresh_interval(cx)
                        .map(|interval| interval.as_nanos()),
                )
            })
            .map_err(|e| e.to_string())?;

        if let Some(scan) = self.scan.take() {
            let mut report = self.measure_text(window, cx, clock, scan).await?;
            report["viewport"] = json!([width, height, scale]);
            report["display_refresh_ns"] = json!(refresh_ns);
            report["tracy"] = json!(cfg!(feature = "tracy"));
            return Ok(report);
        }

        let pdf_started = window
            .update(cx, |viewer, window, cx| {
                viewer.command(Command::Auto, window, cx);
                let started = Instant::now();
                viewer.open(self.pdf.clone(), window, cx);
                started
            })
            .map_err(|e| e.to_string())?;
        let (page, _) = self
            .present(id, clock, "first PDF page", || {
                PAINT_MARKS.with_borrow(|marks| marks.as_ref()?.first_page)
            })
            .await?;
        let position = window
            .update(cx, |viewer, window, cx| {
                if viewer.view.count != PAGE_COUNT || viewer.view.page != 1 {
                    return Err("expected page 1 of a 100-page PDF");
                }
                let bounds = viewer
                    .paper
                    .bounds
                    .get()
                    .ok_or("PDF viewport was not painted")?;
                viewer.command(Command::Zoom(Zoom::Manual(ZOOM_PERCENT / 75.)), window, cx);
                Ok(bounds.center())
            })
            .map_err(|e| e.to_string())??;
        self.present(id, clock, "scroll zoom", || {
            PAINT_MARKS.with_borrow(|marks| marks.as_ref()?.scroll_zoom)
        })
        .await?;
        self.frames.collect_unseen();

        let scroll_start = Instant::now();
        let mut last_scroll = scroll_start;
        for i in 0..SCROLL_EVENTS {
            let due = scroll_start + Duration::from_secs_f64(f64::from(i) / f64::from(SCROLL_HZ));
            clock
                .timer(due.saturating_duration_since(Instant::now()))
                .await;
            let dy = if i < SCROLL_EVENTS / 2 {
                -SCROLL_STEP
            } else {
                SCROLL_STEP
            };
            last_scroll = Instant::now();
            handle
                .update(cx, |_, window, cx| {
                    window.dispatch_event(
                        PlatformInput::Scroll(ScrollEvent {
                            position,
                            delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
                            ..Default::default()
                        }),
                        cx,
                    );
                })
                .map_err(|e| e.to_string())?;
            if i == SCROLL_EVENTS / 2 - 1 || i == SCROLL_EVENTS - 1 {
                let expected = if i == SCROLL_EVENTS - 1 {
                    0.
                } else {
                    SCROLL_STEP * (SCROLL_EVENTS / 2) as f32
                };
                let offset = window
                    .read_with(cx, |viewer, _| f32::from(viewer.paper.pan.y))
                    .map_err(|e| e.to_string())?;
                if (offset - expected).abs() > 0.01 {
                    return Err(format!("scroll reached {offset}px, expected {expected}px"));
                }
            }
        }
        let (scroll_end, events) = self
            .present(id, clock, "last scroll frame", || Some(last_scroll))
            .await?;
        let mut draw_ms = Vec::new();
        let mut present_ms = Vec::new();
        let mut interval_ms = Vec::new();
        let mut previous_present = None;
        for event in events {
            match event {
                FrameEvent::Draw(frame)
                    if frame.window_id == id
                        && (scroll_start..=scroll_end).contains(&frame.draw_start) =>
                {
                    draw_ms.push(ms(frame.draw_duration()));
                }
                FrameEvent::Present(frame)
                    if frame.window_id == id
                        && (scroll_start..=scroll_end).contains(&frame.present_start) =>
                {
                    present_ms.push(ms(frame.present_duration()));
                    if let Some(previous) = previous_present.replace(frame.present_end) {
                        interval_ms.push(ms(frame.present_end.duration_since(previous)));
                    }
                }
                _ => {}
            }
        }
        if draw_ms.len() < 2 || interval_ms.is_empty() {
            return Err("continuous scroll did not produce enough frames".into());
        }

        let translation_started = window
            .update(cx, |viewer, window, cx| {
                if viewer.view.phase != Phase::Paused || viewer.view.source.trim().is_empty() {
                    return Err("first PDF page did not yield source text for translation");
                }
                let started = Instant::now();
                viewer.command(Command::Auto, window, cx);
                Ok(started)
            })
            .map_err(|e| e.to_string())??;
        let (translation, _) = self
            .present(id, clock, "first translated text", || {
                PAINT_MARKS.with_borrow(|marks| marks.as_ref()?.translation)
            })
            .await
            .map_err(
                |e| match window.read_with(cx, |viewer, _| viewer.view.message.clone()) {
                    Ok(message) if !message.is_empty() => format!("{e}: {message}"),
                    _ => e,
                },
            )?;

        Ok(json!({
            "tracy": cfg!(feature = "tracy"),
            "viewport": [width, height, scale],
            "display_refresh_ns": refresh_ns,
            "pages": PAGE_COUNT,
            "zoom_percent": ZOOM_PERCENT,
            "scroll_events": SCROLL_EVENTS,
            "scroll_hz": SCROLL_HZ,
            "scroll_step_px": SCROLL_STEP,
            "startup_ms": ms(startup),
            "pdf_first_page_ms": ms(page.duration_since(pdf_started)),
            "scroll_draw_ms": draw_ms,
            "scroll_present_ms": present_ms,
            "scroll_interval_ms": interval_ms,
            "scroll_total_ms": ms(scroll_end.duration_since(scroll_start)),
            "translation_first_text_ms": ms(translation.duration_since(translation_started)),
        }))
    }

    // GPUI's Present event is emitted after a newly drawn scene is submitted
    // through the Windows renderer. The paint marks identify the relevant scene.
    async fn present(
        &mut self,
        id: WindowId,
        clock: &BackgroundExecutor,
        stage: &str,
        marker: impl Fn() -> Option<Instant>,
    ) -> Result<(Instant, Vec<FrameEvent>), String> {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut events = Vec::new();
        let mut draw_end = None;
        loop {
            let new = self.frames.collect_unseen();
            let done = marker().and_then(|marked| {
                new.iter().find_map(|event| match event {
                    FrameEvent::Draw(frame) if frame.window_id == id => {
                        draw_end = Some(frame.draw_end);
                        None
                    }
                    FrameEvent::Present(frame)
                        if frame.window_id == id && draw_end.is_some_and(|end| end >= marked) =>
                    {
                        Some(frame.present_end)
                    }
                    _ => None,
                })
            });
            events.extend(new);
            if let Some(done) = done {
                return Ok((done, events));
            }
            if Instant::now() >= deadline {
                return Err(format!("timed out waiting for {stage}"));
            }
            clock.timer(Duration::from_millis(4)).await;
        }
    }
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1_000.
}
