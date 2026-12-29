from __future__ import annotations

import ctypes
from ctypes import wintypes
import io
import math
import os
import sys
import threading
import time
try:
    import tkinter as tk
    from tkinter import colorchooser, filedialog
except Exception:
    tk = None  # type: ignore
    colorchooser = None  # type: ignore
    filedialog = None  # type: ignore
from typing import Any, Callable, Dict, List, Optional, Tuple

from PIL import Image, ImageDraw, ImageEnhance, ImageFont, ImageGrab, ImageTk

from long_screenshot import LongScreenshotSession, fast_downscale, grab_screen, prewarm_screen_capture  # noqa: F401
from ocr_tool import OcrResultDialog

if sys.platform == "win32":
    import win32con
    import win32gui

    user32 = ctypes.windll.user32
    dwmapi = ctypes.windll.dwmapi
    kernel32 = ctypes.windll.kernel32
    dwmapi.DwmGetWindowAttribute.argtypes = [
        wintypes.HWND,
        wintypes.DWORD,
        ctypes.c_void_p,
        wintypes.DWORD,
    ]
    dwmapi.DwmGetWindowAttribute.restype = ctypes.c_long
else:
    win32con = None
    win32gui = None
    user32 = None
    dwmapi = None
    kernel32 = None

MOD_ALT = 0x0001
MOD_CONTROL = 0x0002
MOD_SHIFT = 0x0004
MOD_NOREPEAT = 0x4000
WM_HOTKEY = 0x0312
WM_QUIT = 0x0012
HOTKEY_ID_SCREENSHOT = 0x4C42  # 'LB'

DWMWA_EXTENDED_FRAME_BOUNDS = 9
DWMWA_CLOAKED = 14

SM_XVIRTUALSCREEN = 76
SM_YVIRTUALSCREEN = 77
SM_CXVIRTUALSCREEN = 78
SM_CYVIRTUALSCREEN = 79

PALETTE_COLORS = [
    "#EF4444",  # Red (default)
    "#F97316",  # Orange
    "#EAB308",  # Yellow
    "#22C55E",  # Green
    "#3B82F6",  # Blue
    "#A855F7",  # Purple
    "#0F172A",  # Slate Black
    "#FFFFFF",  # White
]

SIZE_PRESETS = [
    ("小", 2),
    ("中", 4),
    ("大", 8),
    ("特大", 14),
]


def hex_to_rgba(hex_color: str, alpha: int = 255) -> Tuple[int, int, int, int]:
    s = hex_color.lstrip("#")
    if len(s) == 3:
        s = "".join(ch * 2 for ch in s)
    if len(s) != 6:
        return (239, 68, 68, alpha)
    return (int(s[0:2], 16), int(s[2:4], 16), int(s[4:6], 16), alpha)


def get_virtual_screen_rect(parent: Optional[Any] = None) -> Tuple[int, int, int, int]:
    """Return (vx, vy, vw, vh) in GUI logical coordinates covering the target display area."""
    if sys.platform == "win32" and user32 is not None:
        vx = int(user32.GetSystemMetrics(SM_XVIRTUALSCREEN))
        vy = int(user32.GetSystemMetrics(SM_YVIRTUALSCREEN))
        vw = int(user32.GetSystemMetrics(SM_CXVIRTUALSCREEN))
        vh = int(user32.GetSystemMetrics(SM_CYVIRTUALSCREEN))
        if vw > 0 and vh > 0:
            return vx, vy, vw, vh
    if sys.platform == "darwin" and parent is not None:
        try:
            sw = int(parent.winfo_screenwidth())
            sh = int(parent.winfo_screenheight())
            if sw > 0 and sh > 0:
                return 0, 0, sw, sh
        except Exception:
            pass
    img = ImageGrab.grab()
    return 0, 0, img.width, img.height


_MAC_VK_ANSI_1 = 18
_DIM_LUT = [int(v * 0.42) for v in range(256)] * 3


def _is_macos_control_one_event(keycode: int, flags: int, quartz_mod) -> bool:
    """Return True when a Quartz keyDown event is exact Control+1 (no Cmd/Opt/Shift)."""
    if int(keycode) != _MAC_VK_ANSI_1:
        return False
    ctrl_mask = int(getattr(quartz_mod, "kCGEventFlagMaskControl", 0x00040000))
    cmd_mask = int(getattr(quartz_mod, "kCGEventFlagMaskCommand", 0x00100000))
    opt_mask = int(getattr(quartz_mod, "kCGEventFlagMaskAlternate", 0x00080000))
    shift_mask = int(getattr(quartz_mod, "kCGEventFlagMaskShift", 0x00020000))
    relevant = ctrl_mask | cmd_mask | opt_mask | shift_mask
    return (int(flags) & relevant) == ctrl_mask


def _activate_macos_app(overlay_size: Optional[Tuple[int, int]] = None):
    """Bring ONLY the screenshot overlay forward on macOS without popping the main window."""
    if sys.platform != "darwin":
        return
    try:
        from AppKit import NSApplication

        app = NSApplication.sharedApplication()
        if app is None:
            return
        target_win = None
        if overlay_size is not None:
            tw, th = overlay_size
            for w in list(app.windows() or []):
                try:
                    fr = w.frame()
                    if (
                        int(w.styleMask()) == 0
                        and abs(fr.size.width - tw) <= 4
                        and abs(fr.size.height - th) <= 4
                    ):
                        target_win = w
                        break
                except Exception:
                    continue
        if target_win is not None:
            try:
                # Elevate overlay above menu bar / full-screen apps (NSScreenSaverWindowLevel = 1000).
                target_win.setLevel_(1000)
                target_win.makeKeyAndOrderFront_(None)
            except Exception:
                pass
        app.activateIgnoringOtherApps_(True)
    except Exception:
        pass


def macos_app_is_active() -> bool:
    """True when LanBridge is the frontmost macOS app (user was looking at it)."""
    if sys.platform != "darwin":
        return False
    try:
        from AppKit import NSApplication

        app = NSApplication.sharedApplication()
        return bool(app is not None and app.isActive())
    except Exception:
        return False


def macos_hide_app() -> None:
    """Hide LanBridge (Cmd+H semantics) so focus returns to the app the user was in before the hotkey."""
    if sys.platform != "darwin":
        return
    try:
        from AppKit import NSApplication

        app = NSApplication.sharedApplication()
        if app is not None:
            app.hide_(None)
    except Exception:
        pass


_MAC_IGNORED_OWNERS = frozenset({
    "Window Server",
    "Wallpaper",
    "Dock",
    "Control Center",
    "SystemUIServer",
    "Notification Center",
    "Spotlight",
    "TextInputMenuAgent",
    "TextInputSwitcher",
    "loginwindow",
    "CoreServicesUIAgent",
    "WindowManager",
    "ScreenSaverEngine",
    "Universal Control",
    "OSDUIHelper",
    "talagent",
})
_MAC_IGNORED_TITLES = frozenset({
    "Fullscreen Backdrop",
    "Menu Bar",
    "StatusIndicator",
    "Item-0",
    "Notification Center",
    "Dock",
})


def _filter_macos_window_info(
    win_list: Any,
    vx: int,
    vy: int,
    vw: int,
    vh: int,
    own_pid: int,
) -> List[Dict[str, Any]]:
    """Filter Quartz CGWindowListCopyWindowInfo entries (front-to-back) into snappable rects."""
    results: List[Dict[str, Any]] = []
    seen_rects = set()
    if not win_list:
        return results

    for info in win_list:
        try:
            pid = int(info.get("kCGWindowOwnerPID", -1))
            if pid == own_pid:
                continue
            if int(info.get("kCGWindowLayer", -1)) != 0:
                continue
            if float(info.get("kCGWindowAlpha", 1.0)) <= 0.01:
                continue
            is_onscreen = info.get("kCGWindowIsOnscreen", True)
            if is_onscreen is not None and not bool(is_onscreen):
                continue

            owner = str(info.get("kCGWindowOwnerName") or "").strip()
            if owner in _MAC_IGNORED_OWNERS:
                continue
            raw_title = str(info.get("kCGWindowName") or "").strip()
            if raw_title in _MAC_IGNORED_TITLES:
                continue

            bounds = info.get("kCGWindowBounds")
            if not bounds:
                continue
            bx = float(bounds.get("X", 0.0))
            by = float(bounds.get("Y", 0.0))
            bw = float(bounds.get("Width", 0.0))
            bh = float(bounds.get("Height", 0.0))
            if bw < 40 or bh < 40:
                continue

            cx1 = max(0, min(vw, int(round(bx - vx))))
            cy1 = max(0, min(vh, int(round(by - vy))))
            cx2 = max(0, min(vw, int(round(bx + bw - vx))))
            cy2 = max(0, min(vh, int(round(by + bh - vy))))
            cw, ch = cx2 - cx1, cy2 - cy1
            if cw < 40 or ch < 40:
                continue

            # Guard against Finder exposing a full-screen untitled desktop surface at layer 0
            if owner == "Finder" and not raw_title and cw >= vw - 4 and ch >= vh - 4:
                continue

            rect = (cx1, cy1, cx2, cy2)
            if rect in seen_rects:
                continue
            seen_rects.add(rect)

            if owner and raw_title and raw_title != owner:
                title = f"{owner} · {raw_title}"
            else:
                title = raw_title or owner or "窗口"
            results.append({"rect": rect, "title": title})
        except Exception:
            continue
    return results


def _enumerate_macos_windows(vx: int, vy: int, vw: int, vh: int) -> List[Dict[str, Any]]:
    try:
        import Quartz  # type: ignore

        opts = Quartz.kCGWindowListOptionOnScreenOnly | Quartz.kCGWindowListExcludeDesktopElements
        win_list = Quartz.CGWindowListCopyWindowInfo(opts, Quartz.kCGNullWindowID)
        results = _filter_macos_window_info(win_list, vx, vy, vw, vh, os.getpid())
    except Exception:
        results = []
    results.append({"rect": (0, 0, vw, vh), "title": "全屏"})
    return results


