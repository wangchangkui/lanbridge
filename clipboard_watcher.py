import ctypes
import io
import os
import shutil
import subprocess
import sys
import threading
import time
import traceback
import uuid
from typing import Callable, Optional, Tuple

from PIL import Image

from db import Database

if sys.platform == "win32":
    import win32clipboard
    import win32con
    from PIL import ImageGrab

    user32 = ctypes.windll.user32
else:
    win32clipboard = None
    win32con = None
    ImageGrab = None
    user32 = None

if sys.platform == "darwin":
    try:
        from AppKit import (
            NSPasteboard,
            NSPasteboardTypePNG,
            NSPasteboardTypeString,
            NSPasteboardTypeTIFF,
        )
        from Foundation import NSData
    except Exception:
        NSPasteboard = None
        NSPasteboardTypePNG = None
        NSPasteboardTypeString = None
        NSPasteboardTypeTIFF = None
        NSData = None
else:
    NSPasteboard = None
    NSPasteboardTypePNG = None
    NSPasteboardTypeString = None
    NSPasteboardTypeTIFF = None
    NSData = None

IMAGE_FILE_EXTS = {".png", ".jpg", ".jpeg", ".webp", ".bmp", ".gif"}
MAX_IMAGE_FILE_BYTES = 25 * 1024 * 1024  # 25 MB


class NoopClipboardWatcher:
    """Fallback watcher for headless Linux servers without a desktop clipboard."""

    def __init__(self, db: Database, on_new_item: Callable[[dict], None]):
        self.db = db
        self.on_new_item = on_new_item
        self.backend_name = "headless"

    def start(self):
        pass

    def stop(self):
        pass

    def write_text(self, text: str) -> bool:
        return False

    def write_image_file(self, image_path: str) -> bool:
        return False


