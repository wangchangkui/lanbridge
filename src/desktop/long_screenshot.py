from __future__ import annotations

import ctypes
from ctypes import wintypes
import importlib
import os
import sys
import time
try:
    import tkinter as tk
    from tkinter import filedialog
except Exception:
    tk = None  # type: ignore
    filedialog = None  # type: ignore
from typing import Any, Callable, List, Optional, Tuple

from PIL import Image, ImageChops, ImageDraw, ImageGrab, ImageTk

if sys.platform == "win32":
    import win32con
    import win32gui

    user32 = ctypes.windll.user32
else:
    win32con = None
    win32gui = None
    user32 = None

WDA_EXCLUDEFROMCAPTURE = 0x00000011
VK_ESCAPE = 0x1B

_NP_CHECKED = False
_NP_MOD: Any = None
_CV2_MOD: Any = None


def _get_np_cv2() -> Tuple[Any, Any]:
    """Dynamically load numpy and cv2 if present without forcing PyInstaller to bundle them."""
    global _NP_CHECKED, _NP_MOD, _CV2_MOD
    if _NP_CHECKED:
        return _NP_MOD, _CV2_MOD
    _NP_CHECKED = True
    try:
        _NP_MOD = importlib.import_module("numpy")
    except Exception:
        _NP_MOD = None
    try:
        _CV2_MOD = importlib.import_module("cv2")
    except Exception:
        _CV2_MOD = None
    return _NP_MOD, _CV2_MOD


# ==================== Fast in-process screen capture ====================
# Pillow's ImageGrab on macOS spawns `screencapture`, writes a Retina PNG to disk and decodes it
# (~300-700 ms). Quartz CGDisplayCreateImage reads the frame buffer in-process in ~15-40 ms.

_K_ALPHA_MASK = 0x1F
_K_BYTE_ORDER_MASK = 0x7000
_K_BYTE_ORDER_32_LITTLE = 0x2000
_ALPHA_FIRST_KINDS = (2, 4, 6)  # PremultipliedFirst, First, NoneSkipFirst
_ALPHA_LAST_KINDS = (1, 3, 5)  # PremultipliedLast, Last, NoneSkipLast


def _quartz_rawmode(bitmap_info: int) -> Optional[str]:
    """Map a CGBitmapInfo value to the Pillow raw mode for 32-bit RGBA frombuffer()."""
    alpha = int(bitmap_info) & _K_ALPHA_MASK
    little = (int(bitmap_info) & _K_BYTE_ORDER_MASK) == _K_BYTE_ORDER_32_LITTLE
    if alpha in _ALPHA_FIRST_KINDS:
        return "BGRA" if little else "ARGB"
    if alpha in _ALPHA_LAST_KINDS:
        return "ABGR" if little else "RGBA"
    return None


def _macos_quartz_grab(bbox: Optional[Tuple[int, int, int, int]] = None) -> Optional[Image.Image]:
    if sys.platform != "darwin":
        return None
    try:
        import Quartz  # type: ignore
    except Exception:
        return None
    try:
        did = Quartz.CGMainDisplayID()
        if bbox:
            left, top, right, bottom = bbox
            cg = Quartz.CGDisplayCreateImageForRect(
                did, Quartz.CGRectMake(left, top, right - left, bottom - top)
            )
        else:
            cg = Quartz.CGDisplayCreateImage(did)
        if cg is None:
            return None
        w = int(Quartz.CGImageGetWidth(cg))
        h = int(Quartz.CGImageGetHeight(cg))
        if w <= 0 or h <= 0:
            return None
        if int(Quartz.CGImageGetBitsPerPixel(cg)) != 32 or int(Quartz.CGImageGetBitsPerComponent(cg)) != 8:
            return None
        rawmode = _quartz_rawmode(int(Quartz.CGImageGetBitmapInfo(cg)))
        if rawmode is None:
            return None
        bpr = int(Quartz.CGImageGetBytesPerRow(cg))
        data = Quartz.CGDataProviderCopyData(Quartz.CGImageGetDataProvider(cg))
        if data is None:
            return None
        buf = bytes(data)
        if len(buf) < bpr * h:
            return None
        return Image.frombuffer("RGBA", (w, h), buf, "raw", rawmode, bpr, 1).convert("RGB")
    except Exception:
        return None