def enumerate_snappable_windows(vx: int, vy: int, vw: int, vh: int) -> List[Dict[str, Any]]:
    """
    Enumerate visible desktop windows in Z-order (front-to-back):
      - Windows: Win32 EnumWindows + DWM extended frame bounds (excludes drop-shadow borders).
      - macOS:   Quartz CGWindowListCopyWindowInfo (layer 0, onscreen, ignores system overlays).
    Coordinates returned are converted to overlay canvas space (0..vw, 0..vh).
    """
    if sys.platform == "darwin":
        return _enumerate_macos_windows(vx, vy, vw, vh)
    if sys.platform != "win32" or win32gui is None or dwmapi is None:
        return [{"rect": (0, 0, vw, vh), "title": "全屏"}]

    results: List[Dict[str, Any]] = []
    tray_rects: List[Dict[str, Any]] = []
    own_pid = os.getpid()

    def _enum_cb(hwnd, _):
        try:
            if not win32gui.IsWindowVisible(hwnd) or win32gui.IsIconic(hwnd):
                return
            ex_style = win32gui.GetWindowLong(hwnd, win32con.GWL_EXSTYLE)
            if ex_style & win32con.WS_EX_TRANSPARENT:
                return

            cloaked = ctypes.c_int(0)
            dwmapi.DwmGetWindowAttribute(
                hwnd, DWMWA_CLOAKED, ctypes.byref(cloaked), ctypes.sizeof(cloaked)
            )
            if cloaked.value:
                return

            cls_name = win32gui.GetClassName(hwnd)
            if cls_name in ("Progman", "WorkerW", "Windows.UI.Core.CoreWindow"):
                return

            rc = wintypes.RECT()
            hr = dwmapi.DwmGetWindowAttribute(
                hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, ctypes.byref(rc), ctypes.sizeof(rc)
            )
            if hr == 0:
                x1, y1, x2, y2 = rc.left, rc.top, rc.right, rc.bottom
            else:
                x1, y1, x2, y2 = win32gui.GetWindowRect(hwnd)

            # Convert virtual screen coords -> canvas coords and clamp
            cx1 = max(0, min(vw, x1 - vx))
            cy1 = max(0, min(vh, y1 - vy))
            cx2 = max(0, min(vw, x2 - vx))
            cy2 = max(0, min(vh, y2 - vy))

            if (cx2 - cx1) < 28 or (cy2 - cy1) < 28:
                return

            title = (win32gui.GetWindowText(hwnd) or "").strip()
            entry = {"rect": (cx1, cy1, cx2, cy2), "title": title or cls_name}
            if cls_name in ("Shell_TrayWnd", "Shell_SecondaryTrayWnd"):
                tray_rects.append(entry)
            else:
                results.append(entry)
        except Exception:
            pass

    try:
        win32gui.EnumWindows(_enum_cb, None)
    except Exception:
        pass

    results.extend(tray_rects)
    results.append({"rect": (0, 0, vw, vh), "title": "全屏"})
    return results


def _load_cjk_font(px_size: int) -> ImageFont.FreeTypeFont:
    candidates = [
        r"C:\Windows\Fonts\msyhbd.ttc",
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\segoeui.ttf",
        "/System/Library/Fonts/PingFang.ttc",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    ]
    for path in candidates:
        if os.path.isfile(path):
            try:
                return ImageFont.truetype(path, px_size)
            except Exception:
                continue
    return ImageFont.load_default()


class GlobalHotkeyManager:
    """
    System-wide hotkey listener for Ctrl+1 (Windows) / Control+1 (macOS):
      - Windows: Win32 RegisterHotKey on a dedicated daemon thread.
      - macOS:   Carbon RegisterEventHotKey via bundled liblanbridge_sck.dylib (zero TCC needed),
                 with automatic fallback to Quartz CGEventTapCreate when running without the dylib
                 or when Carbon registration returns an error.
    """

    def __init__(self, on_trigger: Callable[[], None]):
        self.on_trigger = on_trigger
        self._thread: Optional[threading.Thread] = None
        self._thread_id: int = 0
        self._enabled = False
        self._registered = False
        self._ready = threading.Event()
        self._backend: str = ""
        self._last_error: str = ""
        # macOS Carbon polling state (no C->Python callbacks inside Carbon event dispatch)
        self._mac_sck_lib = None
        # macOS Quartz fallback state
        self._mac_runloop = None
        self._mac_tap = None
        self._mac_tap_cb = None

    @property
    def is_registered(self) -> bool:
        return self._registered

    @property
    def backend(self) -> str:
        return self._backend

    @property
    def last_error(self) -> str:
        return self._last_error

    def start(self) -> bool:
        self._last_error = ""
        if sys.platform == "darwin":
            return self._start_macos()
        if sys.platform != "win32" or user32 is None:
            return False
        if self._thread and self._thread.is_alive():
            return self._registered
        self._enabled = True
        self._ready.clear()
        self._thread = threading.Thread(
            target=self._loop, name="LanBridgeGlobalHotkey", daemon=True
        )
        self._thread.start()
        self._ready.wait(timeout=2.0)
        if self._registered:
            self._backend = "win32"
        return self._registered

    def stop(self):
        self._enabled = False
        if self._backend == "mac-carbon":
            self._stop_macos_carbon()
            return
        if self._backend == "mac-quartz":
            self._stop_macos_quartz()
            return
        tid = self._thread_id
        if tid and user32 is not None:
            try:
                user32.PostThreadMessageW(tid, WM_QUIT, 0, 0)
            except Exception:
                pass
        if self._thread and self._thread.is_alive():
            self._thread.join(timeout=1.5)
        self._thread = None
        self._thread_id = 0
        self._registered = False
        self._backend = ""

    # ---------------- macOS: Carbon primary + Quartz CGEventTap fallback ----------------

    def _start_macos(self) -> bool:
        if self._registered:
            return True
        if self._start_macos_carbon():
            return True
        return self._start_macos_quartz()

    def poll(self) -> int:
        """
        Poll pending triggers for macOS Carbon hotkey on the clean main UI thread.
        Returns the number of hotkey presses consumed.
        """
        if not self._enabled or self._backend != "mac-carbon":
            return 0
        lib = self._mac_sck_lib
        if lib is None or not hasattr(lib, "lb_mac_hotkey_consume"):
            return 0
        try:
            count = int(lib.lb_mac_hotkey_consume())
        except Exception:
            return 0
        if count > 0:
            self.on_trigger()
        return count

    def _start_macos_carbon(self) -> bool:
        try:
            from remote_control import load_macos_sck_dylib

            lib = load_macos_sck_dylib()
            if (
                lib is None
                or not hasattr(lib, "lb_mac_hotkey_register_poll")
                or not hasattr(lib, "lb_mac_hotkey_consume")
            ):
                self._last_error = "未加载原生 macOS 热键组件"
                return False

            if getattr(lib.lb_mac_hotkey_register_poll, "argtypes", None) is None:
                lib.lb_mac_hotkey_register_poll.argtypes = []
                lib.lb_mac_hotkey_register_poll.restype = ctypes.c_int32
            if getattr(lib.lb_mac_hotkey_consume, "argtypes", None) is None:
                lib.lb_mac_hotkey_consume.argtypes = []
                lib.lb_mac_hotkey_consume.restype = ctypes.c_int32
            if hasattr(lib, "lb_mac_hotkey_unregister"):
                lib.lb_mac_hotkey_unregister.argtypes = []
                lib.lb_mac_hotkey_unregister.restype = None

            self._enabled = True
            status = int(lib.lb_mac_hotkey_register_poll())
            if status == 0:
                self._mac_sck_lib = lib
                self._backend = "mac-carbon"
                self._registered = True
                self._last_error = ""
                return True
            self._enabled = False
            self._last_error = f"Carbon 热键注册失败 (OSStatus={status})"
            return False
        except Exception as exc:
            self._enabled = False
            self._last_error = f"Carbon 热键初始化异常: {exc}"
            return False

    def _stop_macos_carbon(self):
        lib = self._mac_sck_lib
        if lib is not None and hasattr(lib, "lb_mac_hotkey_unregister"):
            try:
                lib.lb_mac_hotkey_unregister()
            except Exception:
                pass
        self._mac_sck_lib = None
        self._registered = False
        self._backend = ""

    def _start_macos_quartz(self) -> bool:
        try:
            import Quartz  # type: ignore
        except Exception as exc:
            if not self._last_error:
                self._last_error = f"缺少 Quartz 支持: {exc}"
            return False
        if self._thread and self._thread.is_alive():
            return self._registered
        self._enabled = True
        self._ready.clear()
        self._thread = threading.Thread(
            target=self._loop_macos_quartz,
            args=(Quartz,),
            name="LanBridgeMacQuartzHotkey",
            daemon=True,
        )
        self._thread.start()
        self._ready.wait(timeout=2.0)
        if self._registered:
            self._backend = "mac-quartz"
        return self._registered

    def _loop_macos_quartz(self, Quartz):
        def _tap_cb(_proxy, event_type, event, _refcon):
            try:
                if event_type in (
                    Quartz.kCGEventTapDisabledByTimeout,
                    Quartz.kCGEventTapDisabledByUserInput,
                ):
                    if self._mac_tap is not None and self._enabled:
                        Quartz.CGEventTapEnable(self._mac_tap, True)
                    return event
                if event_type == Quartz.kCGEventKeyDown and self._enabled:
                    keycode = Quartz.CGEventGetIntegerValueField(
                        event, Quartz.kCGKeyboardEventKeycode
                    )
                    flags = Quartz.CGEventGetFlags(event)
                    if _is_macos_control_one_event(keycode, flags, Quartz):
                        autorepeat = Quartz.CGEventGetIntegerValueField(
                            event, Quartz.kCGKeyboardEventAutorepeat
                        )
                        if not autorepeat:
                            self.on_trigger()
                        return None
            except Exception:
                pass
            return event

        mask = Quartz.CGEventMaskBit(Quartz.kCGEventKeyDown)
        tap = Quartz.CGEventTapCreate(
            Quartz.kCGSessionEventTap,
            Quartz.kCGHeadInsertEventTap,
            Quartz.kCGEventTapOptionDefault,
            mask,
            _tap_cb,
            None,
        )
        if tap is None:
            self._enabled = False
            self._registered = False
            self._last_error = "Quartz 事件监听创建失败（需授予辅助功能 / 输入监控权限）"
            self._ready.set()
            return

        source = Quartz.CFMachPortCreateRunLoopSource(None, tap, 0)
        rl = Quartz.CFRunLoopGetCurrent()
        self._mac_tap = tap
        self._mac_tap_cb = _tap_cb
        self._mac_runloop = rl
        Quartz.CFRunLoopAddSource(rl, source, Quartz.kCFRunLoopCommonModes)
        Quartz.CGEventTapEnable(tap, True)
        self._registered = True
        self._last_error = ""
        self._ready.set()
        try:
            Quartz.CFRunLoopRun()
        finally:
            try:
                Quartz.CGEventTapEnable(tap, False)
            except Exception:
                pass
            self._mac_tap = None
            self._mac_tap_cb = None
            self._mac_runloop = None
            self._registered = False
            self._backend = ""

    def _stop_macos_quartz(self):
        rl = self._mac_runloop
        if rl is not None:
            try:
                import Quartz  # type: ignore

                Quartz.CFRunLoopStop(rl)
            except Exception:
                pass
        if self._thread and self._thread.is_alive():
            self._thread.join(timeout=1.5)
        self._thread = None
        self._registered = False
        self._backend = ""

    def _loop(self):
        self._thread_id = int(kernel32.GetCurrentThreadId())
        ok = bool(
            user32.RegisterHotKey(
                None, HOTKEY_ID_SCREENSHOT, MOD_CONTROL | MOD_NOREPEAT, ord("1")
            )
        )
        self._registered = ok
        self._ready.set()
        if not ok:
            return

        msg = wintypes.MSG()
        try:
            while self._enabled:
                ret = user32.GetMessageW(ctypes.byref(msg), None, 0, 0)
                if ret <= 0:
                    break
                if msg.message == WM_HOTKEY and msg.wParam == HOTKEY_ID_SCREENSHOT:
                    try:
                        self.on_trigger()
                    except Exception:
                        pass
        finally:
            try:
                user32.UnregisterHotKey(None, HOTKEY_ID_SCREENSHOT)
            except Exception:
                pass
            self._registered = False