class LinuxClipboardWatcher:
    """
    Cross-desktop Linux clipboard watcher supporting Wayland (wl-clipboard)
    and X11 (xclip / xsel), capturing both UTF-8 text and PNG images,
    with loop-free bidirectional write-back.
    """

    def __init__(self, db: Database, on_new_item: Callable[[dict], None]):
        self.db = db
        self.on_new_item = on_new_item
        self._stop_event = threading.Event()
        self._thread: Optional[threading.Thread] = None
        self._clip_lock = threading.RLock()
        self._last_hash: Optional[str] = None
        self._ignored_hash: Optional[str] = None
        self._ignored_until: float = 0.0
        self.backend_name = self._detect_backend()

    @staticmethod
    def _detect_backend() -> str:
        has_wayland = bool(os.environ.get("WAYLAND_DISPLAY"))
        has_x11 = bool(os.environ.get("DISPLAY"))
        if has_wayland and shutil.which("wl-paste") and shutil.which("wl-copy"):
            return "wayland"
        if has_x11 and shutil.which("xclip"):
            return "xclip"
        if has_x11 and shutil.which("xsel"):
            return "xsel"
        if shutil.which("wl-paste") and shutil.which("wl-copy"):
            return "wayland"
        if shutil.which("xclip"):
            return "xclip"
        if shutil.which("xsel"):
            return "xsel"
        return "none"

    def start(self):
        if self.backend_name == "none":
            return
        if self._thread and self._thread.is_alive():
            return
        self._stop_event.clear()
        # Seed initial hash so existing clipboard isn't re-emitted on startup
        self._seed_initial_hash()
        self._thread = threading.Thread(
            target=self._run, name="LinuxClipboardWatcher", daemon=True
        )
        self._thread.start()

    def stop(self):
        self._stop_event.set()
        if self._thread and self._thread.is_alive():
            self._thread.join(timeout=2.0)

    def _seed_initial_hash(self):
        kind, payload = self._read_current_payload()
        if kind == "text" and isinstance(payload, str):
            self._last_hash = self.db.hash_text(payload)
        elif kind == "image" and isinstance(payload, bytes):
            self._last_hash = self.db.hash_bytes(payload)

    def _is_ignored(self, content_hash: str) -> bool:
        if self._ignored_hash == content_hash and time.time() < self._ignored_until:
            self._ignored_hash = None
            return True
        return False

    def write_text(self, text: str) -> bool:
        if self.backend_name == "none":
            return False
        content_hash = self.db.hash_text(text)
        data = text.encode("utf-8")
        with self._clip_lock:
            self._ignored_hash = content_hash
            self._ignored_until = time.time() + 3.0
            self._last_hash = content_hash
            try:
                if self.backend_name == "wayland":
                    subprocess.run(["wl-copy"], input=data, timeout=2, check=True)
                    return True
                if self.backend_name == "xclip":
                    subprocess.run(
                        ["xclip", "-selection", "clipboard", "-i"],
                        input=data,
                        timeout=2,
                        check=True,
                    )
                    return True
                if self.backend_name == "xsel":
                    subprocess.run(
                        ["xsel", "--clipboard", "--input"],
                        input=data,
                        timeout=2,
                        check=True,
                    )
                    return True
            except Exception:
                return False
        return False

    def write_image_file(self, image_path: str) -> bool:
        if self.backend_name not in ("wayland", "xclip") or not os.path.isfile(image_path):
            return False
        try:
            with open(image_path, "rb") as f:
                raw_png = f.read()
        except Exception:
            return False
        img_hash = self.db.hash_bytes(raw_png)
        with self._clip_lock:
            self._ignored_hash = img_hash
            self._ignored_until = time.time() + 3.0
            self._last_hash = img_hash
            try:
                if self.backend_name == "wayland":
                    subprocess.run(
                        ["wl-copy", "--type", "image/png"],
                        input=raw_png,
                        timeout=3,
                        check=True,
                    )
                    return True
                if self.backend_name == "xclip":
                    subprocess.run(
                        ["xclip", "-selection", "clipboard", "-t", "image/png", "-i"],
                        input=raw_png,
                        timeout=3,
                        check=True,
                    )
                    return True
            except Exception:
                return False
        return False

    def _run(self):
        while not self._stop_event.is_set():
            try:
                settings = self.db.get_settings()
                if settings.get("watcher_enabled", True):
                    self._poll_once()
            except Exception:
                pass
            time.sleep(0.45)

    def _poll_once(self):
        with self._clip_lock:
            kind, payload = self._read_current_payload()
            if kind == "text" and isinstance(payload, str) and payload != "":
                h = self.db.hash_text(payload)
                if h == self._last_hash or self._is_ignored(h):
                    return
                self._last_hash = h
                item = self.db.add_clipboard_item(
                    content_type="text",
                    content=payload,
                    content_hash=h,
                    source="windows",
                    source_label="Linux",
                )
                self.on_new_item(item)
            elif kind == "image" and isinstance(payload, bytes) and len(payload) > 16:
                h = self.db.hash_bytes(payload)
                if h == self._last_hash or self._is_ignored(h):
                    return
                self._last_hash = h
                try:
                    with Image.open(io.BytesIO(payload)) as im:
                        w, ht = im.size
                except Exception:
                    return
                filename = f"clip_{int(time.time())}_{uuid.uuid4().hex[:8]}.png"
                full_path = os.path.join(self.db.clip_img_dir, filename)
                with open(full_path, "wb") as f:
                    f.write(payload)
                item = self.db.add_clipboard_item(
                    content_type="image",
                    content=f"截图 {w}×{ht}",
                    content_hash=h,
                    source="windows",
                    source_label="Linux",
                    image_filename=filename,
                    image_width=w,
                    image_height=ht,
                )
                self.on_new_item(item)

    def _read_current_payload(self) -> Tuple[Optional[str], Optional[object]]:
        try:
            if self.backend_name == "wayland":
                types_res = subprocess.run(
                    ["wl-paste", "--list-types"],
                    capture_output=True,
                    timeout=1.2,
                )
                types = types_res.stdout.decode("utf-8", errors="ignore").splitlines()
                if "image/png" in types and "text/plain" not in types and "text/plain;charset=utf-8" not in types:
                    img_res = subprocess.run(
                        ["wl-paste", "--no-newline", "--type", "image/png"],
                        capture_output=True,
                        timeout=2.0,
                    )
                    if img_res.returncode == 0 and img_res.stdout:
                        return "image", img_res.stdout
                txt_res = subprocess.run(
                    ["wl-paste", "--no-newline"],
                    capture_output=True,
                    timeout=1.2,
                )
                if txt_res.returncode == 0 and txt_res.stdout:
                    return "text", txt_res.stdout.decode("utf-8", errors="replace")
                return None, None

            if self.backend_name == "xclip":
                targets_res = subprocess.run(
                    ["xclip", "-selection", "clipboard", "-t", "TARGETS", "-o"],
                    capture_output=True,
                    timeout=1.2,
                )
                targets = targets_res.stdout.decode("utf-8", errors="ignore").splitlines()
                has_text = any(t in ("UTF8_STRING", "STRING", "text/plain") for t in targets)
                if "image/png" in targets and not has_text:
                    img_res = subprocess.run(
                        ["xclip", "-selection", "clipboard", "-t", "image/png", "-o"],
                        capture_output=True,
                        timeout=2.0,
                    )
                    if img_res.returncode == 0 and img_res.stdout:
                        return "image", img_res.stdout
                if has_text:
                    txt_res = subprocess.run(
                        ["xclip", "-selection", "clipboard", "-o"],
                        capture_output=True,
                        timeout=1.2,
                    )
                    if txt_res.returncode == 0 and txt_res.stdout:
                        return "text", txt_res.stdout.decode("utf-8", errors="replace")
                return None, None

            if self.backend_name == "xsel":
                txt_res = subprocess.run(
                    ["xsel", "--clipboard", "--output"],
                    capture_output=True,
                    timeout=1.2,
                )
                if txt_res.returncode == 0 and txt_res.stdout:
                    return "text", txt_res.stdout.decode("utf-8", errors="replace")
        except Exception:
            pass
        return None, None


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
        self.backend_name = "win32"
        self._stop_event = threading.Event()
        self._thread: Optional[threading.Thread] = None
        self._clip_lock = threading.RLock()
        self._last_seq: int = 0
        self._ignored_hash: Optional[str] = None
        self._ignored_until: float = 0.0
        self._png_format_id: int = 0
        if win32clipboard is not None:
            try:
                self._png_format_id = win32clipboard.RegisterClipboardFormat("PNG")
            except Exception:
                self._png_format_id = 0

    def start(self):
        if win32clipboard is None or user32 is None:
            return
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
        if win32clipboard is None:
            return False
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
        if win32clipboard is None or not os.path.exists(image_path):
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
                        time.sleep(0.12)
                        self._capture_current()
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

            if (has_image or has_files) and not has_text:
                if self._try_capture_image():
                    return

            if has_text:
                text = self._read_text_with_retry()
                if text is not None and text != "":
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
        delays = [0.05, 0.08, 0.12, 0.16, 0.22, 0.28]
        for delay in delays:
            raw_png = self._read_registered_png()
            if raw_png:
                try:
                    with Image.open(io.BytesIO(raw_png)) as im:
                        dims = im.size
                    return raw_png, dims, "截图"
                except Exception:
                    pass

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


