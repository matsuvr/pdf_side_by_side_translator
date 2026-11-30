use std::hash::{DefaultHasher, Hash, Hasher};

use super::*;

impl Config {
    pub(super) async fn measure_text(
        &mut self,
        window: WindowHandle<Viewer>,
        cx: &mut AsyncApp,
        clock: &BackgroundExecutor,
        scan: PathBuf,
    ) -> Result<Value, String> {
        let scan_started = window
            .update(cx, |viewer, window, cx| {
                viewer.command(Command::Auto, window, cx);
                let started = Instant::now();
                viewer.open(scan, window, cx);
                started
            })
            .map_err(|e| e.to_string())?;
        let scan_ready = self.ocr_ready(window, cx, clock).await?;

        // Enable image reading through the normal control, then select English
        // on the same page. Default, explicit Auto, and English use distinct keys.
        let auto_started = window
            .update(cx, |viewer, window, cx| {
                PAINT_MARKS.with_borrow_mut(|marks| marks.as_mut().unwrap().ocr = None);
                let started = Instant::now();
                viewer.command(Command::Ocr, window, cx);
                viewer.update_view(window, cx);
                started
            })
            .map_err(|e| e.to_string())?;
        let auto_ready = self.ocr_ready(window, cx, clock).await?;
        let english_started = window
            .update(cx, |viewer, window, cx| {
                PAINT_MARKS.with_borrow_mut(|marks| marks.as_mut().unwrap().ocr = None);
                let started = Instant::now();
                viewer.command(Command::OcrLanguage("en".into()), window, cx);
                viewer.update_view(window, cx);
                started
            })
            .map_err(|e| e.to_string())?;
        let english_ready = self.ocr_ready(window, cx, clock).await?;
        let ocr_text = window
            .read_with(cx, |viewer, _| fingerprint(&viewer.view.source))
            .map_err(|e| e.to_string())?;

        let pdf = self.pdf.clone();
        window
            .update(cx, |viewer, window, cx| {
                viewer.open(pdf, window, cx);
                viewer.update_view(window, cx);
            })
            .map_err(|e| e.to_string())?;
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let ready = window
                .read_with(cx, |viewer, _| {
                    viewer.view.phase == Phase::Paused
                        && viewer.view.page == 1
                        && viewer.view.count == 2
                        && viewer.view.source.contains("Benchmark warmup")
                })
                .map_err(|e| e.to_string())?;
            if ready {
                break;
            }
            if Instant::now() >= deadline {
                return Err("translation fixture did not load its first page".into());
            }
            clock.timer(Duration::from_millis(4)).await;
        }
        let cold_started = window
            .update(cx, |viewer, window, cx| {
                let started = Instant::now();
                viewer.command(Command::Auto, window, cx);
                started
            })
            .map_err(|e| e.to_string())?;
        let (cold_first, cold_done, cold_text) =
            self.translation_ready(window, cx, clock, 1).await?;

        let warm_started = window
            .update(cx, |viewer, window, cx| {
                PAINT_MARKS.with_borrow_mut(|marks| {
                    let marks = marks.as_mut().unwrap();
                    marks.translation = None;
                    marks.translation_ready = None;
                });
                let started = Instant::now();
                viewer.navigate(2, window, cx);
                started
            })
            .map_err(|e| e.to_string())?;
        let (warm_first, warm_done, warm_text) =
            self.translation_ready(window, cx, clock, 2).await?;

        Ok(json!({
            "ocr_open_ms": ms(scan_ready.duration_since(scan_started)),
            "ocr_auto_ms": ms(auto_ready.duration_since(auto_started)),
            "ocr_english_ms": ms(english_ready.duration_since(english_started)),
            "translation_cold_first_ms": ms(cold_first.duration_since(cold_started)),
            "translation_cold_complete_ms": ms(cold_done.duration_since(cold_started)),
            "translation_warm_first_ms": ms(warm_first.duration_since(warm_started)),
            "translation_warm_complete_ms": ms(warm_done.duration_since(warm_started)),
            "text_fingerprints": [ocr_text, cold_text, warm_text],
        }))
    }

    async fn ocr_ready(
        &mut self,
        window: WindowHandle<Viewer>,
        cx: &mut AsyncApp,
        clock: &BackgroundExecutor,
    ) -> Result<Instant, String> {
        let id = AnyWindowHandle::from(window).window_id();
        let (ready, _) = self
            .present(id, clock, "recognized text", || {
                PAINT_MARKS.with_borrow(|marks| marks.as_ref()?.ocr)
            })
            .await?;
        let correct = window
            .read_with(cx, |viewer, _| {
                let view = &viewer.view;
                view.page == 1
                    && view.ocr_language.as_ref() == "en"
                    && view.source.contains("3 sensors")
            })
            .map_err(|e| e.to_string())?;
        if !correct {
            return Err("OCR fixture did not yield the expected English text".into());
        }
        Ok(ready)
    }

    async fn translation_ready(
        &mut self,
        window: WindowHandle<Viewer>,
        cx: &mut AsyncApp,
        clock: &BackgroundExecutor,
        page: u32,
    ) -> Result<(Instant, Instant, u64), String> {
        let id = AnyWindowHandle::from(window).window_id();
        let (done, events) = self
            .present(id, clock, "completed translation", || {
                PAINT_MARKS.with_borrow(|marks| marks.as_ref()?.translation_ready)
            })
            .await
            .map_err(|error| {
                match window.read_with(cx, |viewer, _| viewer.view.message.clone()) {
                    Ok(message) if !message.is_empty() => format!("{error}: {message}"),
                    _ => error,
                }
            })?;
        let first_paint = PAINT_MARKS.with_borrow(|marks| marks.as_ref().unwrap().translation);
        let mut has_text = false;
        let first = events
            .into_iter()
            .find_map(|event| match event {
                FrameEvent::Draw(frame) if frame.window_id == id => {
                    has_text = first_paint.is_some_and(|paint| frame.draw_end >= paint);
                    None
                }
                FrameEvent::Present(frame) if frame.window_id == id && has_text => {
                    Some(frame.present_end)
                }
                _ => None,
            })
            .ok_or("first translated text was not presented")?;
        let fingerprint = window
            .read_with(cx, |viewer, _| {
                let view = &viewer.view;
                (view.page == page
                    && view.phase == Phase::Ready
                    && view
                        .translation
                        .chars()
                        .any(|c| matches!(c, '\u{3040}'..='\u{30ff}' | '\u{4e00}'..='\u{9fff}')))
                .then(|| fingerprint(&view.translation))
            })
            .map_err(|e| e.to_string())?
            .ok_or("translation fixture did not yield Japanese text on the expected page")?;
        Ok((first, done, fingerprint))
    }
}

fn fingerprint(text: &str) -> u64 {
    let mut hash = DefaultHasher::new();
    text.hash(&mut hash);
    hash.finish()
}