class _ChipBtn(tk.Label if tk is not None else object):
    """Cross-platform flat toolbar button built on tk.Label (fixes white Aqua NSButton on macOS)."""

    def __init__(
        self,
        parent,
        text: str,
        font,
        command: Optional[Callable[[], None]] = None,
        bg: str = "#0F172A",
        fg: str = "#E2E8F0",
        hover_bg: str = "#1E293B",
        hover_fg: str = "#FFFFFF",
        padx: int = 8,
        pady: int = 5,
    ):
        super().__init__(
            parent,
            text=text,
            font=font,
            bg=bg,
            fg=fg,
            padx=padx,
            pady=pady,
            bd=0,
            highlightthickness=0,
            cursor="hand2",
        )
        self._cmd = command
        self._bg = bg
        self._fg = fg
        self._hover_bg = hover_bg
        self._hover_fg = hover_fg
        self.bind("<Enter>", self._on_enter)
        self.bind("<Leave>", self._on_leave)
        self.bind("<ButtonRelease-1>", self._on_release)

    def set_style(
        self,
        bg: str,
        fg: str,
        hover_bg: Optional[str] = None,
        hover_fg: Optional[str] = None,
    ):
        self._bg = bg
        self._fg = fg
        if hover_bg is not None:
            self._hover_bg = hover_bg
        if hover_fg is not None:
            self._hover_fg = hover_fg
        super().configure(bg=bg, fg=fg)

    def _on_enter(self, _event=None):
        super().configure(bg=self._hover_bg, fg=self._hover_fg)

    def _on_leave(self, _event=None):
        super().configure(bg=self._bg, fg=self._fg)

    def _on_release(self, event):
        if self._cmd is None:
            return
        try:
            if 0 <= event.x <= self.winfo_width() and 0 <= event.y <= self.winfo_height():
                self._cmd()
        except Exception:
            self._cmd()