class MacClipboardWatcher:
    """
    Native macOS clipboard watcher powered by NSPasteboard.changeCount() (zero-CPU counter)
    with fallback to built-in pbpaste/pbcopy. Captures both UTF-8 text and PNG/TIFF screenshots,
    and supports loop-free bidirectional write-back.
    """

    def __init__(self, db: Database, on_new_item: Callable[[dict], None]):
        self.db = db
        self.on_new_item = on_new_item
        self._stop_event = threading.Event()
        self._thread: Optional[threading.Thread] = None
        self._clip_lock = threading.RLock()
        self._last_change_count: int = -1
        self._last_hash: Optional[str] = None
        self._ignored_hash: Optional[str] = None
        self._ignored_until: float = 0.0
        if NSPasteboard is not None:
            self.backend_name = "nspasteboard"
        elif shutil.which("pbpaste") and shutil.which("pbcopy"):
            self.backend_name = "pbpaste"
        else:
            self.backend_name = "none"

    def start(self):
        if self.backend_name == "none":
            return
        if self._thread and self._thread.is_alive():
            return
        self._stop_event.clear()
        self._seed_initial_state()
        self._thread = threading.Thread(
            target=self._run, name="MacClipboardWatcher", daemon=True
        )
        self._thread.start()

    def stop(self):
        self._stop_event.set()
        if self._thread and self._thread.is_alive():
            self._thread.join(timeout=2.0)

    def _seed_initial_state(self):
        if self.backend_name == "nspasteboard" and NSPasteboard is not None:
            try:
                self._last_change_count = int(NSPasteboard.generalPasteboard().changeCount())
            except Exception:
                self._last_change_count = -1
        kind, payload = self._read_current_payload()
        if kind == "text" and isinstance(payload, str):
            self._last_hash = self.db.hash_text(payload)
        elif kind == "image" and isinstance(payload, bytes):
            self._last_hash = self.db.hash_bytes(payload)

    def _is_ignored(self, content_hash: str) -> bool:
        if self._ignored_hash == content_hash and time.time() < self._ignored_until:
            self._ignored_hash = None
            return True
        return False

    def write_text(self, text: str) -> bool:
        if self.backend_name == "none":
            return False
        content_hash = self.db.hash_text(text)
        with self._clip_lock:
            self._ignored_hash = content_hash
            self._ignored_until = time.time() + 3.0
            self._last_hash = content_hash
            if self.backend_name == "nspasteboard" and NSPasteboard is not None:
                try:
                    pb = NSPasteboard.generalPasteboard()
                    pb.clearContents()
                    ok = bool(pb.setString_forType_(text, NSPasteboardTypeString))
                    self._last_change_count = int(pb.changeCount())
                    return ok
                except Exception:
                    pass
            try:
                subprocess.run(["pbcopy"], input=text.encode("utf-8"), timeout=2, check=True)
                return True
            except Exception:
                return False

    def write_image_file(self, image_path: str) -> bool:
        if not os.path.isfile(image_path):
            return False
        try:
            with open(image_path, "rb") as f:
                raw_png = f.read()
        except Exception:
            return False
        img_hash = self.db.hash_bytes(raw_png)
        with self._clip_lock:
            self._ignored_hash = img_hash
            self._ignored_until = time.time() + 3.0
            self._last_hash = img_hash
            if self.backend_name == "nspasteboard" and NSPasteboard is not None and NSData is not None:
                try:
                    pb = NSPasteboard.generalPasteboard()
                    pb.clearContents()
                    ns_data = NSData.dataWithBytes_length_(raw_png, len(raw_png))
                    ok = bool(pb.setData_forType_(ns_data, NSPasteboardTypePNG))
                    self._last_change_count = int(pb.changeCount())
                    return ok
                except Exception:
                    return False
        return False

    def _run(self):
        while not self._stop_event.is_set():
            try:
                settings = self.db.get_settings()
                if settings.get("watcher_enabled", True):
                    if self.backend_name == "nspasteboard" and NSPasteboard is not None:
                        cnt = int(NSPasteboard.generalPasteboard().changeCount())
                        if cnt != self._last_change_count:
                            self._last_change_count = cnt
                            time.sleep(0.06)
                            self._poll_once()
                    else:
                        self._poll_once()
            except Exception:
                pass
            time.sleep(0.28)

    def _poll_once(self):
        with self._clip_lock:
            kind, payload = self._read_current_payload()
            if kind == "text" and isinstance(payload, str) and payload != "":
                h = self.db.hash_text(payload)
                if h == self._last_hash or self._is_ignored(h):
                    return
                self._last_hash = h
                item = self.db.add_clipboard_item(
                    content_type="text",
                    content=payload,
                    content_hash=h,
                    source="windows",
                    source_label="Mac",
                )
                self.on_new_item(item)
            elif kind == "image" and isinstance(payload, bytes) and len(payload) > 16:
                h = self.db.hash_bytes(payload)
                if h == self._last_hash or self._is_ignored(h):
                    return
                self._last_hash = h
                try:
                    with Image.open(io.BytesIO(payload)) as im:
                        w, ht = im.size
                except Exception:
                    return
                filename = f"clip_{int(time.time())}_{uuid.uuid4().hex[:8]}.png"
                full_path = os.path.join(self.db.clip_img_dir, filename)
                with open(full_path, "wb") as f:
                    f.write(payload)
                item = self.db.add_clipboard_item(
                    content_type="image",
                    content=f"截图 {w}×{ht}",
                    content_hash=h,
                    source="windows",
                    source_label="Mac",
                    image_filename=filename,
                    image_width=w,
                    image_height=ht,
                )
                self.on_new_item(item)

    def _read_current_payload(self) -> Tuple[Optional[str], Optional[object]]:
        if self.backend_name == "nspasteboard" and NSPasteboard is not None:
            try:
                pb = NSPasteboard.generalPasteboard()
                types = list(pb.types() or [])
                has_text = NSPasteboardTypeString in types

                if not has_text:
                    if NSPasteboardTypePNG in types:
                        ns_data = pb.dataForType_(NSPasteboardTypePNG)
                        if ns_data is not None and len(ns_data) > 16:
                            return "image", bytes(ns_data)
                    if NSPasteboardTypeTIFF in types:
                        ns_tiff = pb.dataForType_(NSPasteboardTypeTIFF)
                        if ns_tiff is not None and len(ns_tiff) > 16:
                            with Image.open(io.BytesIO(bytes(ns_tiff))) as im:
                                conv = im.convert("RGBA" if "A" in im.mode else "RGB")
                                out = io.BytesIO()
                                conv.save(out, format="PNG", optimize=True)
                                return "image", out.getvalue()

                if has_text:
                    s = pb.stringForType_(NSPasteboardTypeString)
                    if s:
                        return "text", str(s)
            except Exception:
                pass
            return None, None

        if self.backend_name == "pbpaste":
            try:
                res = subprocess.run(["pbpaste"], capture_output=True, timeout=1.2)
                if res.returncode == 0 and res.stdout:
                    return "text", res.stdout.decode("utf-8", errors="replace")
            except Exception:
                pass
        return None, None


def create_clipboard_watcher(db: Database, on_new_item: Callable[[dict], None]):
    """Factory that returns the right clipboard watcher for Windows, macOS, Linux desktop, or headless."""
    if sys.platform == "win32" and win32clipboard is not None:
        return WindowsClipboardWatcher(db=db, on_new_item=on_new_item)
    if sys.platform == "darwin":
        watcher = MacClipboardWatcher(db=db, on_new_item=on_new_item)
        if watcher.backend_name != "none":
            return watcher
    if sys.platform.startswith("linux"):
        watcher = LinuxClipboardWatcher(db=db, on_new_item=on_new_item)
        if watcher.backend_name != "none":
            return watcher
    return NoopClipboardWatcher(db=db, on_new_item=on_new_item)
