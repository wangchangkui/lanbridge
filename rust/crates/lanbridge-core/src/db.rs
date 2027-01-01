use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rand::Rng;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::{resolve_default_save_dir, DEFAULT_SERVER_PORT, MAX_CLIPBOARD_ITEMS};

pub fn now_unix_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs_f64()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub auto_sync_to_windows: bool,
    pub watcher_enabled: bool,
    pub screenshot_hotkey_enabled: bool,
    pub remote_control_enabled: bool,
    pub remote_pin_required: bool,
    pub capture_backend: String,
    pub save_dir: String,
    pub server_port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipboardItem {
    pub id: i64,
    pub content_type: String,
    pub content: String,
    pub image_filename: Option<String>,
    pub image_width: i64,
    pub image_height: i64,
    pub content_hash: String,
    pub source: String,
    pub source_label: String,
    pub pinned: bool,
    pub created_at: f64,
    pub updated_at: f64,
    pub image_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SharedFile {
    pub id: String,
    pub original_name: String,
    pub stored_name: String,
    pub file_path: String,
    pub size: u64,
    pub mime_type: String,
    pub source: String,
    pub created_at: f64,
    pub download_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadSession {
    pub upload_id: String,
    pub fingerprint: String,
    pub filename: String,
    pub total_size: u64,
    pub chunk_size: usize,
    pub total_chunks: usize,
    pub mime_type: String,
    pub source: String,
    pub created_at: f64,
    pub updated_at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiSchedule {
    pub id: String,
    pub title: String,
    pub instruction: String,
    pub raw_prompt: String,
    pub cron_expr: String,
    pub schedule_text: String,
    pub enabled: bool,
    pub monitor_id: i64,
    pub next_run_at: Option<f64>,
    pub last_run_at: Option<f64>,
    pub last_status: String,
    pub last_summary: String,
    pub last_error: String,
    pub run_count: i64,
    pub created_at: f64,
    pub updated_at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiScheduleRun {
    pub id: i64,
    pub schedule_id: String,
    pub task_id: String,
    pub trigger: String,
    pub status: String,
    pub summary: String,
    pub error: String,
    pub started_at: f64,
    pub finished_at: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryEpisode {
    pub task_id: String,
    pub instruction: String,
    pub summary: String,
    pub entities: String,
    pub apps: String,
    pub learned_note: String,
    pub status: String,
    pub created_at: f64,
}

#[derive(Clone)]
pub struct Database {
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub clip_img_dir: PathBuf,
    pub files_dir: PathBuf,
    pub tmp_dir: PathBuf,
    conn: Arc<Mutex<Connection>>,
}

impl Database {
    pub fn open(data_dir: impl AsRef<Path>) -> rusqlite::Result<Self> {
        let data_dir = data_dir.as_ref().to_path_buf();
        let db_path = data_dir.join("lanbridge.db");
        let clip_img_dir = data_dir.join("clip_images");
        let files_dir = data_dir.join("files");
        let tmp_dir = data_dir.join("tmp_uploads");

        let _ = std::fs::create_dir_all(&data_dir);
        let _ = std::fs::create_dir_all(&clip_img_dir);
        let _ = std::fs::create_dir_all(&files_dir);
        let _ = std::fs::create_dir_all(&tmp_dir);

        let conn = Connection::open(&db_path)?;
        conn.busy_timeout(Duration::from_secs(15))?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;

        let db = Self {
            data_dir,
            db_path,
            clip_img_dir,
            files_dir,
            tmp_dir,
            conn: Arc::new(Mutex::new(conn)),
        };
        db.init_schema()?;
        Ok(db)
    }

    fn init_schema(&self) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS clipboard_items (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                content_type TEXT NOT NULL DEFAULT 'text',
                content TEXT NOT NULL DEFAULT '',
                image_filename TEXT,
                image_width INTEGER DEFAULT 0,
                image_height INTEGER DEFAULT 0,
                content_hash TEXT NOT NULL,
                source TEXT NOT NULL DEFAULT 'windows',
                source_label TEXT NOT NULL DEFAULT 'Windows',
                pinned INTEGER NOT NULL DEFAULT 0,
                created_at REAL NOT NULL,
                updated_at REAL NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_clip_updated ON clipboard_items(pinned DESC, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_clip_hash ON clipboard_items(content_hash);

            CREATE TABLE IF NOT EXISTS shared_files (
                id TEXT PRIMARY KEY,
                original_name TEXT NOT NULL,
                stored_name TEXT NOT NULL,
                size INTEGER NOT NULL,
                mime_type TEXT NOT NULL DEFAULT 'application/octet-stream',
                source TEXT NOT NULL DEFAULT 'web',
                created_at REAL NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_files_created ON shared_files(created_at DESC);

            CREATE TABLE IF NOT EXISTS upload_sessions (
                upload_id TEXT PRIMARY KEY,
                fingerprint TEXT NOT NULL,
                filename TEXT NOT NULL,
                total_size INTEGER NOT NULL,
                chunk_size INTEGER NOT NULL,
                total_chunks INTEGER NOT NULL,
                mime_type TEXT NOT NULL DEFAULT 'application/octet-stream',
                source TEXT NOT NULL DEFAULT 'web',
                created_at REAL NOT NULL,
                updated_at REAL NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_upload_fp ON upload_sessions(fingerprint);

            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS ai_scheduled_tasks (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                instruction TEXT NOT NULL,
                raw_prompt TEXT NOT NULL DEFAULT '',
                cron_expr TEXT NOT NULL,
                schedule_text TEXT NOT NULL DEFAULT '',
                enabled INTEGER NOT NULL DEFAULT 1,
                monitor_id INTEGER NOT NULL DEFAULT 0,
                next_run_at REAL,
                last_run_at REAL,
                last_status TEXT NOT NULL DEFAULT 'idle',
                last_summary TEXT NOT NULL DEFAULT '',
                last_error TEXT NOT NULL DEFAULT '',
                run_count INTEGER NOT NULL DEFAULT 0,
                created_at REAL NOT NULL,
                updated_at REAL NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_ai_sched_next ON ai_scheduled_tasks(enabled, next_run_at);

            CREATE TABLE IF NOT EXISTS ai_schedule_runs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                schedule_id TEXT NOT NULL,
                task_id TEXT NOT NULL DEFAULT '',
                trigger TEXT NOT NULL DEFAULT 'cron',
                status TEXT NOT NULL DEFAULT 'running',
                summary TEXT NOT NULL DEFAULT '',
                error TEXT NOT NULL DEFAULT '',
                started_at REAL NOT NULL,
                finished_at REAL
            );
            CREATE INDEX IF NOT EXISTS idx_ai_sched_runs ON ai_schedule_runs(schedule_id, started_at DESC);

            CREATE TABLE IF NOT EXISTS ai_task_runs (
                task_id TEXT PRIMARY KEY,
                instruction TEXT NOT NULL DEFAULT '',
                model TEXT NOT NULL DEFAULT '',
                engine TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'running',
                summary TEXT NOT NULL DEFAULT '',
                error TEXT NOT NULL DEFAULT '',
                step_count INTEGER NOT NULL DEFAULT 0,
                tool_calls INTEGER NOT NULL DEFAULT 0,
                screenshots INTEGER NOT NULL DEFAULT 0,
                elapsed_ms INTEGER NOT NULL DEFAULT 0,
                steps_log_json TEXT NOT NULL DEFAULT '[]',
                plan_json TEXT NOT NULL DEFAULT '[]',
                started_at REAL NOT NULL,
                updated_at REAL NOT NULL,
                finished_at REAL
            );
            CREATE INDEX IF NOT EXISTS idx_ai_task_runs_ts ON ai_task_runs(started_at DESC);

            CREATE TABLE IF NOT EXISTS ai_memory_episodes (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                task_id TEXT NOT NULL UNIQUE,
                instruction TEXT NOT NULL,
                summary TEXT NOT NULL DEFAULT '',
                entities TEXT NOT NULL DEFAULT '',
                apps TEXT NOT NULL DEFAULT '',
                learned_note TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'completed',
                created_at REAL NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_ai_mem_ep_ts ON ai_memory_episodes(created_at DESC);

            CREATE VIRTUAL TABLE IF NOT EXISTS ai_memory_fts USING fts5(
                task_id UNINDEXED,
                fts_tokens
            );
            "#,
        )?;

        // Safe migration matching Python db.py: ensure file_path column exists on shared_files.
        let mut has_file_path = false;
        {
            let mut stmt = conn.prepare("PRAGMA table_info(shared_files)")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
            for name in rows.flatten() {
                if name == "file_path" {
                    has_file_path = true;
                    break;
                }
            }
        }
        if !has_file_path {
            conn.execute(
                "ALTER TABLE shared_files ADD COLUMN file_path TEXT NOT NULL DEFAULT ''",
                [],
            )?;
        }

        let mut default_save = resolve_default_save_dir(&self.data_dir);
        if std::fs::create_dir_all(&default_save).is_err() {
            default_save = self.files_dir.clone();
            let _ = std::fs::create_dir_all(&default_save);
        }
        let default_pin = format!("{}", rand::thread_rng().gen_range(1000..10000));
        conn.execute(
            "INSERT OR IGNORE INTO settings(key, value) VALUES ('auto_sync_to_windows', '1')",
            [],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO settings(key, value) VALUES ('watcher_enabled', '1')",
            [],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO settings(key, value) VALUES ('screenshot_hotkey_enabled', '1')",
            [],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO settings(key, value) VALUES ('remote_control_enabled', '1')",
            [],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO settings(key, value) VALUES ('remote_pin', ?1)",
            params![default_pin],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO settings(key, value) VALUES ('save_dir', ?1)",
            params![default_save.to_string_lossy().to_string()],
        )?;
        Ok(())
    }

    pub fn hash_text(text: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(b"text:");
        hasher.update(text.as_bytes());
        hex::encode(hasher.finalize())
    }

    pub fn hash_bytes(data: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(b"img:");
        hasher.update(data);
        hex::encode(hasher.finalize())
    }

    // ---------------- Settings ----------------

    pub fn get_settings(&self) -> Settings {
        let conn = self.conn.lock().unwrap();
        let mut raw = HashMap::<String, String>::new();
        if let Ok(mut stmt) = conn.prepare("SELECT key, value FROM settings") {
            if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
                for (k, v) in rows.flatten() {
                    raw.insert(k, v);
                }
            }
        }
        let save_dir = raw
            .get("save_dir")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| resolve_default_save_dir(&self.data_dir).to_string_lossy().to_string());
        let pin_val = raw.get("remote_pin").map(|s| s.trim()).unwrap_or("");
        let server_port = raw
            .get("server_port")
            .and_then(|s| s.trim().parse::<u16>().ok())
            .filter(|p| *p >= 1024)
            .unwrap_or(DEFAULT_SERVER_PORT);
        let capture_backend = match raw
            .get("capture_backend")
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("wgc") => "wgc".to_string(),
            Some("dxgi") => "dxgi".to_string(),
            _ => "auto".to_string(),
        };

        Settings {
            auto_sync_to_windows: raw.get("auto_sync_to_windows").map(|v| v == "1").unwrap_or(true),
            watcher_enabled: raw.get("watcher_enabled").map(|v| v == "1").unwrap_or(true),
            screenshot_hotkey_enabled: raw
                .get("screenshot_hotkey_enabled")
                .map(|v| v == "1")
                .unwrap_or(true),
            remote_control_enabled: raw
                .get("remote_control_enabled")
                .map(|v| v == "1")
                .unwrap_or(true),
            remote_pin_required: !pin_val.is_empty(),
            capture_backend,
            save_dir,
            server_port,
        }
    }

    pub fn set_setting_bool(&self, key: &str, value: bool) -> rusqlite::Result<Settings> {
        {
            let conn = self.conn.lock().unwrap();
            conn.execute(
                "INSERT OR REPLACE INTO settings(key, value) VALUES (?1, ?2)",
                params![key, if value { "1" } else { "0" }],
            )?;
        }
        Ok(self.get_settings())
    }

    pub fn get_save_dir(&self) -> PathBuf {
        let target = {
            let conn = self.conn.lock().unwrap();
            conn.query_row(
                "SELECT value FROM settings WHERE key = 'save_dir'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| resolve_default_save_dir(&self.data_dir))
        };
        if std::fs::create_dir_all(&target).is_ok() {
            target
        } else {
            let _ = std::fs::create_dir_all(&self.files_dir);
            self.files_dir.clone()
        }
    }

    pub fn set_save_dir(&self, new_dir: &str) -> std::io::Result<PathBuf> {
        let raw = PathBuf::from(new_dir.trim());
        let cleaned = if raw.is_absolute() {
            raw
        } else {
            std::env::current_dir()?.join(raw)
        };
        std::fs::create_dir_all(&cleaned)?;
        let conn = self.conn.lock().unwrap();
        let _ = conn.execute(
            "INSERT OR REPLACE INTO settings(key, value) VALUES ('save_dir', ?1)",
            params![cleaned.to_string_lossy().to_string()],
        );
        Ok(cleaned)
    }

    pub fn get_remote_pin(&self) -> String {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT value FROM settings WHERE key = 'remote_pin'",
            [],
            |r| r.get::<_, String>(0),
        )
        .unwrap_or_default()
        .trim()
        .to_string()
    }

    pub fn set_remote_pin(&self, new_pin: &str) -> String {
        let cleaned: String = new_pin.trim().chars().take(24).collect();
        let conn = self.conn.lock().unwrap();
        let _ = conn.execute(
            "INSERT OR REPLACE INTO settings(key, value) VALUES ('remote_pin', ?1)",
            params![cleaned],
        );
        cleaned
    }

    pub fn get_or_create_remote_secret(&self) -> Vec<u8> {
        self.get_or_create_secret_by_key("remote_hmac_secret")
    }

    pub fn get_or_create_web_auth_secret(&self) -> Vec<u8> {
        self.get_or_create_secret_by_key("web_auth_hmac_secret")
    }

    fn get_or_create_secret_by_key(&self, key: &str) -> Vec<u8> {
        let conn = self.conn.lock().unwrap();
        let existing = conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
            .unwrap_or_default();
        let trimmed = existing.trim();
        if trimmed.len() >= 64 {
            if let Ok(bytes) = hex::decode(trimmed) {
                return bytes;
            }
        }
        let mut raw = [0u8; 32];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut raw);
        let hex_val = hex::encode(raw);
        let _ = conn.execute(
            "INSERT OR REPLACE INTO settings(key, value) VALUES (?1, ?2)",
            params![key, hex_val],
        );
        raw.to_vec()
    }

    pub fn set_capture_backend(&self, mode: &str) -> String {
        let norm = match mode.trim().to_ascii_lowercase().as_str() {
            "wgc" => "wgc",
            "dxgi" => "dxgi",
            _ => "auto",
        };
        self.set_kv("capture_backend", norm);
        norm.to_string()
    }

    pub fn set_server_port(&self, port: u16) -> Result<u16, String> {
        if port < 1024 {
            return Err("端口号需在 1024 ~ 65535 之间".to_string());
        }
        self.set_kv("server_port", &port.to_string());
        Ok(port)
    }

    pub fn get_kv(&self, key: &str, default: &str) -> String {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT value FROM settings WHERE key = ?1",
            params![key],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .ok()
        .flatten()
        .unwrap_or_else(|| default.to_string())
    }

    pub fn set_kv(&self, key: &str, value: &str) {
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.execute(
                "INSERT OR REPLACE INTO settings(key, value) VALUES (?1, ?2)",
                params![key, value],
            );
        }
    }

    pub fn get_server_port(&self, default: u16) -> u16 {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT value FROM settings WHERE key = 'server_port'",
            [],
            |r| r.get::<_, String>(0),
        )
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|p| *p >= 1024)
        .unwrap_or(default)
    }

    // ---------------- Clipboard ----------------

    fn row_to_clip(row: &Row<'_>) -> rusqlite::Result<ClipboardItem> {
        let image_filename: Option<String> = row.get("image_filename")?;
        let image_url = image_filename
            .as_ref()
            .filter(|s| !s.is_empty())
            .map(|s| format!("/api/clipboard/image/{s}"));
        Ok(ClipboardItem {
            id: row.get("id")?,
            content_type: row.get("content_type")?,
            content: row.get("content")?,
            image_filename,
            image_width: row.get("image_width")?,
            image_height: row.get("image_height")?,
            content_hash: row.get("content_hash")?,
            source: row.get("source")?,
            source_label: row.get("source_label")?,
            pinned: row.get::<_, i64>("pinned")? != 0,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
            image_url,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_clipboard_item(
        &self,
        content_type: &str,
        content: &str,
        content_hash: &str,
        source: &str,
        source_label: &str,
        image_filename: Option<&str>,
        image_width: i64,
        image_height: i64,
    ) -> rusqlite::Result<ClipboardItem> {
        let now = now_unix_f64();
        let conn = self.conn.lock().unwrap();

        let existing: Option<(i64, Option<String>)> = conn
            .query_row(
                "SELECT id, image_filename FROM clipboard_items WHERE content_hash = ?1 ORDER BY updated_at DESC LIMIT 1",
                params![content_hash],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;

        if let Some((existing_id, existing_img)) = existing {
            if let (Some(new_f), Some(old_f)) = (image_filename, existing_img.as_deref()) {
                if new_f != old_f {
                    let _ = std::fs::remove_file(self.clip_img_dir.join(new_f));
                }
            }
            conn.execute(
                "UPDATE clipboard_items SET updated_at = ?1, source = ?2, source_label = ?3 WHERE id = ?4",
                params![now, source, source_label, existing_id],
            )?;
            return conn.query_row(
                "SELECT * FROM clipboard_items WHERE id = ?1",
                params![existing_id],
                Self::row_to_clip,
            );
        }

        conn.execute(
            r#"
            INSERT INTO clipboard_items
            (content_type, content, image_filename, image_width, image_height,
             content_hash, source, source_label, pinned, created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9, ?10)
            "#,
            params![
                content_type,
                content,
                image_filename,
                image_width,
                image_height,
                content_hash,
                source,
                source_label,
                now,
                now
            ],
        )?;
        let new_id = conn.last_insert_rowid();
        self.prune_clipboard_locked(&conn);
        conn.query_row(
            "SELECT * FROM clipboard_items WHERE id = ?1",
            params![new_id],
            Self::row_to_clip,
        )
    }

    fn prune_clipboard_locked(&self, conn: &Connection) {
        let overflow: Vec<(i64, Option<String>)> = match conn.prepare(
            r#"
            SELECT id, image_filename FROM clipboard_items
            WHERE pinned = 0
            ORDER BY updated_at DESC
            LIMIT -1 OFFSET ?1
            "#,
        ) {
            Ok(mut stmt) => stmt
                .query_map(params![MAX_CLIPBOARD_ITEMS as i64], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .ok()
                .map(|it| it.flatten().collect())
                .unwrap_or_default(),
            Err(_) => return,
        };
        for (id, img) in overflow {
            let _ = conn.execute("DELETE FROM clipboard_items WHERE id = ?1", params![id]);
            if let Some(fname) = img {
                if !fname.is_empty() {
                    let _ = std::fs::remove_file(self.clip_img_dir.join(fname));
                }
            }
        }
    }

    pub fn list_clipboard_items(
        &self,
        search: &str,
        source: &str,
        pinned_only: bool,
        limit: usize,
    ) -> rusqlite::Result<Vec<ClipboardItem>> {
        let mut clauses = Vec::<String>::new();
        let mut bind_vals = Vec::<String>::new();

        if !search.is_empty() {
            clauses.push("content LIKE ?".to_string());
            bind_vals.push(format!("%{search}%"));
        }
        if source == "windows" || source == "web" {
            clauses.push("source = ?".to_string());
            bind_vals.push(source.to_string());
        }
        if pinned_only {
            clauses.push("pinned = 1".to_string());
        }

        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        let lim = limit.clamp(1, 200) as i64;
        let sql = format!(
            "SELECT * FROM clipboard_items {where_sql} ORDER BY pinned DESC, updated_at DESC LIMIT {lim}"
        );
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(bind_vals.iter()), Self::row_to_clip)?;
        rows.collect()
    }

    pub fn get_clipboard_item(&self, item_id: i64) -> rusqlite::Result<Option<ClipboardItem>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT * FROM clipboard_items WHERE id = ?1",
            params![item_id],
            Self::row_to_clip,
        )
        .optional()
    }

    pub fn toggle_pin_clipboard(&self, item_id: i64) -> rusqlite::Result<Option<ClipboardItem>> {
        let conn = self.conn.lock().unwrap();
        let cur: Option<i64> = conn
            .query_row(
                "SELECT pinned FROM clipboard_items WHERE id = ?1",
                params![item_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(pin) = cur else {
            return Ok(None);
        };
        let next = if pin != 0 { 0 } else { 1 };
        conn.execute(
            "UPDATE clipboard_items SET pinned = ?1 WHERE id = ?2",
            params![next, item_id],
        )?;
        conn.query_row(
            "SELECT * FROM clipboard_items WHERE id = ?1",
            params![item_id],
            Self::row_to_clip,
        )
        .optional()
    }

    pub fn delete_clipboard_item(&self, item_id: i64) -> rusqlite::Result<bool> {
        let img = {
            let conn = self.conn.lock().unwrap();
            let row: Option<Option<String>> = conn
                .query_row(
                    "SELECT image_filename FROM clipboard_items WHERE id = ?1",
                    params![item_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(img_opt) = row else {
                return Ok(false);
            };
            conn.execute("DELETE FROM clipboard_items WHERE id = ?1", params![item_id])?;
            img_opt
        };
        if let Some(fname) = img {
            if !fname.is_empty() {
                let _ = std::fs::remove_file(self.clip_img_dir.join(fname));
            }
        }
        Ok(true)
    }

    pub fn clear_clipboard(&self, include_pinned: bool) -> rusqlite::Result<usize> {
        let (imgs, deleted) = {
            let conn = self.conn.lock().unwrap();
            let q = if include_pinned {
                "SELECT image_filename FROM clipboard_items"
            } else {
                "SELECT image_filename FROM clipboard_items WHERE pinned = 0"
            };
            let imgs: Vec<String> = conn
                .prepare(q)?
                .query_map([], |r| r.get::<_, Option<String>>(0))?
                .flatten()
                .flatten()
                .collect();
            let del_sql = if include_pinned {
                "DELETE FROM clipboard_items"
            } else {
                "DELETE FROM clipboard_items WHERE pinned = 0"
            };
            let deleted = conn.execute(del_sql, [])?;
            (imgs, deleted)
        };
        for fname in imgs {
            if !fname.is_empty() {
                let _ = std::fs::remove_file(self.clip_img_dir.join(fname));
            }
        }
        Ok(deleted)
    }

    // ---------------- Shared Files ----------------

    fn resolve_file_path_str(&self, stored_name: &str, file_path: &str) -> String {
        if !file_path.is_empty() {
            file_path.to_string()
        } else {
            self.files_dir.join(stored_name).to_string_lossy().to_string()
        }
    }

    fn row_to_file(&self, row: &Row<'_>) -> rusqlite::Result<SharedFile> {
        let id: String = row.get("id")?;
        let stored_name: String = row.get("stored_name")?;
        let raw_fp: String = row.get("file_path").unwrap_or_default();
        let resolved = self.resolve_file_path_str(&stored_name, &raw_fp);
        Ok(SharedFile {
            download_url: format!("/api/files/{id}/download"),
            id,
            original_name: row.get("original_name")?,
            stored_name,
            file_path: resolved,
            size: row.get::<_, i64>("size")?.max(0) as u64,
            mime_type: row.get("mime_type")?,
            source: row.get("source")?,
            created_at: row.get("created_at")?,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_shared_file(
        &self,
        file_id: &str,
        original_name: &str,
        stored_name: &str,
        size: u64,
        mime_type: &str,
        source: &str,
        file_path: &str,
    ) -> rusqlite::Result<SharedFile> {
        let now = now_unix_f64();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            r#"
            INSERT INTO shared_files
            (id, original_name, stored_name, file_path, size, mime_type, source, created_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
            "#,
            params![
                file_id,
                original_name,
                stored_name,
                file_path,
                size as i64,
                mime_type,
                source,
                now
            ],
        )?;
        conn.query_row(
            "SELECT * FROM shared_files WHERE id = ?1",
            params![file_id],
            |r| self.row_to_file(r),
        )
    }

    pub fn list_shared_files(&self) -> rusqlite::Result<Vec<SharedFile>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT * FROM shared_files ORDER BY created_at DESC")?;
        let rows = stmt.query_map([], |r| self.row_to_file(r))?;
        let mut out = Vec::new();
        for f in rows.flatten() {
            if Path::new(&f.file_path).exists() {
                out.push(f);
            }
        }
        Ok(out)
    }

    pub fn get_shared_file(&self, file_id: &str) -> rusqlite::Result<Option<SharedFile>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT * FROM shared_files WHERE id = ?1",
            params![file_id],
            |r| self.row_to_file(r),
        )
        .optional()
    }

    pub fn delete_shared_file(&self, file_id: &str) -> rusqlite::Result<bool> {
        let path_to_del = {
            let conn = self.conn.lock().unwrap();
            let rec = conn
                .query_row(
                    "SELECT * FROM shared_files WHERE id = ?1",
                    params![file_id],
                    |r| self.row_to_file(r),
                )
                .optional()?;
            let Some(file) = rec else {
                return Ok(false);
            };
            conn.execute("DELETE FROM shared_files WHERE id = ?1", params![file_id])?;
            file.file_path
        };
        let _ = std::fs::remove_file(path_to_del);
        Ok(true)
    }

    // ---------------- Upload Sessions ----------------

    fn row_to_upload_session(row: &Row<'_>) -> rusqlite::Result<UploadSession> {
        Ok(UploadSession {
            upload_id: row.get("upload_id")?,
            fingerprint: row.get("fingerprint")?,
            filename: row.get("filename")?,
            total_size: row.get::<_, i64>("total_size")?.max(0) as u64,
            chunk_size: row.get::<_, i64>("chunk_size")?.max(1) as usize,
            total_chunks: row.get::<_, i64>("total_chunks")?.max(1) as usize,
            mime_type: row.get("mime_type")?,
            source: row.get("source")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
        })
    }

    pub fn find_upload_session_by_fingerprint(
        &self,
        fingerprint: &str,
    ) -> rusqlite::Result<Option<UploadSession>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT * FROM upload_sessions WHERE fingerprint = ?1 ORDER BY updated_at DESC LIMIT 1",
            params![fingerprint],
            Self::row_to_upload_session,
        )
        .optional()
    }

    pub fn get_upload_session(&self, upload_id: &str) -> rusqlite::Result<Option<UploadSession>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT * FROM upload_sessions WHERE upload_id = ?1",
            params![upload_id],
            Self::row_to_upload_session,
        )
        .optional()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_upload_session(
        &self,
        upload_id: &str,
        fingerprint: &str,
        filename: &str,
        total_size: u64,
        chunk_size: usize,
        total_chunks: usize,
        mime_type: &str,
        source: &str,
    ) -> rusqlite::Result<UploadSession> {
        let now = now_unix_f64();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            r#"
            INSERT INTO upload_sessions
            (upload_id, fingerprint, filename, total_size, chunk_size, total_chunks, mime_type, source, created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            "#,
            params![
                upload_id,
                fingerprint,
                filename,
                total_size as i64,
                chunk_size as i64,
                total_chunks as i64,
                mime_type,
                source,
                now,
                now
            ],
        )?;
        conn.query_row(
            "SELECT * FROM upload_sessions WHERE upload_id = ?1",
            params![upload_id],
            Self::row_to_upload_session,
        )
    }

    pub fn touch_upload_session(&self, upload_id: &str) {
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.execute(
                "UPDATE upload_sessions SET updated_at = ?1 WHERE upload_id = ?2",
                params![now_unix_f64(), upload_id],
            );
        }
    }

    pub fn list_upload_sessions(&self) -> rusqlite::Result<Vec<UploadSession>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT * FROM upload_sessions ORDER BY updated_at DESC")?;
        let rows = stmt.query_map([], Self::row_to_upload_session)?;
        rows.collect()
    }

    pub fn delete_upload_session(&self, upload_id: &str) {
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.execute(
                "DELETE FROM upload_sessions WHERE upload_id = ?1",
                params![upload_id],
            );
        }
    }

    // ---------------- AI Schedules (read/delete/toggle compatibility) ----------------

    fn row_to_schedule(row: &Row<'_>) -> rusqlite::Result<AiSchedule> {
        Ok(AiSchedule {
            id: row.get("id")?,
            title: row.get("title")?,
            instruction: row.get("instruction")?,
            raw_prompt: row.get("raw_prompt")?,
            cron_expr: row.get("cron_expr")?,
            schedule_text: row.get("schedule_text")?,
            enabled: row.get::<_, i64>("enabled")? != 0,
            monitor_id: row.get("monitor_id")?,
            next_run_at: row.get("next_run_at")?,
            last_run_at: row.get("last_run_at")?,
            last_status: row.get("last_status")?,
            last_summary: row.get("last_summary")?,
            last_error: row.get("last_error")?,
            run_count: row.get("run_count")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
        })
    }

    pub fn list_ai_schedules(&self) -> rusqlite::Result<Vec<AiSchedule>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            r#"
            SELECT * FROM ai_scheduled_tasks
            ORDER BY enabled DESC,
                     CASE WHEN next_run_at IS NULL THEN 1 ELSE 0 END ASC,
                     next_run_at ASC,
                     created_at DESC
            "#,
        )?;
        let rows = stmt.query_map([], Self::row_to_schedule)?;
        rows.collect()
    }

    pub fn get_ai_schedule(&self, schedule_id: &str) -> rusqlite::Result<Option<AiSchedule>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT * FROM ai_scheduled_tasks WHERE id = ?1",
            params![schedule_id],
            Self::row_to_schedule,
        )
        .optional()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_ai_schedule(
        &self,
        schedule_id: &str,
        title: &str,
        instruction: &str,
        raw_prompt: &str,
        cron_expr: &str,
        schedule_text: &str,
        next_run_at: Option<f64>,
        enabled: bool,
        monitor_id: i64,
    ) -> rusqlite::Result<AiSchedule> {
        let now = now_unix_f64();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            r#"
            INSERT INTO ai_scheduled_tasks
            (id, title, instruction, raw_prompt, cron_expr, schedule_text, enabled, monitor_id,
             next_run_at, last_status, last_summary, last_error, run_count, created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'idle', '', '', 0, ?10, ?11)
            "#,
            params![
                schedule_id,
                title,
                instruction,
                raw_prompt,
                cron_expr,
                schedule_text,
                if enabled { 1 } else { 0 },
                monitor_id,
                next_run_at,
                now,
                now
            ],
        )?;
        conn.query_row(
            "SELECT * FROM ai_scheduled_tasks WHERE id = ?1",
            params![schedule_id],
            Self::row_to_schedule,
        )
    }

    pub fn update_ai_schedule_fields(
        &self,
        schedule_id: &str,
        title: Option<&str>,
        instruction: Option<&str>,
        cron_expr: Option<&str>,
        schedule_text: Option<&str>,
        enabled: Option<bool>,
        next_run_at: Option<Option<f64>>,
        last_run_at: Option<f64>,
        last_status: Option<&str>,
        last_summary: Option<&str>,
        last_error: Option<&str>,
        run_count: Option<i64>,
    ) -> rusqlite::Result<Option<AiSchedule>> {
        let conn = self.conn.lock().unwrap();
        let Some(existing) = conn
            .query_row(
                "SELECT * FROM ai_scheduled_tasks WHERE id = ?1",
                params![schedule_id],
                Self::row_to_schedule,
            )
            .optional()?
        else {
            return Ok(None);
        };
        let now = now_unix_f64();
        conn.execute(
            r#"
            UPDATE ai_scheduled_tasks SET
                title = ?1, instruction = ?2, cron_expr = ?3, schedule_text = ?4,
                enabled = ?5, next_run_at = ?6, last_run_at = ?7,
                last_status = ?8, last_summary = ?9, last_error = ?10,
                run_count = ?11, updated_at = ?12
            WHERE id = ?13
            "#,
            params![
                title.unwrap_or(&existing.title),
                instruction.unwrap_or(&existing.instruction),
                cron_expr.unwrap_or(&existing.cron_expr),
                schedule_text.unwrap_or(&existing.schedule_text),
                if enabled.unwrap_or(existing.enabled) { 1 } else { 0 },
                next_run_at.unwrap_or(existing.next_run_at),
                last_run_at.or(existing.last_run_at),
                last_status.unwrap_or(&existing.last_status),
                last_summary.unwrap_or(&existing.last_summary),
                last_error.unwrap_or(&existing.last_error),
                run_count.unwrap_or(existing.run_count),
                now,
                schedule_id
            ],
        )?;
        conn.query_row(
            "SELECT * FROM ai_scheduled_tasks WHERE id = ?1",
            params![schedule_id],
            Self::row_to_schedule,
        )
        .optional()
    }

    pub fn delete_ai_schedule(&self, schedule_id: &str) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM ai_schedule_runs WHERE schedule_id = ?1",
            params![schedule_id],
        )?;
        let n = conn.execute(
            "DELETE FROM ai_scheduled_tasks WHERE id = ?1",
            params![schedule_id],
        )?;
        Ok(n > 0)
    }

    pub fn add_ai_schedule_run(
        &self,
        schedule_id: &str,
        task_id: &str,
        trigger: &str,
        status: &str,
        summary: &str,
        error: &str,
    ) -> rusqlite::Result<AiScheduleRun> {
        let now = now_unix_f64();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            r#"
            INSERT INTO ai_schedule_runs
            (schedule_id, task_id, trigger, status, summary, error, started_at, finished_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL)
            "#,
            params![schedule_id, task_id, trigger, status, summary, error, now],
        )?;
        let id = conn.last_insert_rowid();
        let _ = conn.execute(
            r#"
            DELETE FROM ai_schedule_runs
            WHERE schedule_id = ?1 AND id NOT IN (
                SELECT id FROM ai_schedule_runs WHERE schedule_id = ?1
                ORDER BY started_at DESC, id DESC LIMIT 20
            )
            "#,
            params![schedule_id],
        );
        conn.query_row(
            "SELECT * FROM ai_schedule_runs WHERE id = ?1",
            params![id],
            |r| {
                Ok(AiScheduleRun {
                    id: r.get("id")?,
                    schedule_id: r.get("schedule_id")?,
                    task_id: r.get("task_id")?,
                    trigger: r.get("trigger")?,
                    status: r.get("status")?,
                    summary: r.get("summary")?,
                    error: r.get("error")?,
                    started_at: r.get("started_at")?,
                    finished_at: r.get("finished_at")?,
                })
            },
        )
    }

    pub fn update_ai_schedule_run(
        &self,
        run_id: i64,
        status: &str,
        summary: &str,
        error: &str,
    ) {
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.execute(
                "UPDATE ai_schedule_runs SET status = ?1, summary = ?2, error = ?3, finished_at = ?4 WHERE id = ?5",
                params![status, summary, error, now_unix_f64(), run_id],
            );
        }
    }

    pub fn list_ai_schedule_runs(
        &self,
        schedule_id: &str,
        limit: usize,
    ) -> rusqlite::Result<Vec<AiScheduleRun>> {
        let lim = limit.clamp(1, 50) as i64;
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT * FROM ai_schedule_runs WHERE schedule_id = ?1 ORDER BY started_at DESC, id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![schedule_id, lim], |r| {
            Ok(AiScheduleRun {
                id: r.get("id")?,
                schedule_id: r.get("schedule_id")?,
                task_id: r.get("task_id")?,
                trigger: r.get("trigger")?,
                status: r.get("status")?,
                summary: r.get("summary")?,
                error: r.get("error")?,
                started_at: r.get("started_at")?,
                finished_at: r.get("finished_at")?,
            })
        })?;
        rows.collect()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_ai_task_run(
        &self,
        task_id: &str,
        instruction: &str,
        model: &str,
        engine: &str,
        status: &str,
        summary: &str,
        error: &str,
        step_count: usize,
        tool_calls: usize,
        screenshots: usize,
        elapsed_ms: u64,
        steps_log_json: &str,
        plan_json: &str,
        finished: bool,
    ) {
        if task_id.trim().is_empty() {
            return;
        }
        let now = now_unix_f64();
        let finished_at: Option<f64> = if finished { Some(now) } else { None };
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.execute(
                r#"
                INSERT INTO ai_task_runs (
                    task_id, instruction, model, engine, status, summary, error,
                    step_count, tool_calls, screenshots, elapsed_ms,
                    steps_log_json, plan_json, started_at, updated_at, finished_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14, ?15)
                ON CONFLICT(task_id) DO UPDATE SET
                    status = excluded.status,
                    summary = excluded.summary,
                    error = excluded.error,
                    step_count = excluded.step_count,
                    tool_calls = excluded.tool_calls,
                    screenshots = excluded.screenshots,
                    elapsed_ms = excluded.elapsed_ms,
                    steps_log_json = excluded.steps_log_json,
                    plan_json = excluded.plan_json,
                    updated_at = excluded.updated_at,
                    finished_at = COALESCE(excluded.finished_at, ai_task_runs.finished_at)
                "#,
                params![
                    task_id,
                    instruction,
                    model,
                    engine,
                    status,
                    summary,
                    error,
                    step_count as i64,
                    tool_calls as i64,
                    screenshots as i64,
                    elapsed_ms as i64,
                    steps_log_json,
                    plan_json,
                    now,
                    finished_at,
                ],
            );
            // Retain only the latest 30 task logs so the DB stays compact.
            let _ = conn.execute(
                "DELETE FROM ai_task_runs WHERE task_id NOT IN (SELECT task_id FROM ai_task_runs ORDER BY started_at DESC LIMIT 30)",
                [],
            );
        }
    }

    pub fn list_ai_task_runs(&self, limit: usize) -> Vec<serde_json::Value> {
        let lim = limit.clamp(1, 30) as i64;
        let Ok(conn) = self.conn.lock() else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT task_id, instruction, model, engine, status, summary, error, step_count, tool_calls, screenshots, elapsed_ms, steps_log_json, plan_json, started_at, updated_at, finished_at FROM ai_task_runs ORDER BY started_at DESC LIMIT ?1",
        ) else {
            return Vec::new();
        };
        let rows = stmt.query_map(params![lim], |r| {
            let logs_raw: String = r.get(11)?;
            let plan_raw: String = r.get(12)?;
            let steps_log: serde_json::Value = serde_json::from_str(&logs_raw).unwrap_or_else(|_| serde_json::json!([]));
            let plan: serde_json::Value = serde_json::from_str(&plan_raw).unwrap_or_else(|_| serde_json::json!([]));
            Ok(serde_json::json!({
                "task_id": r.get::<_, String>(0)?,
                "instruction": r.get::<_, String>(1)?,
                "model": r.get::<_, String>(2)?,
                "engine": r.get::<_, String>(3)?,
                "status": r.get::<_, String>(4)?,
                "summary": r.get::<_, String>(5)?,
                "error": r.get::<_, String>(6)?,
                "step_count": r.get::<_, i64>(7)?,
                "tool_calls": r.get::<_, i64>(8)?,
                "screenshots": r.get::<_, i64>(9)?,
                "elapsed_ms": r.get::<_, i64>(10)?,
                "steps_log": steps_log,
                "plan": plan,
                "started_at": r.get::<_, f64>(13)?,
                "updated_at": r.get::<_, f64>(14)?,
                "finished_at": r.get::<_, Option<f64>>(15)?,
            }))
        });
        match rows {
            Ok(it) => it.flatten().collect(),
            Err(_) => Vec::new(),
        }
    }

    // ---------------- Cognitive Episodic Memory (FTS5) ----------------

    pub fn upsert_memory_episode(&self, ep: &MemoryEpisode) {
        if ep.task_id.trim().is_empty() || ep.instruction.trim().is_empty() {
            return;
        }
        let fts_doc = segment_for_fts5_index(&format!(
            "{} {} {} {} {}",
            ep.instruction, ep.entities, ep.apps, ep.learned_note, ep.summary
        ));
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.execute(
                r#"
                INSERT INTO ai_memory_episodes (
                    task_id, instruction, summary, entities, apps, learned_note, status, created_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                ON CONFLICT(task_id) DO UPDATE SET
                    summary = CASE WHEN excluded.summary != '' THEN excluded.summary ELSE ai_memory_episodes.summary END,
                    entities = CASE WHEN excluded.entities != '' THEN excluded.entities ELSE ai_memory_episodes.entities END,
                    apps = CASE WHEN excluded.apps != '' THEN excluded.apps ELSE ai_memory_episodes.apps END,
                    learned_note = CASE WHEN excluded.learned_note != '' THEN excluded.learned_note ELSE ai_memory_episodes.learned_note END,
                    status = excluded.status
                "#,
                params![
                    ep.task_id,
                    ep.instruction,
                    ep.summary,
                    ep.entities,
                    ep.apps,
                    ep.learned_note,
                    ep.status,
                    ep.created_at,
                ],
            );
            let _ = conn.execute(
                "DELETE FROM ai_memory_fts WHERE task_id = ?1",
                params![ep.task_id],
            );
            if !fts_doc.is_empty() {
                let _ = conn.execute(
                    "INSERT INTO ai_memory_fts (task_id, fts_tokens) VALUES (?1, ?2)",
                    params![ep.task_id, fts_doc],
                );
            }
            let _ = conn.execute(
                "DELETE FROM ai_memory_episodes WHERE task_id NOT IN (SELECT task_id FROM ai_memory_episodes ORDER BY created_at DESC LIMIT 500)",
                [],
            );
            let _ = conn.execute(
                "DELETE FROM ai_memory_fts WHERE task_id NOT IN (SELECT task_id FROM ai_memory_episodes)",
                [],
            );
        }
    }

    pub fn get_memory_episode(&self, task_id: &str) -> Option<MemoryEpisode> {
        let conn = self.conn.lock().ok()?;
        conn.query_row(
            "SELECT task_id, instruction, summary, entities, apps, learned_note, status, created_at FROM ai_memory_episodes WHERE task_id = ?1",
            params![task_id],
            row_to_memory_episode,
        )
        .optional()
        .ok()
        .flatten()
    }

    pub fn list_recent_memory_episodes(&self, within_secs: f64, limit: usize) -> Vec<MemoryEpisode> {
        let lim = limit.clamp(1, 20) as i64;
        let cutoff = (now_unix_f64() - within_secs).max(0.0);
        let Ok(conn) = self.conn.lock() else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT task_id, instruction, summary, entities, apps, learned_note, status, created_at FROM ai_memory_episodes WHERE created_at >= ?1 ORDER BY created_at DESC LIMIT ?2",
        ) else {
            return Vec::new();
        };
        let mut out: Vec<MemoryEpisode> = stmt
            .query_map(params![cutoff, lim], row_to_memory_episode)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .collect();
        out.reverse();
        out
    }

    pub fn search_memory_episodes(&self, query: &str, limit: usize) -> Vec<MemoryEpisode> {
        let lim = limit.clamp(1, 20) as i64;
        let Some(match_expr) = build_fts5_match_query(query) else {
            return Vec::new();
        };
        let Ok(conn) = self.conn.lock() else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare(
            r#"
            SELECT e.task_id, e.instruction, e.summary, e.entities, e.apps, e.learned_note, e.status, e.created_at
            FROM ai_memory_fts f
            JOIN ai_memory_episodes e ON e.task_id = f.task_id
            WHERE ai_memory_fts MATCH ?1
            ORDER BY bm25(ai_memory_fts), e.created_at DESC
            LIMIT ?2
            "#,
        ) else {
            return Vec::new();
        };
        stmt.query_map(params![match_expr, lim], row_to_memory_episode)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .collect()
    }

    pub fn count_memory_episodes(&self) -> usize {
        let Ok(conn) = self.conn.lock() else {
            return 0;
        };
        conn.query_row("SELECT COUNT(*) FROM ai_memory_episodes", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap_or(0)
        .max(0) as usize
    }

    pub fn clear_memory_episodes(&self) -> usize {
        let Ok(conn) = self.conn.lock() else {
            return 0;
        };
        let deleted = conn.execute("DELETE FROM ai_memory_episodes", []).unwrap_or(0);
        let _ = conn.execute("DELETE FROM ai_memory_fts", []);
        deleted
    }
}