class ScreenshotOverlay:
    """
    Full-screen multi-monitor screenshot & annotation studio:
      - Auto window snapping on hover (DWM exact frame bounds) + freehand drag selection
      - 8-handle selection resize & move
      - Tools: Rectangle, Ellipse (Outline / Translucent Fill / Solid Fill),
               Arrow, Pencil, Step Number (1, 2, 3...), Mosaic brush, Text
      - Color palette + custom color picker, 4 size presets + mouse-wheel fine sizing
      - Unlimited Undo (Ctrl+Z) / Redo (Ctrl+Y), Save PNG (Ctrl+S), Copy & Sync (Enter / Double-click)
    """

    def __init__(
        self,
        parent: tk.Tk,
        on_complete: Callable[[Image.Image], None],
        on_close: Optional[Callable[[], None]] = None,
        on_ocr_text: Optional[Callable[[str], bool]] = None,
        icon_path: Optional[str] = None,
        on_before_show: Optional[Callable[[], None]] = None,
    ):
        self.parent = parent
        self.on_complete = on_complete
        self.on_close = on_close
        self.on_ocr_text = on_ocr_text
        self.icon_path = icon_path
        self.on_before_show = on_before_show
        self._long_session: Optional[LongScreenshotSession] = None

        # 1. Capture screen & window snap targets BEFORE showing overlay
        if sys.platform == "darwin":
            self._ui_font, self._mono_font = "PingFang SC", "Menlo"
        elif sys.platform == "win32":
            self._ui_font, self._mono_font = "Microsoft YaHei UI", "Consolas"
        else:
            self._ui_font, self._mono_font = "Sans", "Monospace"

        self.vx, self.vy, self.vw, self.vh = get_virtual_screen_rect(self.parent)
        self.snap_windows = enumerate_snappable_windows(self.vx, self.vy, self.vw, self.vh)
        self._has_window_snap = any(w.get("title") != "全屏" for w in self.snap_windows)
        if sys.platform == "darwin":
            # Keep full native Retina pixels (e.g. 3024x1964) for crisp final/saved/OCR output;
            # only downscale a separate display copy for the logical-point Tk overlay!
            self.hires_screen = grab_screen(target_size=None)
            self._scale_x = self.hires_screen.width / max(1, self.vw)
            self._scale_y = self.hires_screen.height / max(1, self.vh)
            self.raw_screen = (
                fast_downscale(self.hires_screen, (self.vw, self.vh))
                if self.hires_screen.size != (self.vw, self.vh)
                else self.hires_screen
            )
        else:
            self.raw_screen = ImageGrab.grab(all_screens=True).convert("RGB")
            if self.raw_screen.size != (self.vw, self.vh):
                self.raw_screen = self.raw_screen.resize((self.vw, self.vh), Image.Resampling.BILINEAR)
            self.hires_screen = self.raw_screen
            self._scale_x = 1.0
            self._scale_y = 1.0
        self.dark_screen = self.raw_screen.point(_DIM_LUT)
        self._drag_render_after_id: Optional[str] = None
        self._pending_drag_args: Optional[Tuple[bool, Optional[Tuple[int, int]]]] = None

        # Selection state: "hover" -> "selecting" -> "ready"
        self.phase = "hover"
        self.sel: Optional[Tuple[int, int, int, int]] = None
        self.hover_win_title = ""
        self._press_pt = (0, 0)
        self._drag_mode: Optional[str] = None  # "new" | "move" | "resize:NW" | "draw"
        self._orig_sel: Optional[Tuple[int, int, int, int]] = None

        # Annotation state
        self.current_tool: Optional[str] = None  # None | "rect" | "ellipse" | "arrow" | "pencil" | "step" | "mosaic" | "text"
        self.fill_mode: str = "none"  # "none" | "translucent" | "solid"
        self.stroke_size: int = 4
        self.stroke_color: str = PALETTE_COLORS[0]
        self.annotations: List[Dict[str, Any]] = []
        self.redo_stack: List[Dict[str, Any]] = []
        self._active_draft: Optional[Dict[str, Any]] = None
        self._preview_items: List[int] = []

        # Cached crop images for fast compositing
        self._base_crop: Optional[Image.Image] = None
        self._composited_crop: Optional[Image.Image] = None
        self._crop_photo: Optional[ImageTk.PhotoImage] = None
        self._text_entry_win: Optional[int] = None
        self._active_text_widget: Optional[tk.Entry] = None

        self._build_overlay_window()

    # ==================== Window & Canvas Setup ====================

    def _build_overlay_window(self):
        is_mac = sys.platform == "darwin"
        self.win = tk.Toplevel(self.parent)
        self.win.withdraw()
        self.win.overrideredirect(True)
        self.win.attributes("-topmost", True)
        if is_mac:
            # Keep the overlay fully transparent until the dimmed screenshot is painted, so macOS never
            # flashes an empty black / default-sized window before the first frame.
            try:
                self.win.attributes("-alpha", 0.0)
            except Exception:
                pass
        self.win.configure(bg="#000000", cursor="crosshair")

        self.canvas = tk.Canvas(
            self.win,
            width=self.vw,
            height=self.vh,
            highlightthickness=0,
            bd=0,
            bg="#000000",
            cursor="crosshair",
        )
        self.canvas.pack(fill="both", expand=True)

        self._dark_photo = ImageTk.PhotoImage(self.dark_screen)
        self.canvas.create_image(0, 0, image=self._dark_photo, anchor="nw", tags="bg_dark")
        self._crop_img_item = self.canvas.create_image(0, 0, anchor="nw", tags="sel_img")

        # Zero-copy drag viewport for macOS: upload the bright screen ONCE and shift coordinates
        # while dragging instead of calling PIL.crop() + ImageTk.PhotoImage() every 16ms!
        self._bright_photo: Optional[ImageTk.PhotoImage] = None
        self._bright_cv: Optional[tk.Canvas] = None
        self._bright_img_id: Optional[int] = None
        self._bright_ox = 0
        self._bright_oy = 0
        if is_mac:
            self._bright_photo = ImageTk.PhotoImage(self.raw_screen)
            self._bright_cv = tk.Canvas(
                self.canvas,
                width=1,
                height=1,
                highlightthickness=0,
                bd=0,
                bg="#000000",
                cursor="crosshair",
            )
            self._bright_img_id = self._bright_cv.create_image(
                0, 0, image=self._bright_photo, anchor="nw"
            )
            self._bright_cv.bind("<Motion>", lambda e: self._on_mouse_move(self._offset_event(e)))
            self._bright_cv.bind("<ButtonPress-1>", lambda e: self._on_left_down(self._offset_event(e)))
            self._bright_cv.bind("<B1-Motion>", lambda e: self._on_left_drag(self._offset_event(e)))
            self._bright_cv.bind("<ButtonRelease-1>", lambda e: self._on_left_up(self._offset_event(e)))
            self._bright_cv.bind("<Double-Button-1>", lambda e: self._on_double_click(self._offset_event(e)))
            self._bright_cv.bind("<ButtonPress-3>", lambda e: self._on_right_click(self._offset_event(e)))
            self._bright_cv.bind("<ButtonPress-2>", lambda e: self._on_right_click(self._offset_event(e)))

        # Position across entire virtual desktop (including negative multi-monitor coords!)
        if sys.platform != "win32":
            # Set final geometry BEFORE mapping so the window never appears at a default size and jumps.
            self._apply_tk_geometry_fallback()
        self.win.deiconify()
        self.win.update_idletasks()
        if sys.platform == "win32" and win32gui is not None:
            try:
                hwnd = int(self.win.winfo_id())
                # Walk up to true top-level HWND if Tkinter wraps frame
                parent_hwnd = win32gui.GetParent(hwnd)
                target_hwnd = parent_hwnd if parent_hwnd else hwnd
                win32gui.SetWindowPos(
                    target_hwnd,
                    win32con.HWND_TOPMOST,
                    self.vx,
                    self.vy,
                    self.vw,
                    self.vh,
                    win32con.SWP_SHOWWINDOW,
                )
            except Exception:
                self._apply_tk_geometry_fallback()
        elif sys.platform == "win32":
            self._apply_tk_geometry_fallback()

        self._build_toolbars()

        # Bind mouse & keyboard events
        self.canvas.bind("<Motion>", self._on_mouse_move)
        self.canvas.bind("<ButtonPress-1>", self._on_left_down)
        self.canvas.bind("<B1-Motion>", self._on_left_drag)
        self.canvas.bind("<ButtonRelease-1>", self._on_left_up)
        self.canvas.bind("<Double-Button-1>", self._on_double_click)
        self.canvas.bind("<ButtonPress-3>", self._on_right_click)
        if sys.platform == "darwin":
            self.canvas.bind("<ButtonPress-2>", self._on_right_click)
        self.win.bind("<MouseWheel>", self._on_mouse_wheel)

        self.win.bind("<Escape>", lambda _e: self.cancel())
        self.win.bind("<Return>", lambda _e: self._on_enter_key())
        self.win.bind("<Control-z>", lambda _e: self.undo())
        self.win.bind("<Control-Z>", lambda _e: self.undo())
        self.win.bind("<Control-y>", lambda _e: self.redo())
        self.win.bind("<Control-Y>", lambda _e: self.redo())
        self.win.bind("<Control-s>", lambda _e: self.save_as_file())
        self.win.bind("<Control-S>", lambda _e: self.save_as_file())
        if sys.platform == "darwin":
            self.win.bind("<Command-z>", lambda _e: self.undo())
            self.win.bind("<Command-Z>", lambda _e: self.redo())
            self.win.bind("<Command-y>", lambda _e: self.redo())
            self.win.bind("<Command-Y>", lambda _e: self.redo())
            self.win.bind("<Command-s>", lambda _e: self.save_as_file())
            self.win.bind("<Command-S>", lambda _e: self.save_as_file())

        self._initial_hover_snap()
        self.win.lift()
        if sys.platform == "darwin":
            # Screen is already captured: let the host tuck its main window away BEFORE app activation,
            # otherwise activateIgnoringOtherApps raises the LanBridge main window as well.
            if self.on_before_show is not None:
                try:
                    self.on_before_show()
                except Exception:
                    pass
            # Reveal only after the dimmed frame + hint are laid out, then take key focus.
            try:
                self.win.update_idletasks()
                self.win.attributes("-alpha", 1.0)
            except Exception:
                pass
            _activate_macos_app((self.vw, self.vh))
        self.win.focus_force()

    def _apply_tk_geometry_fallback(self):
        x_str = f"+{self.vx}" if self.vx >= 0 else f"+-{abs(self.vx)}"
        y_str = f"+{self.vy}" if self.vy >= 0 else f"+-{abs(self.vy)}"
        self.win.geometry(f"{self.vw}x{self.vh}{x_str}{y_str}")

    def _initial_hover_snap(self):
        try:
            px = self.win.winfo_pointerx() - self.vx
            py = self.win.winfo_pointery() - self.vy
            self._update_hover_snap(px, py)
        except Exception:
            pass

    # ==================== Floating Toolbars ====================

    def _build_toolbars(self):
        # Main floating dark toolbar
        self.toolbar = tk.Frame(
            self.canvas,
            bg="#0F172A",
            highlightbackground="#334155",
            highlightthickness=1,
            padx=6,
            pady=5,
        )
        self.tool_btns: Dict[str, _ChipBtn] = {}

        tool_defs = [
            ("rect", "□ 矩形"),
            ("ellipse", "○ 椭圆"),
            ("arrow", "↗ 箭头"),
            ("pencil", "✎ 铅笔"),
            ("step", "① 序号"),
            ("mosaic", "▦ 马赛克"),
            ("text", "T 文字"),
        ]
        for tid, label in tool_defs:
            b = _ChipBtn(
                self.toolbar,
                text=label,
                font=(self._ui_font, 10 if sys.platform == "darwin" else 9, "bold"),
                bg="#0F172A",
                fg="#E2E8F0",
                hover_bg="#1E293B",
                hover_fg="#FFFFFF",
                padx=8,
                pady=5,
                command=lambda t=tid: self.select_tool(t),
            )
            b.pack(side="left", padx=2)
            self.tool_btns[tid] = b

        self._add_tb_divider(self.toolbar)

        self.undo_btn = self._make_action_btn(self.toolbar, "↶ 撤销", self.undo)
        self.redo_btn = self._make_action_btn(self.toolbar, "↷ 重做", self.redo)

        self._add_tb_divider(self.toolbar)

        self.long_shot_btn = self._make_feature_btn(
            self.toolbar, "↕ 长截图", self.start_long_screenshot
        )
        self.ocr_btn = self._make_feature_btn(
            self.toolbar, "OCR 识别", self.start_ocr
        )

        self._add_tb_divider(self.toolbar)

        self._make_action_btn(self.toolbar, "另存为", self.save_as_file)
        self._make_action_btn(self.toolbar, "✕ 取消", self.cancel, fg="#FCA5A5")

        finish_btn = _ChipBtn(
            self.toolbar,
            text="✓ 完成",
            font=(self._ui_font, 10 if sys.platform == "darwin" else 9, "bold"),
            bg="#2563EB",
            fg="#FFFFFF",
            hover_bg="#1D4ED8",
            hover_fg="#FFFFFF",
            padx=12,
            pady=5,
            command=self.finish,
        )
        finish_btn.pack(side="left", padx=(4, 2))

        # Secondary Property Sub-bar (Fill mode + Size presets + Color swatches)
        self.propbar = tk.Frame(
            self.canvas,
            bg="#1E293B",
            highlightbackground="#334155",
            highlightthickness=1,
            padx=8,
            pady=5,
        )

        # Fill mode group (shown for rect / ellipse)
        self.fill_frame = tk.Frame(self.propbar, bg="#1E293B")
        self.fill_btns: Dict[str, _ChipBtn] = {}
        for fmode, flabel in [("none", "无填充"), ("translucent", "半透填充"), ("solid", "实心填充")]:
            fb = _ChipBtn(
                self.fill_frame,
                text=flabel,
                font=(self._ui_font, 9 if sys.platform == "darwin" else 8, "bold"),
                bg="#1E293B",
                fg="#CBD5E1",
                hover_bg="#334155",
                hover_fg="#FFFFFF",
                padx=7,
                pady=3,
                command=lambda m=fmode: self.set_fill_mode(m),
            )
            fb.pack(side="left", padx=1)
            self.fill_btns[fmode] = fb

        # Size presets group
        self.size_frame = tk.Frame(self.propbar, bg="#1E293B")
        self.size_btns: Dict[int, _ChipBtn] = {}
        for slabel, sval in SIZE_PRESETS:
            sb = _ChipBtn(
                self.size_frame,
                text=slabel,
                font=(self._ui_font, 9 if sys.platform == "darwin" else 8, "bold"),
                bg="#1E293B",
                fg="#CBD5E1",
                hover_bg="#334155",
                hover_fg="#FFFFFF",
                padx=6,
                pady=3,
                command=lambda v=sval: self.set_stroke_size(v),
            )
            sb.pack(side="left", padx=1)
            self.size_btns[sval] = sb

        self.size_val_label = tk.Label(
            self.size_frame,
            text="4px",
            font=(self._mono_font, 9, "bold"),
            bg="#1E293B",
            fg="#94A3B8",
            padx=4,
        )
        self.size_val_label.pack(side="left")
        self.size_frame.pack(side="left", padx=(0, 8))

        # Color swatches group
        self.color_frame = tk.Frame(self.propbar, bg="#1E293B")
        self.color_btns: Dict[str, tk.Canvas] = {}
        for hex_c in PALETTE_COLORS:
            sw = tk.Canvas(
                self.color_frame,
                width=20,
                height=20,
                bg="#1E293B",
                highlightthickness=0,
                cursor="hand2",
            )
            sw.pack(side="left", padx=2)
            sw.bind("<Button-1>", lambda _e, c=hex_c: self.set_stroke_color(c))
            self.color_btns[hex_c] = sw

        custom_c_btn = _ChipBtn(
            self.color_frame,
            text="彩",
            font=(self._ui_font, 9 if sys.platform == "darwin" else 8, "bold"),
            bg="#334155",
            fg="#F8FAFC",
            hover_bg="#475569",
            hover_fg="#FFFFFF",
            padx=5,
            pady=2,
            command=self._pick_custom_color,
        )
        custom_c_btn.pack(side="left", padx=(4, 0))
        self.color_frame.pack(side="left")

        self._tb_win_id: Optional[int] = None
        self._pb_win_id: Optional[int] = None
        self._refresh_propbar_styles()

    def _add_tb_divider(self, parent: tk.Frame):
        tk.Frame(parent, width=1, height=20, bg="#334155").pack(side="left", padx=5, pady=3)

    def _make_action_btn(self, parent: tk.Frame, text: str, cmd: Callable, fg: str = "#E2E8F0") -> _ChipBtn:
        b = _ChipBtn(
            parent,
            text=text,
            font=(self._ui_font, 10 if sys.platform == "darwin" else 9),
            bg="#0F172A",
            fg=fg,
            hover_bg="#1E293B",
            hover_fg="#FFFFFF",
            padx=7,
            pady=5,
            command=cmd,
        )
        b.pack(side="left", padx=1)
        return b

    def _make_feature_btn(self, parent: tk.Frame, text: str, cmd: Callable) -> _ChipBtn:
        b = _ChipBtn(
            parent,
            text=text,
            font=(self._ui_font, 10 if sys.platform == "darwin" else 9, "bold"),
            bg="#1E293B",
            fg="#93C5FD",
            hover_bg="#334155",
            hover_fg="#FFFFFF",
            padx=9,
            pady=5,
            command=cmd,
        )
        b.pack(side="left", padx=2)
        return b

    def select_tool(self, tool_id: str):
        self._commit_pending_text()
        if self.current_tool == tool_id:
            # Toggle off back to selection move/resize mode
            self.current_tool = None
        else:
            self.current_tool = tool_id
        self._refresh_toolbar_styles()
        self._position_toolbars()

    def set_fill_mode(self, mode: str):
        self.fill_mode = mode
        self._refresh_propbar_styles()

    def set_stroke_size(self, val: int):
        self.stroke_size = max(1, min(40, int(val)))
        self._refresh_propbar_styles()

    def set_stroke_color(self, hex_color: str):
        self.stroke_color = hex_color
        self._refresh_propbar_styles()

    def _pick_custom_color(self):
        self.win.attributes("-topmost", False)
        try:
            rgb, hex_c = colorchooser.askcolor(
                color=self.stroke_color, parent=self.win, title="选择标注颜色"
            )
            if hex_c:
                self.set_stroke_color(hex_c)
        finally:
            if self.win.winfo_exists():
                self.win.attributes("-topmost", True)
                self.win.focus_force()

    def _refresh_toolbar_styles(self):
        for tid, btn in self.tool_btns.items():
            if tid == self.current_tool:
                btn.set_style("#2563EB", "#FFFFFF", "#1D4ED8", "#FFFFFF")
            else:
                btn.set_style("#0F172A", "#E2E8F0", "#1E293B", "#FFFFFF")

    def _refresh_propbar_styles(self):
        for fmode, fb in self.fill_btns.items():
            if fmode == self.fill_mode:
                fb.set_style("#2563EB", "#FFFFFF", "#1D4ED8", "#FFFFFF")
            else:
                fb.set_style("#1E293B", "#CBD5E1", "#334155", "#FFFFFF")

        for sval, sb in self.size_btns.items():
            if sval == self.stroke_size:
                sb.set_style("#2563EB", "#FFFFFF", "#1D4ED8", "#FFFFFF")
            else:
                sb.set_style("#1E293B", "#CBD5E1", "#334155", "#FFFFFF")
        self.size_val_label.configure(text=f"{self.stroke_size}px")

        for hex_c, sw in self.color_btns.items():
            sw.delete("all")
            is_sel = hex_c.lower() == self.stroke_color.lower()
            if is_sel:
                sw.create_oval(1, 1, 19, 19, outline="#FFFFFF", width=2)
                sw.create_oval(4, 4, 16, 16, fill=hex_c, outline="#0F172A")
            else:
                sw.create_oval(3, 3, 17, 17, fill=hex_c, outline="#475569")

    def _hide_toolbars(self):
        if self._tb_win_id is not None:
            self.canvas.delete(self._tb_win_id)
            self._tb_win_id = None
        if self._pb_win_id is not None:
            self.canvas.delete(self._pb_win_id)
            self._pb_win_id = None

    def _position_toolbars(self):
        self._hide_toolbars()
        if self.phase != "ready" or not self.sel:
            return

        x1, y1, x2, y2 = self.sel
        self.toolbar.update_idletasks()
        tb_w = max(560, self.toolbar.winfo_reqwidth())
        tb_h = max(38, self.toolbar.winfo_reqheight())

        # Show/hide fill mode buttons depending on whether rect/ellipse is active
        if self.current_tool in ("rect", "ellipse"):
            self.fill_frame.pack(side="left", padx=(0, 10), before=self.size_frame)
        else:
            self.fill_frame.pack_forget()

        show_prop = self.current_tool is not None
        pb_h = 0
        pb_w = 0
        if show_prop:
            self.propbar.update_idletasks()
            pb_w = max(360, self.propbar.winfo_reqwidth())
            pb_h = max(34, self.propbar.winfo_reqheight())

        total_need_h = tb_h + (pb_h + 6 if show_prop else 0) + 12

        # Keep toolbar horizontally aligned to right edge of selection, clamped within virtual screen
        tx = min(max(8, x2 - tb_w), self.vw - tb_w - 8)

        # Prefer placing below selection; flip above if near bottom; place inside bottom if fullscreen
        if y2 + total_need_h <= self.vh - 6:
            ty = y2 + 8
            py = ty + tb_h + 4
        elif y1 - total_need_h >= 6:
            if show_prop:
                py = y1 - pb_h - 8
                ty = py - tb_h - 4
            else:
                ty = y1 - tb_h - 8
                py = ty
        else:
            ty = max(8, y2 - total_need_h - 4)
            py = ty + tb_h + 4

        self._tb_win_id = self.canvas.create_window(tx, ty, window=self.toolbar, anchor="nw", tags="ui_tb")
        if show_prop:
            px = min(max(8, x2 - pb_w), self.vw - pb_w - 8)
            self._pb_win_id = self.canvas.create_window(px, py, window=self.propbar, anchor="nw", tags="ui_pb")

    # ==================== Selection & Window Snapping ====================

    def _find_snap_window(self, cx: int, cy: int) -> Tuple[Tuple[int, int, int, int], str]:
        for w in self.snap_windows:
            x1, y1, x2, y2 = w["rect"]
            if x1 <= cx <= x2 and y1 <= cy <= y2:
                return (x1, y1, x2, y2), w["title"]
        return (0, 0, self.vw, self.vh), "全屏"

    def _draw_idle_hint(self):
        self.canvas.delete("sel_hint")
        txt = (
            "移到窗口自动吸附  ·  按住拖拽框选  ·  Esc 取消"
            if getattr(self, "_has_window_snap", False)
            else "按住拖拽框选截图区域  ·  Esc 取消"
        )
        cx = self.vw // 2
        cy = 34
        tid = self.canvas.create_text(
            cx,
            cy,
            text=txt,
            fill="#F8FAFC",
            font=(self._ui_font, 11 if sys.platform == "darwin" else 10, "bold"),
            tags="sel_hint",
        )
        bbox = self.canvas.bbox(tid)
        if bbox:
            bg_id = self.canvas.create_rectangle(
                bbox[0] - 14,
                bbox[1] - 7,
                bbox[2] + 14,
                bbox[3] + 7,
                fill="#0F172A",
                outline="#334155",
                width=1,
                tags="sel_hint",
            )
            self.canvas.tag_lower(bg_id, tid)

    def _schedule_drag_render(self, is_hover: bool = False, cursor_pt: Optional[Tuple[int, int]] = None):
        """Coalesce rapid 120Hz trackpad/mouse events to ~60 FPS so macOS dragging stays smooth."""
        self._pending_drag_args = (is_hover, cursor_pt)
        if self._drag_render_after_id is not None:
            return
        try:
            self._drag_render_after_id = self.win.after(16, self._flush_drag_render)
        except Exception:
            self._flush_drag_render()

    def _flush_drag_render(self):
        self._drag_render_after_id = None
        args = self._pending_drag_args
        self._pending_drag_args = None
        if args is None or not self.win.winfo_exists():
            return
        self._render_selection_box(is_hover=args[0], cursor_pt=args[1])

    def _cancel_pending_render(self):
        aid = self._drag_render_after_id
        self._drag_render_after_id = None
        self._pending_drag_args = None
        if aid is not None:
            try:
                self.win.after_cancel(aid)
            except Exception:
                pass

    def _update_hover_snap(self, cx: int, cy: int):
        # On platforms without per-window snap (or Linux), keep the whole screen crisply dimmed
        # instead of highlighting the entire monitor bright white!
        if not self._has_window_snap:
            self.sel = None
            self.hover_win_title = ""
            self.canvas.delete("sel_chrome")
            self.canvas.delete("magnifier")
            self._draw_idle_hint()
            return
        rect, title = self._find_snap_window(cx, cy)
        # On macOS, hovering over empty desktop stays dimmed instead of flashing the entire screen bright white.
        if sys.platform == "darwin" and title == "全屏":
            if self.sel is not None or self.hover_win_title:
                self.sel = None
                self.hover_win_title = ""
                self._hide_bright_viewport()
                self.canvas.delete("sel_chrome")
                self.canvas.delete("magnifier")
                self._draw_idle_hint()
            return
        if rect == self.sel and title == self.hover_win_title:
            return
        self.sel = rect
        self.hover_win_title = title
        self._schedule_drag_render(is_hover=True, cursor_pt=(cx, cy))

    def _hit_test_handle(self, cx: int, cy: int) -> Optional[str]:
        if not self.sel:
            return None
        x1, y1, x2, y2 = self.sel
        mx, my = (x1 + x2) // 2, (y1 + y2) // 2
        handles = {
            "NW": (x1, y1),
            "N": (mx, y1),
            "NE": (x2, y1),
            "E": (x2, my),
            "SE": (x2, y2),
            "S": (mx, y2),
            "SW": (x1, y2),
            "W": (x1, my),
        }
        for name, (hx, hy) in handles.items():
            if abs(cx - hx) <= 7 and abs(cy - hy) <= 7:
                return name
        return None

    def _point_in_sel(self, cx: int, cy: int) -> bool:
        if not self.sel:
            return False
        x1, y1, x2, y2 = self.sel
        return x1 <= cx <= x2 and y1 <= cy <= y2

    def _offset_event(self, event):
        class _Ev:
            pass
        ev = _Ev()
        ev.x = event.x + self._bright_ox
        ev.y = event.y + self._bright_oy
        return ev

    def _hide_bright_viewport(self):
        bcv = getattr(self, "_bright_cv", None)
        if bcv is not None:
            try:
                bcv.delete("bright_chrome")
                bcv.place_forget()
            except Exception:
                pass

    def _render_selection_box(self, is_hover: bool = False, cursor_pt: Optional[Tuple[int, int]] = None):
        self.canvas.delete("sel_chrome")
        self.canvas.delete("magnifier")
        self.canvas.delete("sel_hint")
        if not self.sel:
            self._hide_bright_viewport()
            return

        x1, y1, x2, y2 = self.sel
        w, h = max(1, x2 - x1), max(1, y2 - y1)

        # Fast zero-copy viewport on macOS while dragging/moving/resizing (0 crop, 0 texture upload!).
        use_fast_viewport = (
            getattr(self, "_bright_cv", None) is not None
            and (is_hover or self.phase == "selecting" or self._drag_mode in ("move",) or (self._drag_mode or "").startswith("resize:"))
        )
        if use_fast_viewport:
            self.canvas.itemconfigure(self._crop_img_item, image="")
            self._bright_ox = x1
            self._bright_oy = y1
            self._bright_cv.coords(self._bright_img_id, -x1, -y1)
            self._bright_cv.place(x=x1, y=y1, width=w, height=h)
        elif is_hover or self.phase == "selecting" or self._base_crop is None:
            self._hide_bright_viewport()
            crop = self.raw_screen.crop((x1, y1, x2, y2))
            self._crop_photo = ImageTk.PhotoImage(crop)
            self.canvas.coords(self._crop_img_item, x1, y1)
            self.canvas.itemconfigure(self._crop_img_item, image=self._crop_photo)
        else:
            self._hide_bright_viewport()
            if self._composited_crop is None:
                self._rebake_annotations()
            disp = self._composited_crop
            if disp.size != (w, h):
                disp = fast_downscale(disp.convert("RGB"), (w, h))
            self._crop_photo = ImageTk.PhotoImage(disp)
            self.canvas.coords(self._crop_img_item, x1, y1)
            self.canvas.itemconfigure(self._crop_img_item, image=self._crop_photo)

        border_color = "#3B82F6" if is_hover else "#2563EB"
        border_w = 3 if is_hover else 2
        if use_fast_viewport:
            # Draw inner crisp border on _bright_cv so edge-touching/maximized windows show all 4 sides cleanly.
            self._bright_cv.delete("bright_chrome")
            self._bright_cv.create_rectangle(
                1, 1, max(2, w - 2), max(2, h - 2),
                outline=border_color, width=2, tags="bright_chrome",
            )
            self.canvas.create_rectangle(
                x1 - 1, y1 - 1, x2 + 1, y2 + 1, outline=border_color, width=border_w, tags="sel_chrome"
            )
        else:
            self.canvas.create_rectangle(
                x1, y1, x2, y2, outline=border_color, width=border_w, tags="sel_chrome"
            )

        # Dimension & Window Title Badge (show true output pixels on Retina displays)
        sx = float(getattr(self, "_scale_x", 1.0))
        sy = float(getattr(self, "_scale_y", 1.0))
        disp_w = int(round(w * sx))
        disp_h = int(round(h * sy))
        label_txt = f"{disp_w} × {disp_h}"
        if is_hover and self.hover_win_title:
            short_t = self.hover_win_title[:24]
            label_txt = f"{short_t}  ·  {disp_w} × {disp_h}"
        elif self.phase == "ready" and not self.annotations and self.current_tool is None:
            label_txt = f"{disp_w} × {disp_h}  (双击或按 Enter 完成，选下方工具标注)"

        by = y1 - 28 if y1 >= 34 else y1 + 8
        bx = max(6, x1)
        badge_font = (self._ui_font, 10 if sys.platform == "darwin" else 9, "bold")
        if use_fast_viewport:
            # Estimate CJK-aware width so Chinese window titles never overflow the badge box.
            est_w = max(72, sum(14 if ord(ch) > 127 else 8 for ch in label_txt) + 20)
            if y1 < 34:
                # Inside _bright_cv so the child widget never occludes the badge on maximized windows!
                self._bright_cv.create_rectangle(
                    8, 8, 8 + est_w, 30,
                    fill="#0F172A", outline="#334155", tags="bright_chrome",
                )
                self._bright_cv.create_text(
                    16, 19, text=label_txt, fill="#F8FAFC",
                    font=badge_font, anchor="w", tags="bright_chrome",
                )
            else:
                self.canvas.create_rectangle(
                    bx, by, bx + est_w, by + 22,
                    fill="#0F172A", outline="#334155", tags="sel_chrome",
                )
                self.canvas.create_text(
                    bx + 8, by + 11, text=label_txt, fill="#F8FAFC",
                    font=badge_font, anchor="w", tags="sel_chrome",
                )
        else:
            tid = self.canvas.create_text(
                bx + 10,
                by + 11,
                text=label_txt,
                fill="#F8FAFC",
                font=badge_font,
                anchor="w",
                tags="sel_chrome",
            )
            bbox = self.canvas.bbox(tid)
            if bbox:
                bg_id = self.canvas.create_rectangle(
                    bbox[0] - 8,
                    bbox[1] - 4,
                    bbox[2] + 8,
                    bbox[3] + 4,
                    fill="#0F172A",
                    outline="#334155",
                    tags="sel_chrome",
                )
                self.canvas.tag_lower(bg_id, tid)

        # Draw 8 resize handles when selection is locked and no annotations baked yet (or when current_tool is None)
        if self.phase == "ready" and not self.annotations:
            mx, my = (x1 + x2) // 2, (y1 + y2) // 2
            for hx, hy in [(x1, y1), (mx, y1), (x2, y1), (x2, my), (x2, y2), (mx, y2), (x1, y2), (x1, my)]:
                self.canvas.create_rectangle(
                    hx - 4,
                    hy - 4,
                    hx + 4,
                    hy + 4,
                    fill="#FFFFFF",
                    outline="#2563EB",
                    width=2,
                    tags="sel_chrome",
                )

        # Magnifier loupe while selecting (skip on macOS fast viewport where _bright_cv sits on top anyway)
        if cursor_pt and self.phase in ("hover", "selecting") and not (
            sys.platform == "darwin" and (self.phase == "selecting" or use_fast_viewport)
        ):
            self._draw_magnifier(cursor_pt[0], cursor_pt[1])

    def _draw_magnifier(self, cx: int, cy: int):
        radius = 15
        zoom = 4
        box_w = radius * 2 * zoom
        sx1 = max(0, min(self.vw - radius * 2, cx - radius))
        sy1 = max(0, min(self.vh - radius * 2, cy - radius))
        patch = self.raw_screen.crop((sx1, sy1, sx1 + radius * 2, sy1 + radius * 2))
        zoomed = patch.resize((box_w, box_w), Image.Resampling.NEAREST)
        self._mag_photo = ImageTk.PhotoImage(zoomed)

        lx = cx + 22 if cx + box_w + 34 < self.vw else cx - box_w - 22
        ly = cy + 22 if cy + box_w + 58 < self.vh else cy - box_w - 48

        self.canvas.create_rectangle(
            lx - 2, ly - 2, lx + box_w + 2, ly + box_w + 28,
            fill="#0F172A", outline="#475569", width=1, tags="magnifier"
        )
        self.canvas.create_image(lx, ly, image=self._mag_photo, anchor="nw", tags="magnifier")
        # Crosshair inside magnifier
        mid_x, mid_y = lx + box_w // 2, ly + box_w // 2
        self.canvas.create_line(lx, mid_y, lx + box_w, mid_y, fill="#3B82F6", width=1, tags="magnifier")
        self.canvas.create_line(mid_x, ly, mid_x, ly + box_w, fill="#3B82F6", width=1, tags="magnifier")

        px_clamped = max(0, min(self.vw - 1, cx))
        py_clamped = max(0, min(self.vh - 1, cy))
        px_val = self.raw_screen.getpixel((px_clamped, py_clamped))
        r, g, b = px_val[0], px_val[1], px_val[2]
        hex_str = f"#{r:02X}{g:02X}{b:02X}  ({px_clamped}, {py_clamped})"
        self.canvas.create_text(
            lx + box_w // 2, ly + box_w + 13,
            text=hex_str, fill="#E2E8F0", font=(self._mono_font, 8, "bold"), tags="magnifier"
        )

    def _crop_hires(self, x1: int, y1: int, x2: int, y2: int) -> Image.Image:
        """Crop the full native-resolution screen buffer (2x Retina on macOS) for crisp exports."""
        src = getattr(self, "hires_screen", self.raw_screen)
        sx = float(getattr(self, "_scale_x", 1.0))
        sy = float(getattr(self, "_scale_y", 1.0))
        if abs(sx - 1.0) < 0.01 and abs(sy - 1.0) < 0.01:
            return src.crop((x1, y1, x2, y2))
        hx1 = max(0, min(src.width - 1, int(round(x1 * sx))))
        hy1 = max(0, min(src.height - 1, int(round(y1 * sy))))
        hx2 = max(hx1 + 1, min(src.width, int(round(x2 * sx))))
        hy2 = max(hy1 + 1, min(src.height, int(round(y2 * sy))))
        return src.crop((hx1, hy1, hx2, hy2))

    def _lock_selection(self):
        self._cancel_pending_render()
        self._hide_bright_viewport()
        if not self.sel:
            return
        x1, y1, x2, y2 = self.sel
        if (x2 - x1) < 6 or (y2 - y1) < 6:
            return
        self.phase = "ready"
        self._base_crop = self._crop_hires(x1, y1, x2, y2).convert("RGBA")
        self._composited_crop = self._base_crop.copy()
        self._render_selection_box(is_hover=False)
        self._position_toolbars()

    # ==================== Mouse & Keyboard Handlers ====================

    def _on_mouse_move(self, event):
        cx, cy = event.x, event.y
        if self.phase == "hover":
            self._update_hover_snap(cx, cy)
            return

        if self.phase == "ready":
            if not self.annotations:
                h = self._hit_test_handle(cx, cy)
                if h in ("NW", "SE"):
                    self.canvas.configure(cursor="size_nw_se")
                    return
                if h in ("NE", "SW"):
                    self.canvas.configure(cursor="size_ne_sw")
                    return
                if h in ("N", "S"):
                    self.canvas.configure(cursor="size_ns")
                    return
                if h in ("E", "W"):
                    self.canvas.configure(cursor="size_we")
                    return
            if self._point_in_sel(cx, cy):
                if self.current_tool is None:
                    self.canvas.configure(cursor="fleur" if not self.annotations else "arrow")
                elif self.current_tool == "text":
                    self.canvas.configure(cursor="xterm")
                else:
                    self.canvas.configure(cursor="crosshair")
            else:
                self.canvas.configure(cursor="arrow")

    def _on_left_down(self, event):
        cx, cy = event.x, event.y
        self._commit_pending_text()
        self._press_pt = (cx, cy)

        if self.phase == "hover":
            self.phase = "selecting"
            self._drag_mode = "new"
            self._orig_sel = self.sel  # Remember snapped window in case user just clicks without dragging!
            return

        if self.phase == "ready" and self.sel:
            # 1. Check resize handle if no annotations locked the crop yet
            if not self.annotations:
                handle = self._hit_test_handle(cx, cy)
                if handle:
                    self._drag_mode = f"resize:{handle}"
                    self._orig_sel = self.sel
                    self._hide_toolbars()
                    return

            # 2. Inside selection: either draw with current_tool OR move selection
            if self._point_in_sel(cx, cy):
                if self.current_tool is None:
                    if not self.annotations:
                        self._drag_mode = "move"
                        self._orig_sel = self.sel
                        self._hide_toolbars()
                    return

                self._start_annotation_at(cx, cy)
                return

            # 3. Clicked outside selection when no annotations yet -> start a brand-new selection
            if not self.annotations and self.current_tool is None:
                self._hide_toolbars()
                self.phase = "selecting"
                self._drag_mode = "new"
                self._orig_sel = None
                self.sel = (cx, cy, cx + 1, cy + 1)

    def _on_left_drag(self, event):
        cx = max(0, min(self.vw, event.x))
        cy = max(0, min(self.vh, event.y))
        px, py = self._press_pt

        if self._drag_mode == "new":
            if math.hypot(cx - px, cy - py) < 4 and self._orig_sel is not None:
                return
            self._orig_sel = None  # User is genuinely dragging a custom box
            x1, x2 = sorted((px, cx))
            y1, y2 = sorted((py, cy))
            self.sel = (x1, y1, max(x1 + 1, x2), max(y1 + 1, y2))
            self._schedule_drag_render(is_hover=False, cursor_pt=(cx, cy))
            return

        if self._drag_mode == "move" and self._orig_sel:
            ox1, oy1, ox2, oy2 = self._orig_sel
            w, h = ox2 - ox1, oy2 - oy1
            nx1 = max(0, min(self.vw - w, ox1 + (cx - px)))
            ny1 = max(0, min(self.vh - h, oy1 + (cy - py)))
            self.sel = (nx1, ny1, nx1 + w, ny1 + h)
            self._base_crop = None
            self._schedule_drag_render(is_hover=False)
            return

        if self._drag_mode and self._drag_mode.startswith("resize:") and self._orig_sel:
            handle = self._drag_mode.split(":", 1)[1]
            x1, y1, x2, y2 = self._orig_sel
            if "W" in handle:
                x1 = cx
            if "E" in handle:
                x2 = cx
            if "N" in handle:
                y1 = cy
            if "S" in handle:
                y2 = cy
            rx1, rx2 = sorted((x1, x2))
            ry1, ry2 = sorted((y1, y2))
            self.sel = (rx1, ry1, max(rx1 + 6, rx2), max(ry1 + 6, ry2))
            self._base_crop = None
            self._schedule_drag_render(is_hover=False)
            return

        if self._drag_mode == "draw" and self._active_draft is not None:
            self._update_annotation_drag(cx, cy)

    def _on_left_up(self, _event):
        if self._drag_mode == "new":
            # If user single-clicked without dragging, snap to the hovered window!
            if self._orig_sel is not None:
                self.sel = self._orig_sel
            self._drag_mode = None
            self._lock_selection()
            return

        if self._drag_mode in ("move",) or (self._drag_mode and self._drag_mode.startswith("resize:")):
            self._drag_mode = None
            self._lock_selection()
            return

        if self._drag_mode == "draw":
            self._drag_mode = None
            self._finish_annotation_drag()

    def _on_double_click(self, event):
        if self.phase == "ready" and self.current_tool not in ("step", "text"):
            if self._point_in_sel(event.x, event.y):
                self.finish()

    def _on_right_click(self, _event):
        self._commit_pending_text()
        # Right-click behaves like Snipaste: if selection locked without annotations, go back to hover; else cancel
        if self.phase == "ready" and not self.annotations and self.current_tool is None:
            self._hide_toolbars()
            self.phase = "hover"
            self._base_crop = None
            self._composited_crop = None
            self._initial_hover_snap()
        else:
            self.cancel()

    def _on_mouse_wheel(self, event):
        if self.current_tool is None:
            return
        delta = 1 if event.delta > 0 else -1
        self.set_stroke_size(self.stroke_size + delta)

    def _on_enter_key(self):
        if self._active_text_widget is not None:
            self._commit_pending_text()
            return
        if self.phase == "ready":
            self.finish()

    # ==================== Annotation Drawing & High-DPI Baking ====================

    def _next_step_number(self) -> int:
        existing = [a.get("num", 0) for a in self.annotations if a.get("type") == "step"]
        return (max(existing) + 1) if existing else 1

    def _start_annotation_at(self, cx: int, cy: int):
        if not self.sel:
            return
        sx1, sy1, sx2, sy2 = self.sel
        lx = max(0, min(sx2 - sx1, cx - sx1))
        ly = max(0, min(sy2 - sy1, cy - sy1))

        tool = self.current_tool
        if tool == "step":
            ann = {
                "type": "step",
                "pt": (lx, ly),
                "num": self._next_step_number(),
                "color": self.stroke_color,
                "size": self.stroke_size,
            }
            self.annotations.append(ann)
            self.redo_stack.clear()
            self._rebake_annotations()
            self._render_selection_box(is_hover=False)
            return

        if tool == "text":
            self._spawn_text_input(cx, cy, lx, ly)
            return

        self._drag_mode = "draw"
        if tool in ("rect", "ellipse", "arrow"):
            self._active_draft = {
                "type": tool,
                "p1": (lx, ly),
                "p2": (lx, ly),
                "color": self.stroke_color,
                "size": self.stroke_size,
                "fill_mode": self.fill_mode,
            }
        elif tool in ("pencil", "mosaic"):
            self._active_draft = {
                "type": tool,
                "points": [(lx, ly)],
                "color": self.stroke_color,
                "size": self.stroke_size,
            }

    def _update_annotation_drag(self, cx: int, cy: int):
        if not self.sel or not self._active_draft:
            return
        sx1, sy1, sx2, sy2 = self.sel
        lx = max(0, min(sx2 - sx1, cx - sx1))
        ly = max(0, min(sy2 - sy1, cy - sy1))

        t = self._active_draft["type"]
        if t in ("rect", "ellipse", "arrow"):
            self._active_draft["p2"] = (lx, ly)
            self._draw_live_vector_preview()
        elif t == "pencil":
            pts = self._active_draft["points"]
            if math.hypot(lx - pts[-1][0], ly - pts[-1][1]) >= 2:
                pts.append((lx, ly))
                self._draw_live_vector_preview()
        elif t == "mosaic":
            pts = self._active_draft["points"]
            if math.hypot(lx - pts[-1][0], ly - pts[-1][1]) >= 4:
                pts.append((lx, ly))
                # Live mosaic preview indicator stroke
                self._draw_live_vector_preview()

    def _clear_live_preview(self):
        for iid in self._preview_items:
            self.canvas.delete(iid)
        self._preview_items.clear()

    def _draw_live_vector_preview(self):
        self._clear_live_preview()
        if not self.sel or not self._active_draft:
            return
        sx1, sy1, _, _ = self.sel
        d = self._active_draft
        t = d["type"]
        c = d["color"]
        w = max(1, d["size"])

        if t in ("rect", "ellipse"):
            x1 = sx1 + min(d["p1"][0], d["p2"][0])
            y1 = sy1 + min(d["p1"][1], d["p2"][1])
            x2 = sx1 + max(d["p1"][0], d["p2"][0])
            y2 = sy1 + max(d["p1"][1], d["p2"][1])
            fill_arg = c if d.get("fill_mode") == "solid" else ""
            stipple = "gray25" if d.get("fill_mode") == "translucent" else ""
            if d.get("fill_mode") == "translucent":
                fill_arg = c
            fn = self.canvas.create_rectangle if t == "rect" else self.canvas.create_oval
            iid = fn(x1, y1, x2, y2, outline=c, width=w, fill=fill_arg, stipple=stipple)
            self._preview_items.append(iid)

        elif t == "arrow":
            x1, y1 = sx1 + d["p1"][0], sy1 + d["p1"][1]
            x2, y2 = sx1 + d["p2"][0], sy1 + d["p2"][1]
            iid = self.canvas.create_line(
                x1, y1, x2, y2,
                fill=c,
                width=w,
                arrow=tk.LAST,
                arrowshape=(max(12, w * 3.5), max(15, w * 4.2), max(5, w * 1.6)),
                capstyle=tk.ROUND,
            )
            self._preview_items.append(iid)

        elif t == "pencil":
            pts = d["points"]
            if len(pts) >= 2:
                flat = []
                for px, py in pts:
                    flat.extend((sx1 + px, sy1 + py))
                iid = self.canvas.create_line(
                    *flat, fill=c, width=w, capstyle=tk.ROUND, joinstyle=tk.ROUND, smooth=True
                )
                self._preview_items.append(iid)

        elif t == "mosaic":
            pts = d["points"]
            brush_w = max(14, w * 5)
            if len(pts) >= 2:
                flat = []
                for px, py in pts:
                    flat.extend((sx1 + px, sy1 + py))
                iid = self.canvas.create_line(
                    *flat,
                    fill="#94A3B8",
                    width=brush_w,
                    capstyle=tk.ROUND,
                    joinstyle=tk.ROUND,
                    stipple="gray50",
                )
                self._preview_items.append(iid)

    def _finish_annotation_drag(self):
        self._clear_live_preview()
        d = self._active_draft
        self._active_draft = None
        if not d:
            return

        t = d["type"]
        if t in ("rect", "ellipse", "arrow"):
            if math.hypot(d["p2"][0] - d["p1"][0], d["p2"][1] - d["p1"][1]) < 3:
                return
        elif t in ("pencil", "mosaic"):
            if len(d["points"]) == 1:
                px, py = d["points"][0]
                d["points"].append((px + 1, py + 1))

        self.annotations.append(d)
        self.redo_stack.clear()
        self._rebake_annotations()
        self._render_selection_box(is_hover=False)

    def _spawn_text_input(self, cx: int, cy: int, lx: int, ly: int):
        self._commit_pending_text()
        font_px = max(13, 11 + self.stroke_size * 2)
        entry = tk.Entry(
            self.canvas,
            font=("Microsoft YaHei UI", font_px, "bold"),
            fg=self.stroke_color,
            bg="#0F172A",
            insertbackground="#FFFFFF",
            relief="solid",
            bd=1,
            width=18,
        )
        self._active_text_widget = entry
        self._active_text_meta = (lx, ly, self.stroke_color, self.stroke_size)
        self._text_entry_win = self.canvas.create_window(cx, cy, window=entry, anchor="nw")
        entry.focus_set()

    def _commit_pending_text(self):
        if self._active_text_widget is None:
            return
        txt = ""
        try:
            txt = self._active_text_widget.get().strip()
            self._active_text_widget.destroy()
        except Exception:
            pass
        if self._text_entry_win is not None:
            self.canvas.delete(self._text_entry_win)
            self._text_entry_win = None
        self._active_text_widget = None
        if txt:
            lx, ly, color, size = self._active_text_meta
            self.annotations.append(
                {"type": "text", "pt": (lx, ly), "text": txt, "color": color, "size": size}
            )
            self.redo_stack.clear()
            self._rebake_annotations()
            self._render_selection_box(is_hover=False)
        if self.win.winfo_exists():
            self.win.focus_force()

    def _rebake_annotations(self):
        """Composite all annotations onto _base_crop at full native (Retina) resolution."""
        if self._base_crop is None:
            return
        img = self._base_crop.copy()
        w, h = img.size
        if w <= 0 or h <= 0 or not self.annotations:
            self._composited_crop = img
            return

        dpi_x = float(getattr(self, "_scale_x", 1.0))
        dpi_y = float(getattr(self, "_scale_y", 1.0))
        dpi = (dpi_x + dpi_y) * 0.5
        ss = 2 if (w * h) <= (2600 * 1600) else 1
        sx = ss * dpi_x
        sy = ss * dpi_y
        ms = ss * dpi
        overlay: Optional[Image.Image] = None
        draw: Optional[ImageDraw.ImageDraw] = None

        def flush_vector_overlay():
            nonlocal img, overlay, draw
            if overlay is not None:
                scaled = overlay.resize((w, h), Image.Resampling.LANCZOS) if ss > 1 else overlay
                img = Image.alpha_composite(img, scaled)
                overlay = None
                draw = None

        for ann in self.annotations:
            t = ann["type"]

            # Mosaic pixelates the underlying image directly along the brush mask
            if t == "mosaic":
                flush_vector_overlay()
                block = max(8, int(round(ann["size"] * 3 * dpi)))
                brush_r = max(10, int(round(ann["size"] * 3 * dpi)))
                small_w = max(1, w // block)
                small_h = max(1, h // block)
                pixelated = img.resize((small_w, small_h), Image.Resampling.BILINEAR).resize(
                    (w, h), Image.Resampling.NEAREST
                )
                mask = Image.new("L", (w, h), 0)
                mdraw = ImageDraw.Draw(mask)
                pts = [(p[0] * dpi_x, p[1] * dpi_y) for p in ann["points"]]
                if len(pts) >= 2:
                    mdraw.line(pts, fill=255, width=brush_r * 2, joint="curve")
                for px, py in pts:
                    mdraw.ellipse(
                        [px - brush_r, py - brush_r, px + brush_r, py + brush_r], fill=255
                    )
                img = Image.composite(pixelated, img, mask)
                continue

            if overlay is None:
                overlay = Image.new("RGBA", (w * ss, h * ss), (0, 0, 0, 0))
                draw = ImageDraw.Draw(overlay)

            sw = max(1, int(round(ann["size"] * ms)))
            solid_rgba = hex_to_rgba(ann["color"], 255)

            if t in ("rect", "ellipse"):
                x1 = min(ann["p1"][0], ann["p2"][0]) * sx
                y1 = min(ann["p1"][1], ann["p2"][1]) * sy
                x2 = max(ann["p1"][0], ann["p2"][0]) * sx
                y2 = max(ann["p1"][1], ann["p2"][1]) * sy
                if x2 - x1 < 2 or y2 - y1 < 2:
                    continue
                fm = ann.get("fill_mode", "none")
                fill_rgba = None
                if fm == "solid":
                    fill_rgba = solid_rgba
                elif fm == "translucent":
                    fill_rgba = hex_to_rgba(ann["color"], 68)
                if t == "rect":
                    draw.rectangle([x1, y1, x2, y2], fill=fill_rgba, outline=solid_rgba, width=sw)
                else:
                    draw.ellipse([x1, y1, x2, y2], fill=fill_rgba, outline=solid_rgba, width=sw)

            elif t == "pencil":
                pts = [(p[0] * sx, p[1] * sy) for p in ann["points"]]
                if len(pts) >= 2:
                    draw.line(pts, fill=solid_rgba, width=sw, joint="curve")
                    r = sw // 2
                    if r > 0:
                        for px, py in (pts[0], pts[-1]):
                            draw.ellipse([px - r, py - r, px + r, py + r], fill=solid_rgba)

            elif t == "arrow":
                x1, y1 = ann["p1"][0] * sx, ann["p1"][1] * sy
                x2, y2 = ann["p2"][0] * sx, ann["p2"][1] * sy
                dx, dy = x2 - x1, y2 - y1
                dist = math.hypot(dx, dy)
                if dist >= 2:
                    angle = math.atan2(dy, dx)
                    head_len = min(dist * 0.75, max(16 * ms, sw * 4.5))
                    head_half_w = head_len * 0.46
                    shaft_end_x = x2 - head_len * 0.68 * math.cos(angle)
                    shaft_end_y = y2 - head_len * 0.68 * math.sin(angle)

                    draw.line([(x1, y1), (shaft_end_x, shaft_end_y)], fill=solid_rgba, width=sw)
                    r = sw // 2
                    if r > 0:
                        draw.ellipse([x1 - r, y1 - r, x1 + r, y1 + r], fill=solid_rgba)

                    left_x = x2 - head_len * math.cos(angle) + head_half_w * math.sin(angle)
                    left_y = y2 - head_len * math.sin(angle) - head_half_w * math.cos(angle)
                    right_x = x2 - head_len * math.cos(angle) - head_half_w * math.sin(angle)
                    right_y = y2 - head_len * math.sin(angle) + head_half_w * math.cos(angle)
                    notch_x = x2 - head_len * 0.76 * math.cos(angle)
                    notch_y = y2 - head_len * 0.76 * math.sin(angle)
                    draw.polygon(
                        [(x2, y2), (left_x, left_y), (notch_x, notch_y), (right_x, right_y)],
                        fill=solid_rgba,
                    )

            elif t == "step":
                cx, cy = ann["pt"][0] * sx, ann["pt"][1] * sy
                radius = max(13, 10 + ann["size"] * 1.6) * ms
                ring = max(2, int(round(2 * ms)))
                draw.ellipse(
                    [cx - radius - ring, cy - radius - ring, cx + radius + ring, cy + radius + ring],
                    fill=(255, 255, 255, 235),
                )
                draw.ellipse(
                    [cx - radius, cy - radius, cx + radius, cy + radius],
                    fill=solid_rgba,
                )
                text_color = (
                    (15, 23, 42, 255)
                    if ann["color"].upper() in ("#FFFFFF", "#EAB308")
                    else (255, 255, 255, 255)
                )
                font = _load_cjk_font(max(12, int(radius * 1.15)))
                num_str = str(ann["num"])
                tb = draw.textbbox((0, 0), num_str, font=font)
                tw, th = tb[2] - tb[0], tb[3] - tb[1]
                draw.text(
                    (cx - tw / 2 - tb[0], cy - th / 2 - tb[1]),
                    num_str,
                    font=font,
                    fill=text_color,
                )

            elif t == "text":
                tx, ty = ann["pt"][0] * sx, ann["pt"][1] * sy
                font_px = max(14, int(round((12 + ann["size"] * 2) * ms)))
                font = _load_cjk_font(font_px)
                halo = (15, 23, 42, 180) if ann["color"].upper() == "#FFFFFF" else (255, 255, 255, 190)
                offset = max(1, int(round(ms)))
                for ox, oy in [(-offset, 0), (offset, 0), (0, -offset), (0, offset)]:
                    draw.text((tx + ox, ty + oy), ann["text"], font=font, fill=halo)
                draw.text((tx, ty), ann["text"], font=font, fill=solid_rgba)

        flush_vector_overlay()
        self._composited_crop = img

    # ==================== Actions: Undo / Redo / Save / Finish / Cancel ====================

    def undo(self):
        self._commit_pending_text()
        if self.annotations:
            self.redo_stack.append(self.annotations.pop())
            self._rebake_annotations()
            self._render_selection_box(is_hover=False)

    def redo(self):
        self._commit_pending_text()
        if self.redo_stack:
            self.annotations.append(self.redo_stack.pop())
            self._rebake_annotations()
            self._render_selection_box(is_hover=False)

    def _get_final_image(self) -> Optional[Image.Image]:
        self._commit_pending_text()
        if not self.sel:
            return None
        if self._composited_crop is not None:
            return self._composited_crop.convert("RGB")
        x1, y1, x2, y2 = self.sel
        return self._crop_hires(x1, y1, x2, y2).convert("RGB")

    def start_long_screenshot(self):
        """Transition from static region selection into interactive scrolling long-screenshot capture."""
        self._commit_pending_text()
        if not self.sel:
            return
        cx1, cy1, cx2, cy2 = self.sel
        if (cx2 - cx1) < 32 or (cy2 - cy1) < 40:
            return

        initial_frame = self._crop_hires(cx1, cy1, cx2, cy2).convert("RGB")
        screen_bbox = (cx1 + self.vx, cy1 + self.vy, cx2 + self.vx, cy2 + self.vy)
        virtual_rect = (self.vx, self.vy, self.vw, self.vh)

        # Destroy the full-screen dark overlay first so the underlying desktop window is live & scrollable,
        # while handing on_complete and on_close ownership to LongScreenshotSession.
        try:
            if self.win.winfo_exists():
                self.win.destroy()
        except Exception:
            pass

        self._long_session = LongScreenshotSession(
            parent=self.parent,
            screen_bbox=screen_bbox,
            initial_frame=initial_frame,
            virtual_rect=virtual_rect,
            on_complete=self.on_complete,
            on_close=self.on_close,
        )

    def start_ocr(self):
        """Extract text from the locked selection and open the editable studio OCR dialog."""
        final_img = self._get_final_image()
        if final_img is None:
            return
        self._close_window()
        OcrResultDialog(
            parent=self.parent,
            image=final_img,
            on_sync_text=self.on_ocr_text,
            icon_path=self.icon_path,
        )

    def save_as_file(self):
        final_img = self._get_final_image()
        if final_img is None:
            return
        default_name = f"LanBridge_截图_{time.strftime('%Y%m%d_%H%M%S')}.png"
        self.win.attributes("-topmost", False)
        path = filedialog.asksaveasfilename(
            parent=self.win,
            title="保存截图",
            initialfile=default_name,
            defaultextension=".png",
            filetypes=[("PNG 图片", "*.png"), ("JPEG 图片", "*.jpg")],
        )
        if not path:
            if self.win.winfo_exists():
                self.win.attributes("-topmost", True)
                self.win.focus_force()
            return
        try:
            fmt = "JPEG" if path.lower().endswith((".jpg", ".jpeg")) else "PNG"
            final_img.save(path, format=fmt)
        except Exception:
            pass
        self._close_window()

    def finish(self):
        final_img = self._get_final_image()
        self._close_window()
        if final_img is not None:
            self.on_complete(final_img)

    def cancel(self):
        self._active_text_widget = None
        self._close_window()

    def _close_window(self):
        self._cancel_pending_render()
        self._hide_bright_viewport()
        try:
            if self.win.winfo_exists():
                self.win.destroy()
        except Exception:
            pass
        if self.on_close:
            try:
                self.on_close()
            except Exception:
                pass
