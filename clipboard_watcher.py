import ctypes
import io
import os
import threading
import time
import traceback
import uuid
from typing import Callable, Optional, Tuple

import win32clipboard
import win32con
from PIL import Image, ImageGrab

from db import Database

user32 = ctypes.windll.user32

IMAGE_FILE_EXTS = {".png", ".jpg", ".jpeg", ".webp", ".bmp", ".gif"}
MAX_IMAGE_FILE_BYTES = 25 * 1024 * 1024  # 25 MB


class WindowsClipboardWatcher:
    """
    Reliable Windows clipboard watcher powered by GetClipboardSequenceNumber()
    + pywin32 + Pillow.
    Supports:
      - Unicode text
      - Direct clipboard images (PixPin, Snipaste, Win+Shift+S, WeChat, Chrome, CF_DIB, CF_DIBV5, PNG)
      - Copied image files from Windows File Explorer / Desktop (Ctrl+C on .png/.jpg/etc.)
      - Delayed-rendering retries (for screenshot tools that commit DIB asynchronously)
      - Loop-free bidirectional write-back from Mac/Web clients
    """

    def __init__(self, db: Database, on_new_item: Callable[[dict], None]):
        self.db = db
        self.on_new_item = on_new_item
        self._stop_event = threading.Event()
        self._thread: Optional[threading.Thread] = None
        self._clip_lock = threading.RLock()
        self._last_seq: int = 0
        self._ignored_hash: Optional[str] = None
        self._ignored_until: float = 0.0
        self._png_format_id: int = 0
        try:
            self._png_format_id = win32clipboard.RegisterClipboardFormat("PNG")
        except Exception:
            self._png_format_id = 0

    def start(self):
        if self._thread and self._thread.is_alive():
            return
        self._stop_event.clear()
        self._last_seq = user32.GetClipboardSequenceNumber()
        self._thread = threading.Thread(
            target=self._run, name="WindowsClipboardWatcher", daemon=True
        )
        self._thread.start()

    def stop(self):
        self._stop_event.set()
        if self._thread and self._thread.is_alive():
            self._thread.join(timeout=2.0)

    def _log_error(self, context: str):
        try:
            log_path = os.path.join(self.db.data_dir, "watcher.log")
            with open(log_path, "a", encoding="utf-8") as f:
                f.write(f"[{time.strftime('%Y-%m-%d %H:%M:%S')}] {context}\n")
                f.write(traceback.format_exc() + "\n")
        except Exception:
            pass

    def write_text(self, text: str) -> bool:
        """Write text sent from Mac/Web into the Windows system clipboard without triggering an echo loop."""
        content_hash = self.db.hash_text(text)
        with self._clip_lock:
            self._ignored_hash = content_hash
            self._ignored_until = time.time() + 3.0
            for _ in range(6):
                try:
                    win32clipboard.OpenClipboard()
                    try:
                        win32clipboard.EmptyClipboard()
                        win32clipboard.SetClipboardData(win32con.CF_UNICODETEXT, text)
                    finally:
                        win32clipboard.CloseClipboard()
                    self._last_seq = user32.GetClipboardSequenceNumber()
                    return True
                except Exception:
                    time.sleep(0.04)
        return False

    def write_image_file(self, image_path: str) -> bool:
        """Write a PNG/JPG image into Windows system clipboard as CF_DIB + PNG without triggering an echo loop."""
        if not os.path.exists(image_path):
            return False
        try:
            with open(image_path, "rb") as f:
                raw_png = f.read()
            img_hash = self.db.hash_bytes(raw_png)
            img = Image.open(io.BytesIO(raw_png)).convert("RGB")
            bmp_io = io.BytesIO()
            img.save(bmp_io, "BMP")
            dib_data = bmp_io.getvalue()[14:]  # Strip 14-byte BMP file header
        except Exception:
            return False

        with self._clip_lock:
            self._ignored_hash = img_hash
            self._ignored_until = time.time() + 3.0
            for _ in range(6):
                try:
                    win32clipboard.OpenClipboard()
                    try:
                        win32clipboard.EmptyClipboard()
                        win32clipboard.SetClipboardData(win32con.CF_DIB, dib_data)
                        if self._png_format_id:
                            win32clipboard.SetClipboardData(self._png_format_id, raw_png)
                    finally:
                        win32clipboard.CloseClipboard()
                    self._last_seq = user32.GetClipboardSequenceNumber()
                    return True
                except Exception:
                    time.sleep(0.04)
        return False

    def _run(self):
        while not self._stop_event.is_set():
            try:
                seq = user32.GetClipboardSequenceNumber()
                if seq != self._last_seq:
                    self._last_seq = seq
                    settings = self.db.get_settings()
                    if settings.get("watcher_enabled", True):
                        # Settle delay so screenshot apps (PixPin/Snipaste/Win+Shift+S) finish writing
                        time.sleep(0.12)
                        self._capture_current()
                        # Re-sync sequence number in case app committed multiple formats in a burst
                        new_seq = user32.GetClipboardSequenceNumber()
                        if new_seq != self._last_seq:
                            self._last_seq = new_seq
                            time.sleep(0.12)
                            self._capture_current()
            except Exception:
                self._log_error("Watcher loop error")
            time.sleep(0.20)

    def _inspect_formats(self) -> Tuple[bool, bool, bool]:
        """Return (has_text, has_image_format, has_file_drop)."""
        for _ in range(5):
            try:
                win32clipboard.OpenClipboard()
                try:
                    has_text = bool(win32clipboard.IsClipboardFormatAvailable(win32con.CF_UNICODETEXT))
                    has_image = bool(
                        win32clipboard.IsClipboardFormatAvailable(win32con.CF_DIB)
                        or win32clipboard.IsClipboardFormatAvailable(win32con.CF_DIBV5)
                        or win32clipboard.IsClipboardFormatAvailable(win32con.CF_BITMAP)
                        or (self._png_format_id and win32clipboard.IsClipboardFormatAvailable(self._png_format_id))
                    )
                    has_files = bool(win32clipboard.IsClipboardFormatAvailable(win32con.CF_HDROP))
                    return has_text, has_image, has_files
                finally:
                    win32clipboard.CloseClipboard()
            except Exception:
                time.sleep(0.04)
        return False, False, False

    def _capture_current(self):
        with self._clip_lock:
            has_text, has_image, has_files = self._inspect_formats()

            # 1. Pure image copy (PixPin, Snipaste, Win+Shift+S, Chrome "Copy Image", WeChat screenshot)
            #    OR copied single image file from Explorer (CF_HDROP without plain text)
            if (has_image or has_files) and not has_text:
                if self._try_capture_image():
                    return

            # 2. Text (or rich text like Excel/Word)
            if has_text:
                text = self._read_text_with_retry()
                if text is not None and text != "":
                    # If clipboard ALSO has an image AND text looks like just an image file path, prefer image
                    if has_image and self._looks_like_image_path(text):
                        if self._try_capture_image():
                            return

                    h = self.db.hash_text(text)
                    if self._is_ignored(h):
                        return
                    item = self.db.add_clipboard_item(
                        content_type="text",
                        content=text,
                        content_hash=h,
                        source="windows",
                        source_label="Windows",
                    )
                    self.on_new_item(item)
                    return

            # 3. Fallback: try capturing image anyway (handles delayed-render screenshot tools)
            if has_image or has_files:
                self._try_capture_image()

    @staticmethod
    def _looks_like_image_path(text: str) -> bool:
        s = text.strip().strip('"').strip("'")
        if "\n" in s or len(s) > 400:
            return False
        _, ext = os.path.splitext(s.lower())
        return ext in IMAGE_FILE_EXTS and os.path.isfile(s)

    def _try_capture_image(self) -> bool:
        png_bytes, dims, label_note = self._read_image_bytes_with_retry()
        if not png_bytes:
            return False

        h = self.db.hash_bytes(png_bytes)
        if self._is_ignored(h):
            return True

        filename = f"clip_{int(time.time())}_{uuid.uuid4().hex[:8]}.png"
        full_path = os.path.join(self.db.clip_img_dir, filename)
        with open(full_path, "wb") as f:
            f.write(png_bytes)

        w, ht = dims
        caption = f"{label_note} {w}×{ht}".strip()
        item = self.db.add_clipboard_item(
            content_type="image",
            content=caption,
            content_hash=h,
            source="windows",
            source_label="Windows",
            image_filename=filename,
            image_width=w,
            image_height=ht,
        )
        self.on_new_item(item)
        return True

    def _is_ignored(self, content_hash: str) -> bool:
        if self._ignored_hash == content_hash and time.time() < self._ignored_until:
            self._ignored_hash = None
            return True
        return False

    def _read_text_with_retry(self) -> Optional[str]:
        for _ in range(6):
            try:
                win32clipboard.OpenClipboard()
                try:
                    if win32clipboard.IsClipboardFormatAvailable(win32con.CF_UNICODETEXT):
                        data = win32clipboard.GetClipboardData(win32con.CF_UNICODETEXT)
                        if isinstance(data, str):
                            return data
                    return None
                finally:
                    win32clipboard.CloseClipboard()
            except Exception:
                time.sleep(0.04)
        return None

    def _read_registered_png(self) -> Optional[bytes]:
        if not self._png_format_id:
            return None
        try:
            win32clipboard.OpenClipboard()
            try:
                if win32clipboard.IsClipboardFormatAvailable(self._png_format_id):
                    data = win32clipboard.GetClipboardData(self._png_format_id)
                    if isinstance(data, (bytes, bytearray)) and len(data) > 16:
                        return bytes(data)
            finally:
                win32clipboard.CloseClipboard()
        except Exception:
            pass
        return None

    def _read_image_bytes_with_retry(self) -> Tuple[Optional[bytes], Tuple[int, int], str]:
        """
        Try multiple strategies with escalating backoff to reliably capture images from:
        PixPin, Snipaste, Win+Shift+S, Chrome/Edge, WeChat/QQ, and Explorer file copy.
        """
        delays = [0.05, 0.08, 0.12, 0.16, 0.22, 0.28]
        for delay in delays:
            # Strategy 1: Registered PNG clipboard format (lossless, preserves alpha)
            raw_png = self._read_registered_png()
            if raw_png:
                try:
                    with Image.open(io.BytesIO(raw_png)) as im:
                        dims = im.size
                    return raw_png, dims, "截图"
                except Exception:
                    pass

            # Strategy 2: PIL ImageGrab (handles CF_DIB, CF_DIBV5, CF_BITMAP, and CF_HDROP file lists)
            try:
                grabbed = ImageGrab.grabclipboard()
                if isinstance(grabbed, Image.Image):
                    im = grabbed.copy()
                    if im.mode not in ("RGB", "RGBA"):
                        im = im.convert("RGBA" if "A" in im.mode else "RGB")
                    buf = io.BytesIO()
                    im.save(buf, format="PNG", optimize=True)
                    return buf.getvalue(), im.size, "截图"

                if isinstance(grabbed, list) and len(grabbed) == 1:
                    fpath = grabbed[0]
                    if isinstance(fpath, str) and os.path.isfile(fpath):
                        _, ext = os.path.splitext(fpath.lower())
                        if ext in IMAGE_FILE_EXTS and os.path.getsize(fpath) <= MAX_IMAGE_FILE_BYTES:
                            with Image.open(fpath) as src:
                                im = src.copy()
                                if im.mode not in ("RGB", "RGBA"):
                                    im = im.convert("RGBA" if "A" in im.mode else "RGB")
                                buf = io.BytesIO()
                                im.save(buf, format="PNG", optimize=True)
                                base = os.path.basename(fpath)
                                return buf.getvalue(), im.size, f"图片 {base}"
            except Exception:
                self._log_error("ImageGrab read retry")

            time.sleep(delay)

        return None, (0, 0), ""
