import os
import re
import shutil
import uuid
import mimetypes
from typing import Dict, Any, List, Tuple

from db import Database

DEFAULT_CHUNK_SIZE = 4 * 1024 * 1024  # 4 MB per chunk


def sanitize_filename(name: str) -> str:
    """Keep Unicode/Chinese filenames intact while stripping path traversal and illegal Windows chars."""
    name = os.path.basename(name.replace("\\", "/")).strip()
    name = re.sub(r'[<>:"/\\|?*\x00-\x1f]', "_", name)
    if not name or name in (".", ".."):
        name = f"file_{uuid.uuid4().hex[:8]}"
    return name[:200]


class ResumableUploadManager:
    def __init__(self, db: Database):
        self.db = db

    def _session_dir(self, upload_id: str) -> str:
        safe_id = re.sub(r"[^a-zA-Z0-9_-]", "", upload_id)
        return os.path.join(self.db.tmp_dir, safe_id)

    def _chunk_path(self, upload_id: str, index: int) -> str:
        return os.path.join(self._session_dir(upload_id), f"chunk_{index:07d}")

    def _scan_uploaded_chunks(self, upload_id: str, total_chunks: int, chunk_size: int, total_size: int) -> List[int]:
        sdir = self._session_dir(upload_id)
        if not os.path.isdir(sdir):
            return []
        done = []
        for idx in range(total_chunks):
            p = self._chunk_path(upload_id, idx)
            if os.path.isfile(p):
                expected = (
                    total_size - idx * chunk_size
                    if idx == total_chunks - 1
                    else chunk_size
                )
                if total_size == 0 or os.path.getsize(p) == expected:
                    done.append(idx)
        return done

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

        chunk_size = max(256 * 1024, min(int(chunk_size or DEFAULT_CHUNK_SIZE), 16 * 1024 * 1024))
        total_size = max(0, int(total_size))
        total_chunks = max(1, (total_size + chunk_size - 1) // chunk_size) if total_size > 0 else 1

        existing = self.db.find_upload_session_by_fingerprint(fingerprint)
        if existing and existing["total_size"] == total_size:
            sdir = self._session_dir(existing["upload_id"])
            os.makedirs(sdir, exist_ok=True)
            ex_chunk_size = existing["chunk_size"]
            ex_total_chunks = existing["total_chunks"]
            uploaded = self._scan_uploaded_chunks(
                existing["upload_id"], ex_total_chunks, ex_chunk_size, total_size
            )
            # If chunk_size changed (e.g. upgrading from legacy 2MB/4MB chunks to 512KB mobile chunks)
            # and less than 8MB was saved so far, reset cleanly to the new smaller chunk_size
            if ex_chunk_size != chunk_size and (len(uploaded) * ex_chunk_size) <= 8 * 1024 * 1024:
                shutil.rmtree(sdir, ignore_errors=True)
                self.db.delete_upload_session(existing["upload_id"])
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

        upload_id = uuid.uuid4().hex
        os.makedirs(self._session_dir(upload_id), exist_ok=True)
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
        session = self.db.get_upload_session(upload_id)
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

    def save_chunk_bytes(self, upload_id: str, index: int, data: bytes) -> Tuple[bool, str]:
        session = self.db.get_upload_session(upload_id)
        if not session:
            return False, "上传会话不存在或已过期"
        if index < 0 or index >= session["total_chunks"]:
            return False, "分片索引超出范围"

        sdir = self._session_dir(upload_id)
        os.makedirs(sdir, exist_ok=True)
        final_path = self._chunk_path(upload_id, index)
        part_path = final_path + ".part"

        try:
            with open(part_path, "wb") as out:
                out.write(data)
            os.replace(part_path, final_path)
            self.db.touch_upload_session(upload_id)
            return True, str(len(data))
        except Exception as e:
            if os.path.exists(part_path):
                try:
                    os.remove(part_path)
                except OSError:
                    pass
            return False, f"写入分片失败: {e}"

    def save_chunk(self, upload_id: str, index: int, stream) -> Tuple[bool, str]:
        session = self.db.get_upload_session(upload_id)
        if not session:
            return False, "上传会话不存在或已过期"
        if index < 0 or index >= session["total_chunks"]:
            return False, "分片索引超出范围"

        sdir = self._session_dir(upload_id)
        os.makedirs(sdir, exist_ok=True)
        final_path = self._chunk_path(upload_id, index)
        part_path = final_path + ".part"

        bytes_written = 0
        try:
            with open(part_path, "wb") as out:
                while True:
                    buf = stream.read(256 * 1024)
                    if not buf:
                        break
                    out.write(buf)
                    bytes_written += len(buf)
            os.replace(part_path, final_path)
            self.db.touch_upload_session(upload_id)
            return True, str(bytes_written)
        except Exception as e:
            if os.path.exists(part_path):
                try:
                    os.remove(part_path)
                except OSError:
                    pass
            return False, f"写入分片失败: {e}"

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
        session = self.db.get_upload_session(upload_id)
        if not session:
            return False, "上传会话不存在"

        total_chunks = session["total_chunks"]
        chunk_size = session["chunk_size"]
        total_size = session["total_size"]

        uploaded = self._scan_uploaded_chunks(upload_id, total_chunks, chunk_size, total_size)
        if len(uploaded) != total_chunks:
            missing = sorted(set(range(total_chunks)) - set(uploaded))
            return False, f"缺少 {len(missing)} 个分片，请继续上传"

        file_id = uuid.uuid4().hex[:12]
        clean_name = sanitize_filename(session["filename"])
        save_dir = self.db.get_save_dir()
        final_name, target_path = self._pick_unique_dest_path(save_dir, clean_name)
        tmp_merge_path = os.path.join(self.db.tmp_dir, f"merge_{upload_id}.part")

        try:
            actual_size = 0
            with open(tmp_merge_path, "wb") as out:
                for idx in range(total_chunks):
                    cpath = self._chunk_path(upload_id, idx)
                    with open(cpath, "rb") as inp:
                        while True:
                            buf = inp.read(4 * 1024 * 1024)
                            if not buf:
                                break
                            out.write(buf)
                            actual_size += len(buf)
            # Use shutil.move so cross-drive destinations (e.g. E:\ temp -> C:\ or D:\ save_dir) work seamlessly
            shutil.move(tmp_merge_path, target_path)
        except Exception as e:
            if os.path.exists(tmp_merge_path):
                try:
                    os.remove(tmp_merge_path)
                except OSError:
                    pass
            return False, f"合并保存文件失败: {e}"

        # Cleanup temp chunks and session row
        shutil.rmtree(self._session_dir(upload_id), ignore_errors=True)
        self.db.delete_upload_session(upload_id)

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
        session = self.db.get_upload_session(upload_id)
        if not session:
            return False
        shutil.rmtree(self._session_dir(upload_id), ignore_errors=True)
        self.db.delete_upload_session(upload_id)
        return True

    def list_pending_uploads(self) -> List[Dict[str, Any]]:
        sessions = self.db.list_upload_sessions()
        result = []
        for s in sessions:
            uploaded = self._scan_uploaded_chunks(
                s["upload_id"], s["total_chunks"], s["chunk_size"], s["total_size"]
            )
            uploaded_bytes = min(len(uploaded) * s["chunk_size"], s["total_size"])
            result.append(
                {
                    "upload_id": s["upload_id"],
                    "fingerprint": s["fingerprint"],
                    "filename": s["filename"],
                    "total_size": s["total_size"],
                    "uploaded_bytes": uploaded_bytes,
                    "uploaded_chunks": len(uploaded),
                    "total_chunks": s["total_chunks"],
                    "updated_at": s["updated_at"],
                }
            )
        return result
