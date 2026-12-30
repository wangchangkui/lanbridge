//! Native Windows WinRT OCR (`Windows.Media.Ocr.OcrEngine`) — zero external binaries or Python.

use image::RgbaImage;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};

pub fn recognize_rgba(img: &RgbaImage) -> Result<String, String> {
    let w = img.width();
    let h = img.height();
    if w == 0 || h == 0 {
        return Err("图像尺寸为空".to_string());
    }

    // Build BGRA bytes expected by SoftwareBitmap::CreateCopyFromBuffer(Bgra8).
    let mut bgra = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for px in img.chunks_exact(4) {
        bgra.push(px[2]);
        bgra.push(px[1]);
        bgra.push(px[0]);
        bgra.push(px[3]);
    }

    let engine = OcrEngine::TryCreateFromUserProfileLanguages()
        .map_err(|e| format!("初始化系统 OCR 引擎失败: {e}"))?;

    let stream = InMemoryRandomAccessStream::new().map_err(|e| e.to_string())?;
    let writer = DataWriter::CreateDataWriter(&stream).map_err(|e| e.to_string())?;
    writer.WriteBytes(&bgra).map_err(|e| e.to_string())?;
    let buffer = writer.DetachBuffer().map_err(|e| e.to_string())?;

    let bmp = SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        w as i32,
        h as i32,
    )
    .map_err(|e| format!("构造 OCR 位图失败: {e}"))?;

    let result = engine
        .RecognizeAsync(&bmp)
        .map_err(|e| format!("启动 OCR 失败: {e}"))?
        .get()
        .map_err(|e| format!("执行 OCR 失败: {e}"))?;

    let lines = result.Lines().map_err(|e| e.to_string())?;
    let count = lines.Size().unwrap_or(0);
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        if let Ok(line) = lines.GetAt(i) {
            if let Ok(t) = line.Text() {
                let s = t.to_string_lossy();
                if !s.trim().is_empty() {
                    out.push(s);
                }
            }
        }
    }
    if out.is_empty() {
        let fallback = result.Text().map(|t| t.to_string_lossy()).unwrap_or_default();
        return Ok(fallback.trim().to_string());
    }
    Ok(out.join("\n"))
}