fn row_to_memory_episode(r: &Row<'_>) -> rusqlite::Result<MemoryEpisode> {
    Ok(MemoryEpisode {
        task_id: r.get(0)?,
        instruction: r.get(1)?,
        summary: r.get(2)?,
        entities: r.get(3)?,
        apps: r.get(4)?,
        learned_note: r.get(5)?,
        status: r.get(6)?,
        created_at: r.get(7)?,
    })
}

fn is_cjk_ideograph(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2B73F
    )
}

pub fn segment_for_fts5_index(text: &str) -> String {
    let mut tokens: Vec<String> = Vec::new();
    let mut cjk_run: Vec<char> = Vec::new();
    let mut ascii_run = String::new();

    let flush_cjk = |run: &mut Vec<char>, out: &mut Vec<String>| {
        if run.is_empty() {
            return;
        }
        for ch in run.iter() {
            out.push(ch.to_string());
        }
        for pair in run.windows(2) {
            let mut bg = String::with_capacity(8);
            bg.push(pair[0]);
            bg.push(pair[1]);
            out.push(bg);
        }
        run.clear();
    };

    let flush_ascii = |run: &mut String, out: &mut Vec<String>| {
        if !run.is_empty() {
            out.push(run.to_ascii_lowercase());
            run.clear();
        }
    };

    for ch in text.chars() {
        if is_cjk_ideograph(ch) {
            flush_ascii(&mut ascii_run, &mut tokens);
            cjk_run.push(ch);
        } else if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            flush_cjk(&mut cjk_run, &mut tokens);
            ascii_run.push(ch);
        } else {
            flush_cjk(&mut cjk_run, &mut tokens);
            flush_ascii(&mut ascii_run, &mut tokens);
        }
    }
    flush_cjk(&mut cjk_run, &mut tokens);
    flush_ascii(&mut ascii_run, &mut tokens);
    tokens.join(" ")
}

