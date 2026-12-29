use std::borrow::Cow;
use std::io::Cursor;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use arboard::{Clipboard, ImageData};
use image::{ImageEncoder, RgbaImage};
use uuid::Uuid;

use crate::config::host_source_label;
use crate::db::Database;
use crate::events::EventBus;

const POLL_INTERVAL: Duration = Duration::from_millis(450);

#[derive(Clone)]
pub struct ClipboardService {
    backend: &'static str,
    last_written_hash: Arc<Mutex<String>>,
    running: Arc<AtomicBool>,
}

fn encode_rgba_png(width: usize, height: usize, bytes: &[u8]) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || bytes.len() < width * height * 4 {
        return None;
    }
    let mut out = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(Cursor::new(&mut out));
    encoder
        .write_image(
            &bytes[..width * height * 4],
            width as u32,
            height as u32,
            image::ExtendedColorType::Rgba8,
        )
        .ok()?;
    Some(out)
}

impl ClipboardService {
    pub fn new(enable_watcher: bool, db: Database, bus: EventBus) -> Self {
        let available = Clipboard::new().is_ok();
        let backend = if available { "arboard" } else { "none" };
        let svc = Self {
            backend,
            last_written_hash: Arc::new(Mutex::new(String::new())),
            running: Arc::new(AtomicBool::new(false)),
        };
        if enable_watcher && available {
            svc.start_watcher(db, bus);
        }
        svc
    }

    pub fn backend_name(&self) -> &'static str {
        self.backend
    }

    pub fn write_text(&self, text: &str) -> bool {
        let hash = Database::hash_text(text);
        if let Ok(mut guard) = self.last_written_hash.lock() {
            *guard = hash;
        }
        let Ok(mut cb) = Clipboard::new() else {
            return false;
        };
        cb.set_text(text.to_string()).is_ok()
    }

    pub fn write_image_file(&self, path: &Path) -> bool {
        let Ok(raw) = std::fs::read(path) else {
            return false;
        };
        let hash = Database::hash_bytes(&raw);
        let Ok(img) = image::load_from_memory(&raw) else {
            return false;
        };
        let rgba: RgbaImage = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        if let Ok(mut guard) = self.last_written_hash.lock() {
            *guard = hash;
        }
        let Ok(mut cb) = Clipboard::new() else {
            return false;
        };
        let data = ImageData {
            width: w as usize,
            height: h as usize,
            bytes: Cow::Owned(rgba.into_raw()),
        };
        cb.set_image(data).is_ok()
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    fn start_watcher(&self, db: Database, bus: EventBus) {
        if self.running.swap(true, Ordering::SeqCst) {
            return;
        }
        let running = self.running.clone();
        let last_written = self.last_written_hash.clone();
        let src_label = host_source_label();

        thread::Builder::new()
            .name("lanbridge-clipboard".to_string())
            .spawn(move || {
                let mut last_seen_hash = String::new();
                // Seed initial clipboard hash so restarting doesn't re-import stale clipboard content.
                if let Ok(mut cb) = Clipboard::new() {
                    if let Ok(text) = cb.get_text() {
                        if !text.is_empty() {
                            last_seen_hash = Database::hash_text(&text);
                        }
                    }
                }

                let mut cb_opt = Clipboard::new().ok();
                while running.load(Ordering::Relaxed) {
                    thread::sleep(POLL_INTERVAL);
                    if !db.get_settings().watcher_enabled {
                        continue;
                    }
                    if cb_opt.is_none() {
                        cb_opt = Clipboard::new().ok();
                    }
                    let Some(cb) = cb_opt.as_mut() else {
                        continue;
                    };

                    // 1. Check text first
                    if let Ok(text) = cb.get_text() {
                        if !text.is_empty() {
                            let h = Database::hash_text(&text);
                            let is_echo = last_written
                                .lock()
                                .map(|g| *g == h)
                                .unwrap_or(false);
                            if h != last_seen_hash {
                                last_seen_hash = h.clone();
                                if !is_echo {
                                    if let Ok(item) = db.add_clipboard_item(
                                        "text", &text, &h, "windows", src_label, None, 0, 0,
                                    ) {
                                        bus.publish("clipboard_added", &item);
                                    }
                                }
                            }
                            continue;
                        }
                    }

                    // 2. Fallback: check image clipboard
                    if let Ok(img) = cb.get_image() {
                        if let Some(png) = encode_rgba_png(img.width, img.height, &img.bytes) {
                            let h = Database::hash_bytes(&png);
                            let is_echo = last_written
                                .lock()
                                .map(|g| *g == h)
                                .unwrap_or(false);
                            if h != last_seen_hash {
                                last_seen_hash = h.clone();
                                if !is_echo {
                                    let ts = SystemTime::now()
                                        .duration_since(UNIX_EPOCH)
                                        .unwrap_or_default()
                                        .as_secs();
                                    let fname = format!(
                                        "clip_{ts}_{}.png",
                                        &Uuid::new_v4().simple().to_string()[..8]
                                    );
                                    let full = db.clip_img_dir.join(&fname);
                                    if std::fs::write(&full, &png).is_ok() {
                                        let caption = format!("截图 {}×{}", img.width, img.height);
                                        if let Ok(item) = db.add_clipboard_item(
                                            "image",
                                            &caption,
                                            &h,
                                            "windows",
                                            src_label,
                                            Some(&fname),
                                            img.width as i64,
                                            img.height as i64,
                                        ) {
                                            bus.publish("clipboard_added", &item);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            })
            .ok();
    }
}
