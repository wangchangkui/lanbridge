import os
import secrets
import sqlite3
import threading
import time
import hashlib
from contextlib import closing, contextmanager
from typing import Optional, List, Dict, Any, Iterator

from paths import get_default_save_dir

MAX_CLIPBOARD_ITEMS = 100
DEFAULT_SERVER_PORT = 8787


class Database:
    def __init__(self, data_dir: str):
        self.data_dir = data_dir
        self.db_path = os.path.join(data_dir, "lanbridge.db")
        self.clip_img_dir = os.path.join(data_dir, "clip_images")
        self.files_dir = os.path.join(data_dir, "files")
        self.tmp_dir = os.path.join(data_dir, "tmp_uploads")

        os.makedirs(self.data_dir, exist_ok=True)
        os.makedirs(self.clip_img_dir, exist_ok=True)
        os.makedirs(self.files_dir, exist_ok=True)
        os.makedirs(self.tmp_dir, exist_ok=True)

        self._lock = threading.RLock()
        self._init_schema()

    @contextmanager
    def _connect(self) -> Iterator[sqlite3.Connection]:
        # SQLite's transaction context commits or rolls back but leaves the file open.
        with closing(sqlite3.connect(self.db_path, timeout=15, check_same_thread=False)) as conn, conn:
            conn.row_factory = sqlite3.Row
            conn.execute("PRAGMA journal_mode=WAL")
            conn.execute("PRAGMA synchronous=NORMAL")
            yield conn

    def _init_schema(self):
        with self._lock, self._connect() as conn:
            conn.executescript(
                """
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
                """
            )
            # Safe schema migration: add file_path column to shared_files if missing
            cols = {r["name"] for r in conn.execute("PRAGMA table_info(shared_files)").fetchall()}
            if "file_path" not in cols:
                conn.execute("ALTER TABLE shared_files ADD COLUMN file_path TEXT NOT NULL DEFAULT ''")

            # Default settings
            default_save_dir = get_default_save_dir()
            try:
                os.makedirs(default_save_dir, exist_ok=True)
            except OSError:
                default_save_dir = self.files_dir
            conn.execute(
                "INSERT OR IGNORE INTO settings(key, value) VALUES ('auto_sync_to_windows', '1')"
            )
            conn.execute(
                "INSERT OR IGNORE INTO settings(key, value) VALUES ('watcher_enabled', '1')"
            )
            conn.execute(
                "INSERT OR IGNORE INTO settings(key, value) VALUES ('screenshot_hotkey_enabled', '1')"
            )
            conn.execute(
                "INSERT OR IGNORE INTO settings(key, value) VALUES ('remote_control_enabled', '1')"
            )
            default_pin = f"{secrets.randbelow(9000) + 1000}"
            conn.execute(
                "INSERT OR IGNORE INTO settings(key, value) VALUES ('remote_pin', ?)",
                (default_pin,),
            )
            conn.execute(
                "INSERT OR IGNORE INTO settings(key, value) VALUES ('save_dir', ?)",
                (default_save_dir,),
            )
            conn.commit()

    # ---------------- Settings ----------------

    def get_save_dir(self) -> str:
        with self._lock, self._connect() as conn:
            row = conn.execute("SELECT value FROM settings WHERE key = 'save_dir'").fetchone()
            target = (row["value"] if row and row["value"] else "").strip() or get_default_save_dir()
        try:
            os.makedirs(target, exist_ok=True)
            return target
        except OSError:
            os.makedirs(self.files_dir, exist_ok=True)
            return self.files_dir

    def set_save_dir(self, new_dir: str) -> str:
        cleaned = os.path.abspath(new_dir.strip())
        os.makedirs(cleaned, exist_ok=True)
        with self._lock, self._connect() as conn:
            conn.execute(
                "INSERT OR REPLACE INTO settings(key, value) VALUES ('save_dir', ?)",
                (cleaned,),
            )
            conn.commit()
        return cleaned

    def get_remote_pin(self) -> str:
        with self._lock, self._connect() as conn:
            row = conn.execute("SELECT value FROM settings WHERE key = 'remote_pin'").fetchone()
            return (row["value"] if row and row["value"] else "").strip()

    def set_remote_pin(self, new_pin: str) -> str:
        cleaned = (new_pin or "").strip()[:24]
        with self._lock, self._connect() as conn:
            conn.execute(
                "INSERT OR REPLACE INTO settings(key, value) VALUES ('remote_pin', ?)",
                (cleaned,),
            )
            conn.commit()
        return cleaned

    def get_or_create_remote_secret(self) -> bytes:
        with self._lock, self._connect() as conn:
            row = conn.execute(
                "SELECT value FROM settings WHERE key = 'remote_hmac_secret'"
            ).fetchone()
            hex_val = (row["value"] if row and row["value"] else "").strip()
            if len(hex_val) >= 64:
                try:
                    return bytes.fromhex(hex_val)
                except ValueError:
                    pass
            fresh = secrets.token_hex(32)
            conn.execute(
                "INSERT OR REPLACE INTO settings(key, value) VALUES ('remote_hmac_secret', ?)",
                (fresh,),
            )
            conn.commit()
            return bytes.fromhex(fresh)

    def get_server_port(self, default: int = DEFAULT_SERVER_PORT) -> int:
        with self._lock, self._connect() as conn:
            row = conn.execute("SELECT value FROM settings WHERE key = 'server_port'").fetchone()
            raw = (row["value"] if row and row["value"] else "").strip()
        try:
            val = int(raw)
            if 1024 <= val <= 65535:
                return val
        except (TypeError, ValueError):
            pass
        return default

    def set_server_port(self, new_port: int) -> int:
        try:
            val = int(str(new_port).strip())
        except (TypeError, ValueError):
            raise ValueError("请输入有效的数字端口号（1024 ~ 65535）")
        if not (1024 <= val <= 65535):
            raise ValueError("端口号需在 1024 ~ 65535 之间")
        with self._lock, self._connect() as conn:
            conn.execute(
                "INSERT OR REPLACE INTO settings(key, value) VALUES ('server_port', ?)",
                (str(val),),
            )
            conn.commit()
        return val

    def get_settings(self) -> Dict[str, Any]:
        with self._lock, self._connect() as conn:
            rows = conn.execute("SELECT key, value FROM settings").fetchall()
            raw = {r["key"]: r["value"] for r in rows}
            save_dir = (raw.get("save_dir") or "").strip() or get_default_save_dir()
            pin_val = (raw.get("remote_pin") or "").strip()
            try:
                srv_port = int((raw.get("server_port") or "").strip())
                if not (1024 <= srv_port <= 65535):
                    srv_port = DEFAULT_SERVER_PORT
            except (TypeError, ValueError):
                srv_port = DEFAULT_SERVER_PORT
            raw_backend = (raw.get("capture_backend") or "auto").strip().lower()
            cap_backend = raw_backend if raw_backend in ("auto", "wgc", "dxgi") else "auto"
            return {
                "auto_sync_to_windows": raw.get("auto_sync_to_windows", "1") == "1",
                "watcher_enabled": raw.get("watcher_enabled", "1") == "1",
                "screenshot_hotkey_enabled": raw.get("screenshot_hotkey_enabled", "1") == "1",
                "remote_control_enabled": raw.get("remote_control_enabled", "1") == "1",
                "remote_pin_required": bool(pin_val),
                "capture_backend": cap_backend,
                "save_dir": save_dir,
                "server_port": srv_port,
            }

    def set_capture_backend(self, mode: str) -> str:
        norm = (mode or "auto").strip().lower()
        if norm not in ("auto", "wgc", "dxgi"):
            norm = "auto"
        self.set_kv("capture_backend", norm)
        return norm

    def set_setting(self, key: str, value: bool) -> Dict[str, Any]:
        with self._lock, self._connect() as conn:
            conn.execute(
                "INSERT OR REPLACE INTO settings(key, value) VALUES (?, ?)",
                (key, "1" if value else "0"),
            )
            conn.commit()
        return self.get_settings()

    def get_kv(self, key: str, default: str = "") -> str:
        with self._lock, self._connect() as conn:
            row = conn.execute("SELECT value FROM settings WHERE key = ?", (key,)).fetchone()
            return str(row["value"]) if (row is not None and row["value"] is not None) else default

    def set_kv(self, key: str, value: str) -> None:
        with self._lock, self._connect() as conn:
            conn.execute(
                "INSERT OR REPLACE INTO settings(key, value) VALUES (?, ?)",
                (key, str(value)),
            )
            conn.commit()

    # ---------------- Clipboard ----------------

    @staticmethod
    def hash_text(text: str) -> str:
        return hashlib.sha256(("text:" + text).encode("utf-8", errors="replace")).hexdigest()

    @staticmethod
    def hash_bytes(data: bytes) -> str:
        return hashlib.sha256(b"img:" + data).hexdigest()

    def _row_to_clip(self, row: sqlite3.Row) -> Dict[str, Any]:
        d = dict(row)
        d["pinned"] = bool(d["pinned"])
        if d.get("image_filename"):
            d["image_url"] = f"/api/clipboard/image/{d['image_filename']}"
        else:
            d["image_url"] = None
        return d

    def add_clipboard_item(
        self,
        content_type: str,
        content: str,
        content_hash: str,
        source: str,
        source_label: str,
        image_filename: Optional[str] = None,
        image_width: int = 0,
        image_height: int = 0,
    ) -> Dict[str, Any]:
        now = time.time()
        with self._lock, self._connect() as conn:
            # If the exact latest unpinned/matching item has the same hash, bump it to top instead of duplicating
            existing = conn.execute(
                "SELECT * FROM clipboard_items WHERE content_hash = ? ORDER BY updated_at DESC LIMIT 1",
                (content_hash,),
            ).fetchone()

            if existing:
                # If a duplicate image file was just written, remove the redundant new file
                if image_filename and existing["image_filename"] and image_filename != existing["image_filename"]:
                    new_path = os.path.join(self.clip_img_dir, image_filename)
                    if os.path.exists(new_path):
                        try:
                            os.remove(new_path)
                        except OSError:
                            pass
                conn.execute(
                    "UPDATE clipboard_items SET updated_at = ?, source = ?, source_label = ? WHERE id = ?",
                    (now, source, source_label, existing["id"]),
                )
                conn.commit()
                updated = conn.execute(
                    "SELECT * FROM clipboard_items WHERE id = ?", (existing["id"],)
                ).fetchone()
                return self._row_to_clip(updated)

            cur = conn.execute(
                """
                INSERT INTO clipboard_items
                (content_type, content, image_filename, image_width, image_height,
                 content_hash, source, source_label, pinned, created_at, updated_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?)
                """,
                (
                    content_type,
                    content,
                    image_filename,
                    image_width,
                    image_height,
                    content_hash,
                    source,
                    source_label,
                    now,
                    now,
                ),
            )
            new_id = cur.lastrowid
            self._prune_clipboard(conn)
            conn.commit()
            row = conn.execute("SELECT * FROM clipboard_items WHERE id = ?", (new_id,)).fetchone()
            return self._row_to_clip(row)

    def _prune_clipboard(self, conn: sqlite3.Connection):
        """Keep at most MAX_CLIPBOARD_ITEMS unpinned entries (pinned items are preserved)."""
        overflow = conn.execute(
            """
            SELECT id, image_filename FROM clipboard_items
            WHERE pinned = 0
            ORDER BY updated_at DESC
            LIMIT -1 OFFSET ?
            """,
            (MAX_CLIPBOARD_ITEMS,),
        ).fetchall()
        for row in overflow:
            conn.execute("DELETE FROM clipboard_items WHERE id = ?", (row["id"],))
            if row["image_filename"]:
                path = os.path.join(self.clip_img_dir, row["image_filename"])
                if os.path.exists(path):
                    try:
                        os.remove(path)
                    except OSError:
                        pass

    def list_clipboard_items(
        self, search: str = "", source: str = "", pinned_only: bool = False, limit: int = 200
    ) -> List[Dict[str, Any]]:
        clauses = []
        params: List[Any] = []
        if search:
            clauses.append("content LIKE ?")
            params.append(f"%{search}%")
        if source and source in ("windows", "web"):
            clauses.append("source = ?")
            params.append(source)
        if pinned_only:
            clauses.append("pinned = 1")

        where = f"WHERE {' AND '.join(clauses)}" if clauses else ""
        sql = f"""
            SELECT * FROM clipboard_items
            {where}
            ORDER BY pinned DESC, updated_at DESC
            LIMIT ?
        """
        params.append(min(max(limit, 1), 200))
        with self._lock, self._connect() as conn:
            rows = conn.execute(sql, params).fetchall()
            return [self._row_to_clip(r) for r in rows]

    def get_clipboard_item(self, item_id: int) -> Optional[Dict[str, Any]]:
        with self._lock, self._connect() as conn:
            row = conn.execute("SELECT * FROM clipboard_items WHERE id = ?", (item_id,)).fetchone()
            return self._row_to_clip(row) if row else None

    def toggle_pin_clipboard(self, item_id: int) -> Optional[Dict[str, Any]]:
        with self._lock, self._connect() as conn:
            row = conn.execute("SELECT * FROM clipboard_items WHERE id = ?", (item_id,)).fetchone()
            if not row:
                return None
            new_pin = 0 if row["pinned"] else 1
            conn.execute("UPDATE clipboard_items SET pinned = ? WHERE id = ?", (new_pin, item_id))
            conn.commit()
            updated = conn.execute("SELECT * FROM clipboard_items WHERE id = ?", (item_id,)).fetchone()
            return self._row_to_clip(updated)

    def delete_clipboard_item(self, item_id: int) -> bool:
        with self._lock, self._connect() as conn:
            row = conn.execute(
                "SELECT image_filename FROM clipboard_items WHERE id = ?", (item_id,)
            ).fetchone()
            if not row:
                return False
            conn.execute("DELETE FROM clipboard_items WHERE id = ?", (item_id,))
            conn.commit()
            if row["image_filename"]:
                path = os.path.join(self.clip_img_dir, row["image_filename"])
                if os.path.exists(path):
                    try:
                        os.remove(path)
                    except OSError:
                        pass
            return True

    def clear_clipboard(self, include_pinned: bool = False) -> int:
        with self._lock, self._connect() as conn:
            if include_pinned:
                rows = conn.execute("SELECT image_filename FROM clipboard_items").fetchall()
                cur = conn.execute("DELETE FROM clipboard_items")
            else:
                rows = conn.execute(
                    "SELECT image_filename FROM clipboard_items WHERE pinned = 0"
                ).fetchall()
                cur = conn.execute("DELETE FROM clipboard_items WHERE pinned = 0")
            conn.commit()
            for r in rows:
                if r["image_filename"]:
                    path = os.path.join(self.clip_img_dir, r["image_filename"])
                    if os.path.exists(path):
                        try:
                            os.remove(path)
                        except OSError:
                            pass
            return cur.rowcount

    # ---------------- Shared Files ----------------

    def resolve_file_path(self, row_or_dict) -> str:
        fp = (row_or_dict["file_path"] if "file_path" in row_or_dict.keys() else "") or ""
        if fp:
            return fp
        return os.path.join(self.files_dir, row_or_dict["stored_name"])

    def add_shared_file(
        self,
        file_id: str,
        original_name: str,
        stored_name: str,
        size: int,
        mime_type: str,
        source: str = "web",
        file_path: str = "",
    ) -> Dict[str, Any]:
        now = time.time()
        with self._lock, self._connect() as conn:
            conn.execute(
                """
                INSERT INTO shared_files (id, original_name, stored_name, file_path, size, mime_type, source, created_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                """,
                (file_id, original_name, stored_name, file_path, size, mime_type, source, now),
            )
            conn.commit()
            row = conn.execute("SELECT * FROM shared_files WHERE id = ?", (file_id,)).fetchone()
            return self._row_to_file(row)

    def _row_to_file(self, row: sqlite3.Row) -> Dict[str, Any]:
        d = dict(row)
        d["file_path"] = self.resolve_file_path(row)
        d["download_url"] = f"/api/files/{d['id']}/download"
        return d

    def list_shared_files(self) -> List[Dict[str, Any]]:
        with self._lock, self._connect() as conn:
            rows = conn.execute("SELECT * FROM shared_files ORDER BY created_at DESC").fetchall()
            # Filter out any missing files cleanly
            result = []
            for r in rows:
                full_path = self.resolve_file_path(r)
                if os.path.exists(full_path):
                    result.append(self._row_to_file(r))
            return result

    def get_shared_file(self, file_id: str) -> Optional[Dict[str, Any]]:
        with self._lock, self._connect() as conn:
            row = conn.execute("SELECT * FROM shared_files WHERE id = ?", (file_id,)).fetchone()
            return self._row_to_file(row) if row else None

    def delete_shared_file(self, file_id: str) -> bool:
        with self._lock, self._connect() as conn:
            row = conn.execute("SELECT * FROM shared_files WHERE id = ?", (file_id,)).fetchone()
            if not row:
                return False
            conn.execute("DELETE FROM shared_files WHERE id = ?", (file_id,))
            conn.commit()
            path = self.resolve_file_path(row)
            if os.path.exists(path):
                try:
                    os.remove(path)
                except OSError:
                    pass
            return True

    # ---------------- Upload Sessions (Resumable) ----------------

    def find_upload_session_by_fingerprint(self, fingerprint: str) -> Optional[Dict[str, Any]]:
        with self._lock, self._connect() as conn:
            row = conn.execute(
                "SELECT * FROM upload_sessions WHERE fingerprint = ? ORDER BY updated_at DESC LIMIT 1",
                (fingerprint,),
            ).fetchone()
            return dict(row) if row else None

    def get_upload_session(self, upload_id: str) -> Optional[Dict[str, Any]]:
        with self._lock, self._connect() as conn:
            row = conn.execute(
                "SELECT * FROM upload_sessions WHERE upload_id = ?", (upload_id,)
            ).fetchone()
            return dict(row) if row else None

    def create_upload_session(
        self,
        upload_id: str,
        fingerprint: str,
        filename: str,
        total_size: int,
        chunk_size: int,
        total_chunks: int,
        mime_type: str,
        source: str = "web",
    ) -> Dict[str, Any]:
        now = time.time()
        with self._lock, self._connect() as conn:
            conn.execute(
                """
                INSERT INTO upload_sessions
                (upload_id, fingerprint, filename, total_size, chunk_size, total_chunks, mime_type, source, created_at, updated_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                """,
                (
                    upload_id,
                    fingerprint,
                    filename,
                    total_size,
                    chunk_size,
                    total_chunks,
                    mime_type,
                    source,
                    now,
                    now,
                ),
            )
            conn.commit()
            row = conn.execute(
                "SELECT * FROM upload_sessions WHERE upload_id = ?", (upload_id,)
            ).fetchone()
            return dict(row)

    def touch_upload_session(self, upload_id: str):
        with self._lock, self._connect() as conn:
            conn.execute(
                "UPDATE upload_sessions SET updated_at = ? WHERE upload_id = ?",
                (time.time(), upload_id),
            )
            conn.commit()

    def list_upload_sessions(self) -> List[Dict[str, Any]]:
        with self._lock, self._connect() as conn:
            rows = conn.execute(
                "SELECT * FROM upload_sessions ORDER BY updated_at DESC"
            ).fetchall()
            return [dict(r) for r in rows]

    def delete_upload_session(self, upload_id: str):
        with self._lock, self._connect() as conn:
            conn.execute("DELETE FROM upload_sessions WHERE upload_id = ?", (upload_id,))
            conn.commit()

    # ---------------- AI Scheduled Tasks ----------------

    def _row_to_schedule(self, row: sqlite3.Row) -> Dict[str, Any]:
        d = dict(row)
        d["enabled"] = bool(d.get("enabled"))
        return d

    def create_ai_schedule(
        self,
        schedule_id: str,
        title: str,
        instruction: str,
        raw_prompt: str,
        cron_expr: str,
        schedule_text: str,
        next_run_at: Optional[float],
        enabled: bool = True,
        monitor_id: int = 0,
    ) -> Dict[str, Any]:
        now = time.time()
        with self._lock, self._connect() as conn:
            conn.execute(
                """
                INSERT INTO ai_scheduled_tasks
                (id, title, instruction, raw_prompt, cron_expr, schedule_text, enabled, monitor_id,
                 next_run_at, last_status, last_summary, last_error, run_count, created_at, updated_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'idle', '', '', 0, ?, ?)
                """,
                (
                    schedule_id,
                    title,
                    instruction,
                    raw_prompt,
                    cron_expr,
                    schedule_text,
                    1 if enabled else 0,
                    int(monitor_id),
                    next_run_at,
                    now,
                    now,
                ),
            )
            conn.commit()
            row = conn.execute("SELECT * FROM ai_scheduled_tasks WHERE id = ?", (schedule_id,)).fetchone()
            return self._row_to_schedule(row)

    def list_ai_schedules(self) -> List[Dict[str, Any]]:
        with self._lock, self._connect() as conn:
            rows = conn.execute(
                """
                SELECT * FROM ai_scheduled_tasks
                ORDER BY enabled DESC,
                         CASE WHEN next_run_at IS NULL THEN 1 ELSE 0 END ASC,
                         next_run_at ASC,
                         created_at DESC
                """
            ).fetchall()
            return [self._row_to_schedule(r) for r in rows]

    def get_ai_schedule(self, schedule_id: str) -> Optional[Dict[str, Any]]:
        with self._lock, self._connect() as conn:
            row = conn.execute(
                "SELECT * FROM ai_scheduled_tasks WHERE id = ?", (schedule_id,)
            ).fetchone()
            return self._row_to_schedule(row) if row else None

    def update_ai_schedule(self, schedule_id: str, **fields) -> Optional[Dict[str, Any]]:
        allowed = {
            "title", "instruction", "raw_prompt", "cron_expr", "schedule_text",
            "enabled", "monitor_id", "next_run_at", "last_run_at",
            "last_status", "last_summary", "last_error", "run_count",
        }
        updates = {k: v for k, v in fields.items() if k in allowed}
        if not updates:
            return self.get_ai_schedule(schedule_id)
        if "enabled" in updates:
            updates["enabled"] = 1 if updates["enabled"] else 0
        updates["updated_at"] = time.time()
        cols = ", ".join(f"{k} = ?" for k in updates)
        vals = list(updates.values()) + [schedule_id]
        with self._lock, self._connect() as conn:
            cur = conn.execute(f"UPDATE ai_scheduled_tasks SET {cols} WHERE id = ?", vals)
            if cur.rowcount == 0:
                return None
            conn.commit()
            row = conn.execute(
                "SELECT * FROM ai_scheduled_tasks WHERE id = ?", (schedule_id,)
            ).fetchone()
            return self._row_to_schedule(row) if row else None

    def delete_ai_schedule(self, schedule_id: str) -> bool:
        with self._lock, self._connect() as conn:
            conn.execute("DELETE FROM ai_schedule_runs WHERE schedule_id = ?", (schedule_id,))
            cur = conn.execute("DELETE FROM ai_scheduled_tasks WHERE id = ?", (schedule_id,))
            conn.commit()
            return cur.rowcount > 0

    def add_ai_schedule_run(
        self,
        schedule_id: str,
        task_id: str,
        trigger: str,
        status: str,
        summary: str = "",
        error: str = "",
        started_at: Optional[float] = None,
        finished_at: Optional[float] = None,
    ) -> Dict[str, Any]:
        st = started_at if started_at is not None else time.time()
        with self._lock, self._connect() as conn:
            cur = conn.execute(
                """
                INSERT INTO ai_schedule_runs
                (schedule_id, task_id, trigger, status, summary, error, started_at, finished_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                """,
                (schedule_id, task_id, trigger, status, summary, error, st, finished_at),
            )
            run_id = cur.lastrowid
            # Retain latest 20 records per schedule to keep DB compact.
            conn.execute(
                """
                DELETE FROM ai_schedule_runs
                WHERE schedule_id = ?
                  AND id NOT IN (
                      SELECT id FROM ai_schedule_runs
                      WHERE schedule_id = ?
                      ORDER BY started_at DESC, id DESC
                      LIMIT 20
                  )
                """,
                (schedule_id, schedule_id),
            )
            conn.commit()
            row = conn.execute("SELECT * FROM ai_schedule_runs WHERE id = ?", (run_id,)).fetchone()
            return dict(row)

    def update_ai_schedule_run(
        self,
        run_id: int,
        status: str,
        summary: str = "",
        error: str = "",
        finished_at: Optional[float] = None,
    ) -> None:
        fin = finished_at if finished_at is not None else time.time()
        with self._lock, self._connect() as conn:
            conn.execute(
                """
                UPDATE ai_schedule_runs
                SET status = ?, summary = ?, error = ?, finished_at = ?
                WHERE id = ?
                """,
                (status, summary, error, fin, int(run_id)),
            )
            conn.commit()

    def list_ai_schedule_runs(self, schedule_id: str, limit: int = 10) -> List[Dict[str, Any]]:
        with self._lock, self._connect() as conn:
            rows = conn.execute(
                """
                SELECT * FROM ai_schedule_runs
                WHERE schedule_id = ?
                ORDER BY started_at DESC, id DESC
                LIMIT ?
                """,
                (schedule_id, max(1, min(int(limit), 50))),
            ).fetchall()
            return [dict(r) for r in rows]