pub fn build_fts5_match_query(query: &str) -> Option<String> {
    let mut groups: Vec<String> = Vec::new();
    let mut cjk_run: Vec<char> = Vec::new();
    let mut ascii_run = String::new();

    let flush_cjk = |run: &mut Vec<char>, out: &mut Vec<String>| {
        if run.is_empty() {
            return;
        }
        if run.len() == 1 {
            out.push(format!("\"{}\"", run[0]));
        } else {
            let bigrams: Vec<String> = run
                .windows(2)
                .map(|w| format!("\"{}{}\"", w[0], w[1]))
                .collect();
            if bigrams.len() == 1 {
                out.push(bigrams[0].clone());
            } else {
                out.push(format!("({})", bigrams.join(" AND ")));
            }
        }
        run.clear();
    };

    let flush_ascii = |run: &mut String, out: &mut Vec<String>| {
        let trimmed = run.trim_matches(['_', '-']);
        if !trimmed.is_empty() {
            out.push(format!("\"{}\"", trimmed.to_ascii_lowercase()));
        }
        run.clear();
    };

    for ch in query.chars() {
        if is_cjk_ideograph(ch) {
            flush_ascii(&mut ascii_run, &mut groups);
            cjk_run.push(ch);
        } else if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            flush_cjk(&mut cjk_run, &mut groups);
            ascii_run.push(ch);
        } else {
            flush_cjk(&mut cjk_run, &mut groups);
            flush_ascii(&mut ascii_run, &mut groups);
        }
    }
    flush_cjk(&mut cjk_run, &mut groups);
    flush_ascii(&mut ascii_run, &mut groups);

    groups.dedup();
    if groups.is_empty() {
        None
    } else {
        Some(groups.join(" OR "))
    }
}