def fast_downscale(img: Image.Image, size: Tuple[int, int]) -> Image.Image:
    """Downscale Retina captures to logical points cheaply (integer box reduce when possible)."""
    tw, th = int(size[0]), int(size[1])
    w, h = img.size
    if (w, h) == (tw, th) or tw <= 0 or th <= 0:
        return img
    if w > tw and h > th and w % tw == 0 and h % th == 0 and (w // tw) == (h // th):
        return img.reduce(w // tw)
    if w > tw * 1.5:
        return img.resize((tw, th), Image.Resampling.BILINEAR, reducing_gap=2.0)
    return img.resize((tw, th), Image.Resampling.BILINEAR)


def grab_screen(
    bbox: Optional[Tuple[int, int, int, int]] = None,
    target_size: Optional[Tuple[int, int]] = None,
) -> Image.Image:
    """Capture the screen (or a logical-point bbox) as RGB, using the fastest path per platform."""
    img: Optional[Image.Image] = None
    if sys.platform == "darwin":
        img = _macos_quartz_grab(bbox)
        if img is None:
            img = ImageGrab.grab(bbox=bbox) if bbox else ImageGrab.grab()
    else:
        img = ImageGrab.grab(bbox=bbox, all_screens=True)
    if img.mode != "RGB":
        img = img.convert("RGB")
    if target_size:
        img = fast_downscale(img, target_size)
    return img


def prewarm_screen_capture() -> None:
    """Import the pyobjc Quartz bridge in the background so the first hotkey press has no import stall."""
    if sys.platform != "darwin":
        return

    def _warm():
        try:
            import Quartz  # type: ignore  # noqa: F401
        except Exception:
            pass

    try:
        import threading

        threading.Thread(target=_warm, name="LanBridgeQuartzWarm", daemon=True).start()
    except Exception:
        pass


def _exclude_window_from_capture(tk_win: tk.Misc) -> int:
    """
    Ask Windows 10 (2004+) / Windows 11 DWM compositor to exclude this floating UI window
    from BitBlt / ImageGrab screen captures so it never pollutes scrolling frames.
    Returns top-level HWND.
    """
    if sys.platform != "win32" or user32 is None or win32gui is None:
        return 0
    try:
        hwnd = int(tk_win.winfo_id())
        parent = win32gui.GetParent(hwnd)
        top_hwnd = parent if parent else hwnd
        user32.SetWindowDisplayAffinity(wintypes.HWND(top_hwnd), wintypes.DWORD(WDA_EXCLUDEFROMCAPTURE))
        return top_hwnd
    except Exception:
        return 0


def _make_window_click_through(tk_win: tk.Misc):
    """Apply WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW so mouse & wheel pass straight through."""
    if sys.platform != "win32" or win32gui is None or win32con is None:
        return
    try:
        hwnd = int(tk_win.winfo_id())
        parent = win32gui.GetParent(hwnd)
        top_hwnd = parent if parent else hwnd
        ex_style = win32gui.GetWindowLong(top_hwnd, win32con.GWL_EXSTYLE)
        ex_style |= (
            win32con.WS_EX_LAYERED
            | win32con.WS_EX_TRANSPARENT
            | win32con.WS_EX_TOOLWINDOW
        )
        win32gui.SetWindowLong(top_hwnd, win32con.GWL_EXSTYLE, ex_style)
    except Exception:
        pass


class LongImageStitcher:
    """
    Scrolling screenshot stitching engine supporting:
      - Automatic active-column isolation (ignores static left/right sidebars and right scrollbars)
      - Sticky top header & sticky bottom footer preservation (never duplicates fixed bars)
      - High-texture multi-strip template matching (OpenCV/NumPy fast path + Pillow C fallback)
    """

    MAX_HEIGHT = 28000

    def __init__(self, initial_frame: Image.Image):
        self.base_w, self.base_h = initial_frame.size
        self.prev_frame = initial_frame.convert("RGB")
        self.stitched = self.prev_frame.copy()
        self.frames_added = 0

    @property
    def size(self) -> Tuple[int, int]:
        return self.stitched.size

    def get_result(self) -> Image.Image:
        return self.stitched.copy()

    def push_frame(self, frame: Image.Image) -> int:
        """
        Attempt to stitch a newly captured viewport frame.
        Returns vertical pixel height added (0 if screen did not scroll or reached max height).
        """
        curr = frame.convert("RGB")
        if curr.size != (self.base_w, self.base_h):
            curr = curr.resize((self.base_w, self.base_h), Image.Resampling.BILINEAR)

        if self.stitched.height >= self.MAX_HEIGHT:
            return 0

        np_mod, cv2_mod = _get_np_cv2()
        if np_mod is not None:
            res = self._detect_shift_numpy(self.prev_frame, curr, np_mod, cv2_mod)
        else:
            res = self._detect_shift_pillow(self.prev_frame, curr)

        if res is None:
            return 0

        dy, movable_y2 = res
        if dy < 2:
            return 0

        # Clamp height if nearing MAX_HEIGHT
        if self.stitched.height + dy > self.MAX_HEIGHT:
            dy = max(0, self.MAX_HEIGHT - self.stitched.height)
            if dy < 2:
                return 0

        self._graft_scrolled_band(curr, dy, movable_y2)
        self.prev_frame = curr
        self.frames_added += 1
        return dy

    def _graft_scrolled_band(self, curr: Image.Image, dy: int, movable_y2: int):
        """
        Strip previous bottom static footer (H - movable_y2) from stitched image,
        softly blend a 3px seam, and append newly exposed content + fresh bottom footer.
        """
        h = self.base_h
        w = self.base_w
        footer_h = max(0, h - movable_y2)
        keep_h = max(1, self.stitched.height - footer_h)

        new_band_top = max(0, movable_y2 - dy)
        tail_crop = curr.crop((0, new_band_top, w, h))
        new_total_h = keep_h + tail_crop.height

        merged = Image.new("RGB", (w, new_total_h))
        merged.paste(self.stitched.crop((0, 0, w, keep_h)), (0, 0))
        merged.paste(tail_crop, (0, keep_h))

        # 3px feather blend right above the seam to smooth sub-pixel ClearType / scroll jitter
        blend_rows = min(3, keep_h, new_band_top)
        if blend_rows >= 2:
            for i in range(blend_rows):
                alpha = (i + 1) / float(blend_rows + 1)
                prev_row = self.stitched.crop((0, keep_h - blend_rows + i, w, keep_h - blend_rows + i + 1))
                curr_row = curr.crop((0, new_band_top - blend_rows + i, w, new_band_top - blend_rows + i + 1))
                blended = Image.blend(prev_row, curr_row, alpha)
                merged.paste(blended, (0, keep_h - blend_rows + i))

        self.stitched = merged

    def _detect_shift_numpy(
        self, prev_img: Image.Image, curr_img: Image.Image, np: Any, cv2: Any
    ) -> Optional[Tuple[int, int]]:
        """Detect (dy, movable_y2) using NumPy active-band isolation + template matching."""
        prev_g = np.asarray(prev_img.convert("L"), dtype=np.float32)
        curr_g = np.asarray(curr_img.convert("L"), dtype=np.float32)
        h, w = prev_g.shape
        if h < 48 or w < 48:
            return None

        # Exclude extreme left 3% border and right 6% scrollbar thumb
        x_min = max(2, int(w * 0.03))
        x_max = min(w - 2, max(x_min + 24, int(w * 0.94)))

        abs_diff = np.abs(curr_g[:, x_min:x_max] - prev_g[:, x_min:x_max])
        if float(abs_diff.mean()) < 0.35:
            return None

        # 1. Isolate active changing horizontal columns so static left/right sidebars are ignored!
        col_diff = abs_diff.mean(axis=0)
        active_cols = np.where(col_diff > 1.2)[0]
        if active_cols.size >= max(16, int((x_max - x_min) * 0.15)):
            ax1 = x_min + int(active_cols[0])
            ax2 = x_min + int(active_cols[-1]) + 1
            if ax2 - ax1 < 32:
                ax1, ax2 = x_min, x_max
        else:
            ax1, ax2 = x_min, x_max

        # 2. Detect sticky top header (movable_y1) and sticky bottom footer (movable_y2)
        row_diff = np.abs(curr_g[:, ax1:ax2] - prev_g[:, ax1:ax2]).mean(axis=1)
        changed_rows = np.where(row_diff > 1.15)[0]
        if changed_rows.size < 16:
            return None

        movable_y1 = int(changed_rows[0])
        movable_y2 = int(changed_rows[-1]) + 1

        # Cap sticky header/footer at 42% of viewport height each so sparse whitespace doesn't over-trim
        movable_y1 = min(movable_y1, int(h * 0.42))
        movable_y2 = max(movable_y2, int(h * 0.58))
        movable_h = movable_y2 - movable_y1
        if movable_h < 40:
            return None

        # Horizontal downsample to <= 320px width for fast, noise-resistant matching
        sub_w = ax2 - ax1
        step_x = max(1, sub_w // 280)
        p_zone = prev_g[movable_y1:movable_y2, ax1:ax2:step_x]
        c_zone = curr_g[movable_y1:movable_y2, ax1:ax2:step_x]

        strip_h = max(18, min(42, movable_h // 5))
        # Vertical gradient energy per row to pick high-contrast text/UI anchor strips
        v_grad = np.abs(np.diff(p_zone, axis=0)).mean(axis=1)

        # Sample up to 3 anchor windows from the lower-middle region [35% .. 92%] of p_zone
        cand_start = max(8, int(movable_h * 0.35))
        cand_end = max(cand_start + 1, movable_h - strip_h - 2)
        if cand_end <= cand_start:
            return None

        # Partition candidate range into 3 buckets and pick highest-energy strip in each bucket
        anchors: List[int] = []
        n_buckets = 3
        span = max(1, (cand_end - cand_start) // n_buckets)
        for b in range(n_buckets):
            b0 = cand_start + b * span
            b1 = cand_end if b == n_buckets - 1 else min(cand_end, b0 + span)
            if b1 <= b0:
                continue
            best_y = b0
            best_e = -1.0
            for sy in range(b0, b1, max(1, strip_h // 4)):
                energy = float(v_grad[sy : sy + strip_h - 1].mean())
                if energy > best_e:
                    best_e = energy
                    best_y = sy
            if best_e >= 0.45:
                anchors.append(best_y)

        if not anchors:
            # Fallback if content has subtle contrast
            anchors = [max(8, int(movable_h * 0.65))]

        votes: List[Tuple[int, float]] = []
        min_dy = 2
        for sy in anchors:
            if sy < min_dy:
                continue
            tpl = p_zone[sy : sy + strip_h, :]
            # Include dy=0 and up to 36px of upward scroll (dy<0) in search_area so stationary
            # hover/cursor changes or upward wheel scrolls match at dy<=0 instead of false periodic rows!
            search_top = 0
            upward_pad = min(36, movable_h - (sy + strip_h))
            search_bot = sy + strip_h + max(0, upward_pad)
            search_area = c_zone[search_top:search_bot, :]
            if search_area.shape[0] < strip_h:
                continue

            if cv2 is not None:
                res_map = cv2.matchTemplate(search_area, tpl, cv2.TM_SQDIFF_NORMED)
                min_val, _, min_loc, _ = cv2.minMaxLoc(res_map)
                matched_y = search_top + int(min_loc[1])
                dy = sy - matched_y
                score = float(min_val)  # Lower is better (0.0 = exact match)
                if dy <= 0:
                    # Stationary or upward scroll detected cleanly
                    return None
                if dy >= min_dy and score < 0.22:
                    votes.append((dy, score))
            else:
                best_dy = 0
                best_mad = 999.0
                for cand_y in range(search_top, search_bot - strip_h + 1):
                    mad = float(np.abs(c_zone[cand_y : cand_y + strip_h, :] - tpl).mean())
                    if mad < best_mad:
                        best_mad = mad
                        best_dy = sy - cand_y
                if best_dy <= 0:
                    return None
                if best_dy >= min_dy and best_mad < 14.0:
                    votes.append((best_dy, best_mad / 255.0))

        if not votes:
            return None

        # Verify winning dy across the entire overlapping movable viewport!
        votes.sort(key=lambda x: x[1])
        best_dy = votes[0][0]
        if len(votes) >= 2 and abs(votes[0][0] - votes[1][0]) <= 3:
            best_dy = int(round((votes[0][0] + votes[1][0]) * 0.5))

        overlap_h = movable_h - best_dy
        if overlap_h >= 20:
            overlap_mad = float(np.abs(p_zone[best_dy:, :] - c_zone[:overlap_h, :]).mean())
            if overlap_mad > 22.0:
                return None

        return best_dy, movable_y2

    def _detect_shift_pillow(
        self, prev_img: Image.Image, curr_img: Image.Image
    ) -> Optional[Tuple[int, int]]:
        """Zero-dependency pure-Pillow C-accelerated fallback for standalone executables."""
        w, h = prev_img.size
        if h < 48 or w < 48:
            return None

        x_min = max(2, int(w * 0.06))
        x_max = min(w - 2, max(x_min + 20, int(w * 0.93)))
        sw = min(140, max(32, (x_max - x_min) // 4))

        p_small = prev_img.crop((x_min, 0, x_max, h)).convert("L").resize((sw, h), Image.Resampling.BILINEAR)
        c_small = curr_img.crop((x_min, 0, x_max, h)).convert("L").resize((sw, h), Image.Resampling.BILINEAR)

        diff_im = ImageChops.difference(p_small, c_small)
        col_avgs = list(diff_im.resize((sw, 1), Image.Resampling.BOX).getdata())
        active_x = [x for x, val in enumerate(col_avgs) if val > 2]
        if len(active_x) >= max(8, sw // 6) and (active_x[-1] + 1 - active_x[0]) >= 10:
            ax1, ax2 = active_x[0], active_x[-1] + 1
            p_small = p_small.crop((ax1, 0, ax2, h))
            c_small = c_small.crop((ax1, 0, ax2, h))
            sw = ax2 - ax1
            diff_im = ImageChops.difference(p_small, c_small)

        row_avgs = list(diff_im.resize((1, h), Image.Resampling.BOX).getdata())
        changed = [y for y, val in enumerate(row_avgs) if val > 2]
        if len(changed) < 16:
            return None

        movable_y1 = min(changed[0], int(h * 0.42))
        movable_y2 = max(changed[-1] + 1, int(h * 0.58))
        movable_h = movable_y2 - movable_y1
        if movable_h < 40:
            return None

        strip_h = max(18, min(36, movable_h // 5))
        sy = movable_y1 + max(10, int(movable_h * 0.70) - strip_h // 2)
        sy = min(sy, movable_y2 - strip_h - 1)
        if sy - movable_y1 < 6:
            return None

        tpl = p_small.crop((0, sy, sw, sy + strip_h))
        best_dy = 0
        best_err = 999.0

        # Coarse-to-fine search (include dy=0 and slight upward margin to prevent false periodic matches)
        search_min_y = movable_y1
        search_max_y = min(movable_y2 - strip_h, sy + 24)
        coarse_y = sy
        for cy in range(search_min_y, search_max_y + 1, 3):
            cand = c_small.crop((0, cy, sw, cy + strip_h))
            err = ImageChops.difference(tpl, cand).resize((1, 1), Image.Resampling.BOX).getpixel((0, 0))
            if err < best_err:
                best_err = err
                coarse_y = cy

        for cy in range(max(search_min_y, coarse_y - 3), min(search_max_y, coarse_y + 3) + 1):
            cand = c_small.crop((0, cy, sw, cy + strip_h))
            err = ImageChops.difference(tpl, cand).resize((1, 1), Image.Resampling.BOX).getpixel((0, 0))
            if err <= best_err:
                best_err = err
                best_dy = sy - cy

        if best_dy < 2 or best_err > 18:
            return None
        return best_dy, movable_y2


class _HudBtn(tk.Label if tk is not None else object):
    """Cross-platform flat button built on tk.Label (fixes white Aqua NSButton on macOS)."""

    def __init__(
        self,
        parent,
        text: str,
        font,
        command: Optional[Callable[[], None]] = None,
        bg: str = "#1E293B",
        fg: str = "#E2E8F0",
        hover_bg: str = "#334155",
        hover_fg: str = "#FFFFFF",
        pady: int = 5,
    ):
        super().__init__(
            parent,
            text=text,
            font=font,
            bg=bg,
            fg=fg,
            pady=pady,
            bd=0,
            highlightthickness=0,
            cursor="hand2",
            anchor="center",
        )
        self._cmd = command
        self._bg = bg
        self._fg = fg
        self._hover_bg = hover_bg
        self._hover_fg = hover_fg
        self.bind("<Enter>", lambda _e: super(_HudBtn, self).configure(bg=self._hover_bg, fg=self._hover_fg))
        self.bind("<Leave>", lambda _e: super(_HudBtn, self).configure(bg=self._bg, fg=self._fg))
        self.bind("<ButtonRelease-1>", self._on_release)

    def _on_release(self, event):
        if self._cmd is None:
            return
        try:
            if 0 <= event.x <= self.winfo_width() and 0 <= event.y <= self.winfo_height():
                self._cmd()
        except Exception:
            self._cmd()


class LongScreenshotSession:
    """
    User mouse-wheel driven scrolling capture controller:
      - Click-through hollow selection border outside screen_bbox (excluded from DWM capture)
      - High-frequency (~14 FPS) passive viewport watcher following the user's own mouse wheel
      - Compact floating studio HUD showing live stitched thumbnail, pixel dimensions,
        Save As, Cancel (Esc), and Finish & Sync
    """

    HUD_W = 256
    HUD_H = 352
    POLL_MS = 70

    def __init__(
        self,
        parent: tk.Tk,
        screen_bbox: Tuple[int, int, int, int],
        initial_frame: Image.Image,
        virtual_rect: Tuple[int, int, int, int],
        on_complete: Callable[[Image.Image], None],
        on_close: Optional[Callable[[], None]] = None,
    ):
        self.parent = parent
        self.screen_bbox = screen_bbox  # (sx1, sy1, sx2, sy2) in virtual desktop coordinates
        self.vx, self.vy, self.vw, self.vh = virtual_rect
        self.on_complete = on_complete
        self.on_close = on_close

        self.stitcher = LongImageStitcher(initial_frame)
        self._closed = False
        self._after_id: Optional[str] = None
        self._esc_armed = False
        if sys.platform == "win32":
            self._ui_font, self._mono_font = "Microsoft YaHei UI", "Consolas"
        elif sys.platform == "darwin":
            self._ui_font, self._mono_font = "PingFang SC", "Menlo"
        else:
            self._ui_font, self._mono_font = "Sans", "Monospace"
        self._frame_win: Optional[tk.Toplevel] = None
        self._border_wins: List[tk.Toplevel] = []
        self._preview_photo: Optional[ImageTk.PhotoImage] = None

        self._build_hollow_frame()
        self._build_hud_window()
        self._after_id = self.parent.after(self.POLL_MS, self._tick_loop)

    # ==================== Click-Through Border & Floating Studio HUD ====================

    def _build_hollow_frame(self):
        sx1, sy1, sx2, sy2 = self.screen_bbox
        pad = 3
        fx = sx1 - pad
        fy = sy1 - pad
        fw = (sx2 - sx1) + pad * 2
        fh = (sy2 - sy1) + pad * 2

        if sys.platform != "win32":
            # `-transparentcolor` is Windows-only; on macOS Aqua it renders as a solid black box
            # covering the entire capture region! Draw 4 thin border strips strictly OUTSIDE screen_bbox
            # so the capture area stays 100% live, scrollable, and never polluted.
            t = 2
            strips = [
                (sx1 - t, sy1 - t, (sx2 - sx1) + t * 2, t),  # top
                (sx1 - t, sy2, (sx2 - sx1) + t * 2, t),      # bottom
                (sx1 - t, sy1, t, max(1, sy2 - sy1)),        # left
                (sx2, sy1, t, max(1, sy2 - sy1)),            # right
            ]
            for bx, by, bw, bh in strips:
                w = tk.Toplevel(self.parent)
                w.withdraw()
                w.overrideredirect(True)
                w.attributes("-topmost", True)
                w.configure(bg="#2563EB")
                w.geometry(f"{max(1, bw)}x{max(1, bh)}+{bx}+{by}")
                w.deiconify()
                w.update_idletasks()
                self._position_toplevel(w, bx, by, max(1, bw), max(1, bh))
                self._border_wins.append(w)
            return

        key_color = "#010203"
        self._frame_win = tk.Toplevel(self.parent)
        self._frame_win.withdraw()
        self._frame_win.overrideredirect(True)
        self._frame_win.attributes("-topmost", True)
        self._frame_win.configure(bg=key_color)
        try:
            self._frame_win.wm_attributes("-transparentcolor", key_color)
        except Exception:
            pass

        cv = tk.Canvas(
            self._frame_win,
            width=fw,
            height=fh,
            bg=key_color,
            highlightthickness=0,
            bd=0,
        )
        cv.pack(fill="both", expand=True)
        # Draw 2px blue indicator strictly inside the 3px outer margin
        cv.create_rectangle(1, 1, fw - 2, fh - 2, outline="#2563EB", width=2)

        self._frame_win.deiconify()
        self._frame_win.update_idletasks()
        self._position_toplevel(self._frame_win, fx, fy, fw, fh)
        _exclude_window_from_capture(self._frame_win)
        _make_window_click_through(self._frame_win)

    def _build_hud_window(self):
        self._hud_win = tk.Toplevel(self.parent)
        self._hud_win.withdraw()
        self._hud_win.overrideredirect(True)
        self._hud_win.attributes("-topmost", True)
        self._hud_win.configure(bg="#0F172A")

        shell = tk.Frame(
            self._hud_win,
            bg="#0F172A",
            highlightbackground="#334155",
            highlightthickness=1,
            padx=12,
            pady=11,
        )
        shell.pack(fill="both", expand=True)

        # Draggable Header Bar
        hdr = tk.Frame(shell, bg="#0F172A", cursor="fleur")
        hdr.pack(fill="x", pady=(0, 8))

        self._title_lbl = tk.Label(
            hdr,
            text="↕ 滚动长截图",
            font=(self._ui_font, 10, "bold"),
            bg="#0F172A",
            fg="#F8FAFC",
            cursor="fleur",
        )
        self._title_lbl.pack(side="left")

        self._badge_lbl = tk.Label(
            hdr,
            text=" 等待滚轮 ",
            font=(self._ui_font, 8, "bold"),
            bg="#334155",
            fg="#E2E8F0",
            padx=6,
            pady=1,
        )
        self._badge_lbl.pack(side="right")

        for w in (hdr, self._title_lbl):
            w.bind("<ButtonPress-1>", self._start_hud_drag)
            w.bind("<B1-Motion>", self._on_hud_drag)

        # Bottom Controls (packed from bottom up so buttons are never clipped at any DPI!)
        row2 = tk.Frame(shell, bg="#0F172A")
        row2.pack(side="bottom", fill="x")

        _HudBtn(
            row2,
            text="✓ 完成长截图",
            font=(self._ui_font, 10 if sys.platform == "darwin" else 9, "bold"),
            bg="#2563EB",
            fg="#FFFFFF",
            hover_bg="#1D4ED8",
            hover_fg="#FFFFFF",
            pady=7,
            command=self.finish,
        ).pack(fill="x")

        row1 = tk.Frame(shell, bg="#0F172A")
        row1.pack(side="bottom", fill="x", pady=(0, 6))

        _HudBtn(
            row1,
            text="另存为",
            font=(self._ui_font, 9 if sys.platform == "darwin" else 8, "bold"),
            bg="#1E293B",
            fg="#E2E8F0",
            hover_bg="#334155",
            hover_fg="#FFFFFF",
            pady=5,
            command=self.save_as_file,
        ).pack(side="left", fill="x", expand=True, padx=(0, 6))

        _HudBtn(
            row1,
            text="✕ 取消 (Esc)",
            font=(self._ui_font, 9 if sys.platform == "darwin" else 8, "bold"),
            bg="#1E293B",
            fg="#FCA5A5",
            hover_bg="#334155",
            hover_fg="#FECACA",
            pady=5,
            command=self.cancel,
        ).pack(side="right", fill="x", expand=True)

        self._hint_lbl = tk.Label(
            shell,
            text="在框选区域内向下滚动鼠标滚轮，实时拼接",
            font=(self._ui_font, 8),
            bg="#0F172A",
            fg="#94A3B8",
            anchor="w",
        )
        self._hint_lbl.pack(side="bottom", fill="x", pady=(1, 9))

        w0, h0 = self.stitcher.size
        self._dim_lbl = tk.Label(
            shell,
            text=f"{w0} × {h0} px  (1.0 屏)",
            font=(self._mono_font, 9, "bold"),
            bg="#0F172A",
            fg="#93C5FD",
            anchor="w",
        )
        self._dim_lbl.pack(side="bottom", fill="x")

        # Live Preview Canvas fills remaining middle area cleanly
        preview_wrap = tk.Frame(
            shell,
            bg="#1E293B",
            highlightbackground="#334155",
            highlightthickness=1,
        )
        preview_wrap.pack(side="top", fill="both", expand=True, pady=(0, 8))

        self._preview_cv = tk.Canvas(
            preview_wrap,
            width=232,
            height=176,
            bg="#1E293B",
            highlightthickness=0,
            bd=0,
        )
        self._preview_cv.pack(fill="both", expand=True)

        self._hud_win.bind("<Escape>", lambda _e: self.cancel())
        self._hud_win.bind("<Return>", lambda _e: self.finish())

        self._hud_win.update_idletasks()
        self.hud_w = max(self.HUD_W, self._hud_win.winfo_reqwidth())
        self.hud_h = max(self.HUD_H, self._hud_win.winfo_reqheight())
        hx, hy = self._compute_initial_hud_pos()
        self._hud_bounds = [hx, hy, hx + self.hud_w, hy + self.hud_h]

        self._hud_win.deiconify()
        self._hud_win.update_idletasks()
        self._position_toplevel(self._hud_win, hx, hy, self.hud_w, self.hud_h)
        _exclude_window_from_capture(self._hud_win)
        self._refresh_preview()

    def _compute_initial_hud_pos(self) -> Tuple[int, int]:
        sx1, sy1, sx2, sy2 = self.screen_bbox
        vx2 = self.vx + self.vw
        vy2 = self.vy + self.vh
        hw = getattr(self, "hud_w", self.HUD_W)
        hh = getattr(self, "hud_h", self.HUD_H)

        # Prefer right of selection; else left; else top-right corner
        if sx2 + 14 + hw <= vx2 - 6:
            hx = sx2 + 14
        elif sx1 - 14 - hw >= self.vx + 6:
            hx = sx1 - 14 - hw
        else:
            hx = max(self.vx + 10, min(sx2 - hw - 14, vx2 - hw - 14))

        hy = max(self.vy + 12, min(sy1, vy2 - hh - 16))
        return hx, hy

    def _position_toplevel(self, win: tk.Toplevel, x: int, y: int, w: int, h: int):
        if sys.platform == "win32" and win32gui is not None and win32con is not None:
            try:
                hwnd = int(win.winfo_id())
                parent = win32gui.GetParent(hwnd)
                target = parent if parent else hwnd
                win32gui.SetWindowPos(
                    target,
                    win32con.HWND_TOPMOST,
                    int(x),
                    int(y),
                    int(w),
                    int(h),
                    win32con.SWP_NOACTIVATE | win32con.SWP_SHOWWINDOW,
                )
                return
            except Exception:
                pass
        xs = f"+{x}" if x >= 0 else f"-{abs(x)}"
        ys = f"+{y}" if y >= 0 else f"-{abs(y)}"
        win.geometry(f"{w}x{h}{xs}{ys}")

    def _start_hud_drag(self, event):
        self._drag_offset = (event.x, event.y)

    def _on_hud_drag(self, event):
        ox, oy = getattr(self, "_drag_offset", (0, 0))
        nx = self._hud_win.winfo_pointerx() - ox
        ny = self._hud_win.winfo_pointery() - oy
        hw = getattr(self, "hud_w", self.HUD_W)
        hh = getattr(self, "hud_h", self.HUD_H)
        self._hud_bounds = [nx, ny, nx + hw, ny + hh]
        self._position_toplevel(self._hud_win, nx, ny, hw, hh)

    # ==================== Manual Mouse-Wheel Real-Time Stitching Loop ====================

    def _poll_escape_key(self) -> bool:
        """Allow pressing Esc globally even when target browser/editor holds keyboard focus."""
        if sys.platform != "win32" or user32 is None:
            return False
        try:
            down = bool(user32.GetAsyncKeyState(VK_ESCAPE) & 0x8000)
            if not self._esc_armed:
                if not down:
                    self._esc_armed = True
                return False
            return down
        except Exception:
            return False

    def _tick_loop(self):
        if self._closed:
            return
        if self._poll_escape_key():
            self.cancel()
            return

        try:
            if sys.platform == "darwin":
                # Keep full native Retina pixels to match initial_frame from ScreenshotOverlay._crop_hires().
                frame = grab_screen(bbox=self.screen_bbox, target_size=None)
            else:
                frame = ImageGrab.grab(bbox=self.screen_bbox, all_screens=True)
            added_dy = self.stitcher.push_frame(frame)
        except Exception:
            added_dy = 0

        if added_dy > 0:
            self._refresh_preview()
            if not self._closed and self._hud_win.winfo_exists():
                _, cur_h = self.stitcher.size
                if cur_h >= LongImageStitcher.MAX_HEIGHT:
                    self._badge_lbl.configure(text=" 已达上限 ", bg="#B45309", fg="#FFFFFF")
                    self._hint_lbl.configure(text="已达最大高度上限，请点击完成保存", fg="#FCD34D")
                else:
                    self._badge_lbl.configure(text=" 实时拼接中 ", bg="#15803D", fg="#FFFFFF")
                    self._hint_lbl.configure(text="继续向下滚动滚轮可追加，滚完点击完成", fg="#86EFAC")

        if not self._closed:
            self._after_id = self.parent.after(self.POLL_MS, self._tick_loop)

    def _refresh_preview(self):
        if self._closed or not self._hud_win.winfo_exists():
            return
        full_img = self.stitcher.stitched
        w, h = full_img.size
        screens = max(1.0, h / float(max(1, self.stitcher.base_h)))
        self._dim_lbl.configure(text=f"{w} × {h} px  ({screens:.1f} 屏)")

        self._preview_cv.update_idletasks()
        cv_w = max(210, self._preview_cv.winfo_width())
        cv_h = max(156, self._preview_cv.winfo_height())
        scale = min((cv_w - 12) / float(max(1, w)), (cv_h - 10) / float(max(1, h)))
        tw = max(1, int(round(w * scale)))
        th = max(1, int(round(h * scale)))
        thumb = full_img.resize((tw, th), Image.Resampling.BILINEAR)

        self._preview_photo = ImageTk.PhotoImage(thumb)
        self._preview_cv.delete("all")
        cx, cy = cv_w // 2, cv_h // 2
        self._preview_cv.create_rectangle(
            cx - tw // 2 - 1,
            cy - th // 2 - 1,
            cx - tw // 2 + tw + 1,
            cy - th // 2 + th + 1,
            outline="#475569",
            fill="#0F172A",
        )
        self._preview_cv.create_image(cx, cy, image=self._preview_photo, anchor="center")

    # ==================== Save / Finish / Cancel ====================

    def save_as_file(self):
        final_img = self.stitcher.get_result()
        default_name = f"LanBridge_长截图_{time.strftime('%Y%m%d_%H%M%S')}.png"
        self._hud_win.attributes("-topmost", False)
        path = filedialog.asksaveasfilename(
            parent=self._hud_win,
            title="保存长截图",
            initialfile=default_name,
            defaultextension=".png",
            filetypes=[("PNG 图片", "*.png"), ("JPEG 图片", "*.jpg")],
        )
        if not path:
            if not self._closed and self._hud_win.winfo_exists():
                self._hud_win.attributes("-topmost", True)
            return
        try:
            fmt = "JPEG" if path.lower().endswith((".jpg", ".jpeg")) else "PNG"
            final_img.save(path, format=fmt)
        except Exception:
            pass
        # Also copy & sync to LanBridge clipboard stream when finishing via Save As!
        self._cleanup()
        self.on_complete(final_img)

    def finish(self):
        final_img = self.stitcher.get_result()
        self._cleanup()
        self.on_complete(final_img)

    def cancel(self):
        self._cleanup()

    def _cleanup(self):
        if self._closed:
            return
        self._closed = True
        if self._after_id is not None:
            try:
                self.parent.after_cancel(self._after_id)
            except Exception:
                pass
            self._after_id = None
        for bw in getattr(self, "_border_wins", []):
            try:
                if bw.winfo_exists():
                    bw.destroy()
            except Exception:
                pass
        self._border_wins = []
        for win_attr in ("_frame_win", "_hud_win"):
            w = getattr(self, win_attr, None)
            if w is not None:
                try:
                    if w.winfo_exists():
                        w.destroy()
                except Exception:
                    pass
        if self.on_close:
            try:
                self.on_close()
            except Exception:
                pass
