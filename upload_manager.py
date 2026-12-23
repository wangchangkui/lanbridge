import json
import mimetypes
import os
import re
import shutil
import struct
import sys
import threading
import time
import uuid
from typing import Any, BinaryIO, Dict, List, Optional, Set, Tuple

from db import Database

DEFAULT_CHUNK_SIZE = 4 * 1024 * 1024  # 4 MB per chunk
MAX_CHUNK_SIZE = 64 * 1024 * 1024
MIN_CHUNK_SIZE = 256 * 1024
COPY_BUFFER = 1024 * 1024
TOUCH_INTERVAL_S = 10.0
PART_SUFFIX = ".lanbridge-part"


def sanitize_filename(name: str) -> str:
    """Keep Unicode/Chinese filenames intact while stripping path traversal and illegal Windows chars."""
    name = os.path.basename(name.replace("\\", "/")).strip()
    name = re.sub(r'[<>:"/\\|?*\x00-\x1f]', "_", name)
    if not name or name in (".", ".."):
        name = f"file_{uuid.uuid4().hex[:8]}"
    return name[:200]


def _set_hidden(path: str, hidden: bool) -> None:
    if sys.platform != "win32":
        return
    try:
        import ctypes

        attrs = ctypes.windll.kernel32.GetFileAttributesW(path)
        if attrs == -1 or attrs == 0xFFFFFFFF:
            return
        attrs = (attrs | 0x2) if hidden else (attrs & ~0x2)
        ctypes.windll.kernel32.SetFileAttributesW(path, attrs or 0x80)
    except Exception:
        pass


