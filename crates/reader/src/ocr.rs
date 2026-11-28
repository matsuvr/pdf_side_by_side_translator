use crate::document::PageImage;

#[cfg(windows)]
pub fn recognize(image: &PageImage, language: &str) -> Result<(String, String), String> {
    use std::{ffi::c_void, slice};

    type Receive = unsafe extern "C" fn(*mut c_void, *const u8, usize, *const u8, usize);
    unsafe extern "C" {
        fn pdf_ocr_read(
            pixels: *const u8,
            length: usize,
            width: i32,
            height: i32,
            dpi: i32,
            language: *const u8,
            language_length: usize,
            receive: Receive,
            context: *mut c_void,
        ) -> i32;
    }

    unsafe extern "C" fn receive(
        context: *mut c_void,
        text: *const u8,
        text_length: usize,
        tag: *const u8,
        tag_length: usize,
    ) {
        // The bridge calls this synchronously with live buffers of the supplied lengths.
        let output = unsafe { &mut *context.cast::<(String, String)>() };
        let text = unsafe { slice::from_raw_parts(text, text_length) };
        let tag = unsafe { slice::from_raw_parts(tag, tag_length) };
        *output = (
            String::from_utf8_lossy(text).into_owned(),
            String::from_utf8_lossy(tag).into_owned(),
        );
    }

    let grayscale: Vec<u8> = image
        .rgba
        .chunks_exact(4)
        .map(|pixel| {
            ((u16::from(pixel[0]) * 77 + u16::from(pixel[1]) * 150 + u16::from(pixel[2]) * 29) >> 8)
                as u8
        })
        .collect();
    let dpi = (f64::from(image.width) * 72.0 / image.size.0).round() as i32;
    let mut output = (String::new(), String::new());
    let status = unsafe {
        pdf_ocr_read(
            grayscale.as_ptr(),
            grayscale.len(),
            image.width as i32,
            image.height as i32,
            dpi.max(1),
            language.as_ptr(),
            language.len(),
            receive,
            (&mut output as *mut (String, String)).cast(),
        )
    };
    match status {
        1 => Ok(output),
        _ if !output.0.is_empty() => Err(output.0),
        _ => Err("このページの画像から文字を読み取れませんでした。".into()),
    }
}

#[cfg(target_os = "macos")]
pub fn recognize(image: &PageImage, language: &str) -> Result<(String, String), String> {
    use objc2::{AnyThread, rc::autoreleasepool};
    use objc2_foundation::{NSArray, NSData, NSDictionary, NSString};
    use objc2_vision::{VNImageRequestHandler, VNRecognizeTextRequest, VNRequest};
    autoreleasepool(|_| {
        let request = unsafe { VNRecognizeTextRequest::init(VNRecognizeTextRequest::alloc()) };
        request.setAutomaticallyDetectsLanguage(language.is_empty());
        if !language.is_empty() {
            let language = NSString::from_str(language);
            request.setRecognitionLanguages(&NSArray::from_slice(&[&*language]));
        }
        let data = NSData::with_bytes(&image.png);
        let handler = VNImageRequestHandler::initWithData_options(
            VNImageRequestHandler::alloc(),
            &data,
            &NSDictionary::new(),
        );
        let requests = NSArray::from_slice(&[&request as &VNRequest]);
        handler
            .performRequests_error(&requests)
            .map_err(|e| e.to_string())?;
        let mut lines = Vec::new();
        if let Some(results) = request.results() {
            for observation in results.iter() {
                if let Some(top) = observation.topCandidates(1).firstObject() {
                    lines.push(top.string().to_string());
                }
            }
        }
        // Vision does not expose the language it picked in automatic mode.
        let tag = if language.is_empty() { "und" } else { language };
        Ok((lines.join("\n"), tag.to_owned()))
    })
}
