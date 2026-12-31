//! Pure-Rust local system OCR (`Windows.Media.Ocr` on Windows) — zero external C# binaries or Python.
//! Extracts full text lines with exact word-level desktop bounding boxes for `find` / `click_text`.

use crate::win::Rect;

#[derive(Debug, Clone)]
pub struct OcrLine {
    pub text: String,
    /// Bounding rectangle of the full line in global desktop coordinates.
    pub rect: Rect,
    /// Tighter word-level bounding rectangle when `query` matched a specific substring of this line.
    pub match_rect: Option<Rect>,
}

#[cfg(windows)]
pub fn recognize_region(area: Rect, query: Option<&str>) -> Result<Vec<OcrLine>, String> {
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};

    if area.w <= 1 || area.h <= 1 {
        return Ok(Vec::new());
    }

    let engine = create_ocr_engine()?;
    let max_dim = OcrEngine::MaxImageDimension().unwrap_or(4096) as f64;

    // Slightly upscale smaller windows/regions (up to 1.6x, capped at MaxImageDimension)
    // so Windows.Media.Ocr reliably reads 11-12px UI labels and compact item numbers.
    let largest = area.w.max(area.h) as f64;
    let factor = if largest < 1400.0 {
        1.5_f64.min(max_dim / largest.max(1.0))
    } else if largest > max_dim {
        max_dim / largest
    } else {
        1.0
    };

    let cap_w = ((area.w as f64 * factor).round() as i32).max(1);
    let cap_h = ((area.h as f64 * factor).round() as i32).max(1);

    let mut bgra = crate::sys::capture::blit(area, cap_w, cap_h, true)
        .map_err(|e| format!("OCR 区域截屏失败: {e}"))?;
    for px in bgra.chunks_exact_mut(4) {
        px[3] = 255;
    }

    let stream = InMemoryRandomAccessStream::new().map_err(|e| format!("创建内存流失败: {e}"))?;
    let writer = DataWriter::CreateDataWriter(&stream).map_err(|e| format!("创建写入器失败: {e}"))?;
    writer.WriteBytes(&bgra).map_err(|e| format!("写入位图字节失败: {e}"))?;
    let buffer = writer.DetachBuffer().map_err(|e| format!("分离位图缓冲失败: {e}"))?;

    let bmp = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        cap_w,
        cap_h,
        BitmapAlphaMode::Ignore,
    )
    .map_err(|e| format!("构造 OCR 位图失败: {e}"))?;

    let result = engine
        .RecognizeAsync(&bmp)
        .map_err(|e| format!("启动系统 OCR 失败: {e}"))?
        .join()
        .map_err(|e| format!("执行系统 OCR 失败: {e}"))?;

    let lines = result.Lines().map_err(|e| e.to_string())?;
    let line_count = lines.Size().unwrap_or(0);
    let q_norm = query
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(norm_compact);

    let to_desktop_rect = |x0: f64, y0: f64, x1: f64, y1: f64| -> Rect {
        let gx = area.x as f64 + x0 / factor;
        let gy = area.y as f64 + y0 / factor;
        let gw = ((x1 - x0) / factor).max(1.0);
        let gh = ((y1 - y0) / factor).max(1.0);
        Rect {
            x: gx.round() as i32,
            y: gy.round() as i32,
            w: gw.round() as i32,
            h: gh.round() as i32,
        }
    };

    let mut out = Vec::with_capacity(line_count as usize);
    for i in 0..line_count {
        let Ok(line) = lines.GetAt(i) else { continue };
        let Ok(words) = line.Words() else { continue };
        let word_count = words.Size().unwrap_or(0);
        if word_count == 0 {
            continue;
        }

        let mut joined = String::new();
        let mut compact_joined = String::new();
        // (compact_char_start, compact_char_end, (x, y, x1, y1))
        let mut word_spans: Vec<(usize, usize, (f64, f64, f64, f64))> =
            Vec::with_capacity(word_count as usize);
        let (mut lx0, mut ly0, mut lx1, mut ly1) =
            (f64::MAX, f64::MAX, f64::MIN, f64::MIN);

        for k in 0..word_count {
            let Ok(word) = words.GetAt(k) else { continue };
            let Ok(wt) = word.Text() else { continue };
            let ws = wt.to_string_lossy();
            let Ok(b) = word.BoundingRect() else { continue };
            let wx0 = b.X as f64;
            let wy0 = b.Y as f64;
            let wx1 = wx0 + b.Width as f64;
            let wy1 = wy0 + b.Height as f64;

            lx0 = lx0.min(wx0);
            ly0 = ly0.min(wy0);
            lx1 = lx1.max(wx1);
            ly1 = ly1.max(wy1);

            if !joined.is_empty() {
                joined.push(' ');
            }
            joined.push_str(&ws);

            let wc = norm_compact(&ws);
            if !wc.is_empty() {
                let start = compact_joined.chars().count();
                compact_joined.push_str(&wc);
                let end = compact_joined.chars().count();
                word_spans.push((start, end, (wx0, wy0, wx1, wy1)));
            }
        }

        if lx0 >= lx1 || ly0 >= ly1 || joined.trim().is_empty() {
            continue;
        }

        let line_rect = to_desktop_rect(lx0, ly0, lx1, ly1);
        let mut match_rect = None;

        if let Some(ref q) = q_norm {
            if !q.is_empty() {
                if let Some(byte_pos) = compact_joined.find(q.as_str()) {
                    let hit_start = compact_joined[..byte_pos].chars().count();
                    let hit_end = hit_start + q.chars().count();
                    let (mut mx0, mut my0, mut mx1, mut my1) =
                        (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
                    for &(ws, we, (wx0, wy0, wx1, wy1)) in &word_spans {
                        if ws < hit_end && we > hit_start {
                            mx0 = mx0.min(wx0);
                            my0 = my0.min(wy0);
                            mx1 = mx1.max(wx1);
                            my1 = my1.max(wy1);
                        }
                    }
                    if mx0 < mx1 && my0 < my1 {
                        match_rect = Some(to_desktop_rect(mx0, my0, mx1, my1));
                    }
                }
            }
        }

        out.push(OcrLine {
            text: joined,
            rect: line_rect,
            match_rect,
        });
    }

    Ok(out)
}

#[cfg(windows)]
fn create_ocr_engine() -> Result<windows::Media::Ocr::OcrEngine, String> {
    use windows::Media::Ocr::OcrEngine;
    if let Ok(eng) = OcrEngine::TryCreateFromUserProfileLanguages() {
        return Ok(eng);
    }
    if let Ok(langs) = OcrEngine::AvailableRecognizerLanguages() {
        let n = langs.Size().unwrap_or(0);
        for i in 0..n {
            if let Ok(lang) = langs.GetAt(i) {
                if let Ok(eng) = OcrEngine::TryCreateFromLanguage(&lang) {
                    return Ok(eng);
                }
            }
        }
    }
    Err("Windows 未安装可用的系统 OCR 语言包（可在系统设置 → 时间和语言 → 语言和区域中添加光学字符识别功能）".to_string())
}

#[cfg(not(windows))]
pub fn recognize_region(_area: Rect, _query: Option<&str>) -> Result<Vec<OcrLine>, String> {
    Ok(Vec::new())
}

fn norm_compact(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}