class ResumableUploadManager:
    """Resumable chunked upload.

    New sessions use *direct* mode: every chunk is written straight into a single hidden
    ``.lanbridge-part`` file inside the destination folder at ``index * chunk_size``.
    Completion is a same-folder rename, so a 33 GB file is written to disk exactly once
    (the legacy mode wrote every byte three times: chunk files, merge file, cross-drive move).
    Finished chunk indexes are appended to a tiny ``done.bin`` journal, so resume and status
    never need to stat tens of thousands of chunk files.
    """

    def __init__(self, db: Database):
        self.db = db
        self._lock = threading.RLock()
        self._sessions: Dict[str, Dict[str, Any]] = {}
        self._done: Dict[str, Set[int]] = {}
        self._metas: Dict[str, Optional[Dict[str, Any]]] = {}
        self._touched: Dict[str, float] = {}

    # ------------------------------------------------------------------ paths & caches
    def _session_dir(self, upload_id: str) -> str:
        safe_id = re.sub(r"[^a-zA-Z0-9_-]", "", upload_id)
        return os.path.join(self.db.tmp_dir, safe_id)

    def _chunk_path(self, upload_id: str, index: int) -> str:
        return os.path.join(self._session_dir(upload_id), f"chunk_{index:07d}")

    def _meta_path(self, upload_id: str) -> str:
        return os.path.join(self._session_dir(upload_id), "meta.json")

    def _journal_path(self, upload_id: str) -> str:
        return os.path.join(self._session_dir(upload_id), "done.bin")

    def _session(self, upload_id: str) -> Optional[Dict[str, Any]]:
        with self._lock:
            cached = self._sessions.get(upload_id)
        if cached is not None:
            return cached
        row = self.db.get_upload_session(upload_id)
        if row:
            with self._lock:
                self._sessions[upload_id] = row
        return row

    def _meta(self, upload_id: str) -> Optional[Dict[str, Any]]:
        with self._lock:
            if upload_id in self._metas:
                return self._metas[upload_id]
        meta = None
        try:
            with open(self._meta_path(upload_id), "r", encoding="utf-8") as fh:
                loaded = json.load(fh)
            if isinstance(loaded, dict) and loaded.get("mode") == "direct" and loaded.get("part"):
                meta = loaded
        except (OSError, ValueError):
            meta = None
        with self._lock:
            self._metas[upload_id] = meta
        return meta

    def _done_set(self, upload_id: str, total_chunks: int) -> Set[int]:
        with self._lock:
            cached = self._done.get(upload_id)
            if cached is not None:
                return cached
            done: Set[int] = set()
            try:
                with open(self._journal_path(upload_id), "rb") as fh:
                    raw = fh.read()
                usable = len(raw) - (len(raw) % 4)
                for (idx,) in struct.iter_unpack("<I", raw[:usable]):
                    if 0 <= idx < total_chunks:
                        done.add(idx)
            except OSError:
                pass
            self._done[upload_id] = done
            return done

    def _forget(self, upload_id: str) -> None:
        with self._lock:
            for cache in (self._sessions, self._done, self._metas, self._touched):
                cache.pop(upload_id, None)

    def _touch(self, upload_id: str) -> None:
        now = time.monotonic()
        with self._lock:
            if now - self._touched.get(upload_id, 0.0) < TOUCH_INTERVAL_S:
                return
            self._touched[upload_id] = now
        self.db.touch_upload_session(upload_id)

    @staticmethod
    def _expected_size(index: int, total_chunks: int, chunk_size: int, total_size: int) -> int:
        if total_size == 0:
            return 0
        return total_size - index * chunk_size if index == total_chunks - 1 else chunk_size

    # ------------------------------------------------------------------ legacy scan
    def _scan_uploaded_chunks(self, upload_id: str, total_chunks: int, chunk_size: int, total_size: int) -> List[int]:
        meta = self._meta(upload_id)
        if meta is not None:
            if not os.path.isfile(meta["part"]):
                with self._lock:
                    self._done[upload_id] = set()
                try:
                    os.remove(self._journal_path(upload_id))
                except OSError:
                    pass
                return []
            return sorted(self._done_set(upload_id, total_chunks))
        sdir = self._session_dir(upload_id)
        if not os.path.isdir(sdir):
            return []
        done = []
        for idx in range(total_chunks):
            p = self._chunk_path(upload_id, idx)
            if os.path.isfile(p):
                expected = self._expected_size(idx, total_chunks, chunk_size, total_size)
                if total_size == 0 or os.path.getsize(p) == expected:
                    done.append(idx)
        return done

    def _uploaded_count(self, upload_id: str, total_chunks: int, chunk_size: int, total_size: int) -> int:
        if self._meta(upload_id) is not None:
            return len(self._done_set(upload_id, total_chunks))
        return len(self._scan_uploaded_chunks(upload_id, total_chunks, chunk_size, total_size))

    # ------------------------------------------------------------------ init / status
    def init_upload(
        self,
        fingerprint: str,
        filename: str,
        total_size: int,
        chunk_size: int = DEFAULT_CHUNK_SIZE,
        mime_type: str = "",
        source: str = "web",
    ) -> Dict[str, Any]:
        clean_name = sanitize_filename(filename)
        if not mime_type:
            guessed, _ = mimetypes.guess_type(clean_name)
            mime_type = guessed or "application/octet-stream"

        chunk_size = max(MIN_CHUNK_SIZE, min(int(chunk_size or DEFAULT_CHUNK_SIZE), MAX_CHUNK_SIZE))
        total_size = max(0, int(total_size))
        total_chunks = max(1, (total_size + chunk_size - 1) // chunk_size) if total_size > 0 else 1

        existing = self.db.find_upload_session_by_fingerprint(fingerprint)
        if existing and existing["total_size"] == total_size:
            sdir = self._session_dir(existing["upload_id"])
            os.makedirs(sdir, exist_ok=True)
            ex_chunk_size = existing["chunk_size"]
            ex_total_chunks = existing["total_chunks"]
            uploaded = self._scan_uploaded_chunks(existing["upload_id"], ex_total_chunks, ex_chunk_size, total_size)
            # Restart small or chunk-size-mismatched legacy sessions in the new direct mode.
            restart = ex_chunk_size != chunk_size and (len(uploaded) * ex_chunk_size) <= 64 * 1024 * 1024
            if restart:
                self.cancel_upload(existing["upload_id"])
            else:
                self.db.touch_upload_session(existing["upload_id"])
                return {
                    "upload_id": existing["upload_id"],
                    "filename": existing["filename"],
                    "total_size": total_size,
                    "chunk_size": ex_chunk_size,
                    "total_chunks": ex_total_chunks,
                    "uploaded_chunks": uploaded,
                    "resumed": len(uploaded) > 0,
                }

        save_dir = self.db.get_save_dir()
        try:
            free = shutil.disk_usage(save_dir).free
        except OSError:
            free = None
        if free is not None and total_size > free - 256 * 1024 * 1024:
            raise OSError(
                f"接收目录所在磁盘空间不足：需要 {total_size / 1024 ** 3:.1f} GB，"
                f"可用 {max(0, free) / 1024 ** 3:.1f} GB。请在电脑端更换保存目录"
            )

        upload_id = uuid.uuid4().hex
        sdir = self._session_dir(upload_id)
        os.makedirs(sdir, exist_ok=True)
        part_path = os.path.join(save_dir, f".{clean_name}.{upload_id[:8]}{PART_SUFFIX}")
        with open(part_path, "wb"):
            pass
        _set_hidden(part_path, True)
        meta = {"mode": "direct", "part": part_path, "save_dir": save_dir}
        with open(self._meta_path(upload_id), "w", encoding="utf-8") as fh:
            json.dump(meta, fh, ensure_ascii=False)

        self.db.create_upload_session(
            upload_id=upload_id,
            fingerprint=fingerprint,
            filename=clean_name,
            total_size=total_size,
            chunk_size=chunk_size,
            total_chunks=total_chunks,
            mime_type=mime_type,
            source=source,
        )
        with self._lock:
            self._metas[upload_id] = meta
            self._done[upload_id] = set()
        return {
            "upload_id": upload_id,
            "filename": clean_name,
            "total_size": total_size,
            "chunk_size": chunk_size,
            "total_chunks": total_chunks,
            "uploaded_chunks": [],
            "resumed": False,
        }

    def get_upload_status(self, upload_id: str):
        session = self._session(upload_id)
        if not session:
            return None
        uploaded = self._scan_uploaded_chunks(
            upload_id, session["total_chunks"], session["chunk_size"], session["total_size"]
        )
        return {
            "upload_id": upload_id,
            "uploaded_chunks": uploaded,
            "total_chunks": session["total_chunks"],
            "chunk_size": session["chunk_size"],
        }

    # ------------------------------------------------------------------ chunk writes
    def save_chunk(self, upload_id: str, index: int, stream: BinaryIO, length: Optional[int] = None) -> Tuple[bool, str]:
        """Stream one chunk to disk without buffering it in memory."""
        session = self._session(upload_id)
        if not session:
            return False, "上传会话不存在或已过期"
        total_chunks = session["total_chunks"]
        if index < 0 or index >= total_chunks:
            return False, "分片索引超出范围"
        expected = self._expected_size(index, total_chunks, session["chunk_size"], session["total_size"])

        meta = self._meta(upload_id)
        if meta is None:
            return self._save_legacy_chunk(upload_id, index, stream, expected)

        part = meta["part"]
        if not os.path.isfile(part):
            return False, "接收文件已被删除，请重新选择文件上传"
        written = 0
        try:
            with open(part, "r+b") as out:
                out.seek(index * session["chunk_size"])
                remaining = expected
                while remaining > 0:
                    buf = stream.read(min(COPY_BUFFER, remaining))
                    if not buf:
                        break
                    out.write(buf)
                    written += len(buf)
                    remaining -= len(buf)
        except OSError as e:
            return False, f"写入分片失败: {e}"
        if written != expected:
            return False, f"分片数据不完整（{written}/{expected} 字节），请重试"

        with self._lock:
            done = self._done_set(upload_id, total_chunks)
            if index not in done:
                try:
                    with open(self._journal_path(upload_id), "ab") as journal:
                        journal.write(struct.pack("<I", index))
                except OSError as e:
                    return False, f"记录上传进度失败: {e}"
                done.add(index)
        self._touch(upload_id)
        return True, str(written)

    def save_chunk_bytes(self, upload_id: str, index: int, data: bytes) -> Tuple[bool, str]:
        import io

        return self.save_chunk(upload_id, index, io.BytesIO(data), len(data))

    def _save_legacy_chunk(self, upload_id: str, index: int, stream: BinaryIO, expected: int) -> Tuple[bool, str]:
        sdir = self._session_dir(upload_id)
        os.makedirs(sdir, exist_ok=True)
        final_path = self._chunk_path(upload_id, index)
        part_path = final_path + ".part"
        bytes_written = 0
        try:
            with open(part_path, "wb") as out:
                while True:
                    buf = stream.read(COPY_BUFFER)
                    if not buf:
                        break
                    out.write(buf)
                    bytes_written += len(buf)
            os.replace(part_path, final_path)
            self._touch(upload_id)
            return True, str(bytes_written)
        except Exception as e:
            if os.path.exists(part_path):
                try:
                    os.remove(part_path)
                except OSError:
                    pass
            return False, f"写入分片失败: {e}"

    # ------------------------------------------------------------------ completion
    @staticmethod
    def _pick_unique_dest_path(dest_dir: str, clean_name: str) -> Tuple[str, str]:
        """Return (final_filename, full_path) inside dest_dir without overwriting existing files."""
        os.makedirs(dest_dir, exist_ok=True)
        candidate = os.path.join(dest_dir, clean_name)
        if not os.path.exists(candidate):
            return clean_name, candidate
        stem, ext = os.path.splitext(clean_name)
        idx = 1
        while True:
            alt_name = f"{stem} ({idx}){ext}"
            alt_path = os.path.join(dest_dir, alt_name)
            if not os.path.exists(alt_path):
                return alt_name, alt_path
            idx += 1

    def complete_upload(self, upload_id: str) -> Tuple[bool, Any]:
        session = self._session(upload_id)
        if not session:
            return False, "上传会话不存在"

        total_chunks = session["total_chunks"]
        chunk_size = session["chunk_size"]
        total_size = session["total_size"]

        uploaded_count = self._uploaded_count(upload_id, total_chunks, chunk_size, total_size)
        if uploaded_count != total_chunks:
            return False, f"缺少 {total_chunks - uploaded_count} 个分片，请继续上传"

        file_id = uuid.uuid4().hex[:12]
        clean_name = sanitize_filename(session["filename"])
        save_dir = self.db.get_save_dir()
        meta = self._meta(upload_id)

        if meta is not None:
            part = meta["part"]
            try:
                actual_size = os.path.getsize(part)
                if actual_size > total_size:
                    with open(part, "r+b") as fh:
                        fh.truncate(total_size)
                    actual_size = total_size
                if actual_size != total_size:
                    return False, f"接收文件大小不一致（{actual_size}/{total_size}），请重新上传"
                part_dir = os.path.dirname(part)
                same_dir = os.path.normcase(os.path.abspath(part_dir)) == os.path.normcase(os.path.abspath(save_dir))
                final_name, target_path = self._pick_unique_dest_path(save_dir if not same_dir else part_dir, clean_name)
                _set_hidden(part, False)
                if same_dir:
                    os.replace(part, target_path)
                else:
                    # The save folder was changed mid-upload. Same drive renames instantly.
                    shutil.move(part, target_path)
            except OSError as e:
                _set_hidden(part, True)
                return False, f"保存文件失败: {e}"
        else:
            final_name, target_path = self._pick_unique_dest_path(save_dir, clean_name)
            tmp_merge_path = os.path.join(self.db.tmp_dir, f"merge_{upload_id}.part")
            try:
                actual_size = 0
                with open(tmp_merge_path, "wb") as out:
                    for idx in range(total_chunks):
                        with open(self._chunk_path(upload_id, idx), "rb") as inp:
                            while True:
                                buf = inp.read(4 * 1024 * 1024)
                                if not buf:
                                    break
                                out.write(buf)
                                actual_size += len(buf)
                shutil.move(tmp_merge_path, target_path)
            except Exception as e:
                if os.path.exists(tmp_merge_path):
                    try:
                        os.remove(tmp_merge_path)
                    except OSError:
                        pass
                return False, f"合并保存文件失败: {e}"

        shutil.rmtree(self._session_dir(upload_id), ignore_errors=True)
        self.db.delete_upload_session(upload_id)
        self._forget(upload_id)

        record = self.db.add_shared_file(
            file_id=file_id,
            original_name=final_name,
            stored_name=final_name,
            size=actual_size,
            mime_type=session["mime_type"],
            source=session["source"],
            file_path=target_path,
        )
        return True, record

    def cancel_upload(self, upload_id: str) -> bool:
        session = self._session(upload_id)
        if not session:
            return False
        meta = self._meta(upload_id)
        if meta is not None:
            try:
                os.remove(meta["part"])
            except OSError:
                pass
        shutil.rmtree(self._session_dir(upload_id), ignore_errors=True)
        self.db.delete_upload_session(upload_id)
        self._forget(upload_id)
        return True

    def list_pending_uploads(self) -> List[Dict[str, Any]]:
        sessions = self.db.list_upload_sessions()
        result = []
        for s in sessions:
            count = self._uploaded_count(s["upload_id"], s["total_chunks"], s["chunk_size"], s["total_size"])
            uploaded_bytes = min(count * s["chunk_size"], s["total_size"])
            result.append(
                {
                    "upload_id": s["upload_id"],
                    "fingerprint": s["fingerprint"],
                    "filename": s["filename"],
                    "total_size": s["total_size"],
                    "uploaded_bytes": uploaded_bytes,
                    "uploaded_chunks": count,
                    "total_chunks": s["total_chunks"],
                    "updated_at": s["updated_at"],
                }
            )
        return result
