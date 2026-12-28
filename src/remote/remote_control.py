from __future__ import annotations

import atexit
import base64
import ctypes
import ctypes.util
import hashlib
import hmac
import io
import json
import os
import plistlib
import re
import secrets
import shutil
import socket
import struct
import subprocess
import sys
import threading
import time
import urllib.request
import zlib
from contextlib import contextmanager
from typing import Any, Callable, Dict, List, Optional, Tuple

from PIL import Image, ImageChops, ImageDraw, ImageGrab
from paths import get_app_dir, get_resource_dir

# =============================================================================
# Platform Bindings (Windows Win32 GDI + SendInput / macOS Quartz / Linux)
# =============================================================================

if sys.platform == "win32":
    from ctypes import wintypes

    user32 = ctypes.windll.user32
    gdi32 = ctypes.windll.gdi32
else:
    wintypes = None
    user32 = None
    gdi32 = None

SRCCOPY = 0x00CC0020
COLORONCOLOR = 3
HALFTONE = 4
DI_NORMAL = 0x0003
CURSOR_SHOWING = 0x00000001

SM_XVIRTUALSCREEN = 76
SM_YVIRTUALSCREEN = 77
SM_CXVIRTUALSCREEN = 78
SM_CYVIRTUALSCREEN = 79

INPUT_MOUSE = 0
INPUT_KEYBOARD = 1

MOUSEEVENTF_MOVE = 0x0001
MOUSEEVENTF_LEFTDOWN = 0x0002
MOUSEEVENTF_LEFTUP = 0x0004
MOUSEEVENTF_RIGHTDOWN = 0x0008
MOUSEEVENTF_RIGHTUP = 0x0010
MOUSEEVENTF_MIDDLEDOWN = 0x0020
MOUSEEVENTF_MIDDLEUP = 0x0040
MOUSEEVENTF_WHEEL = 0x0800
MOUSEEVENTF_HWHEEL = 0x01000
MOUSEEVENTF_VIRTUALDESK = 0x4000
MOUSEEVENTF_ABSOLUTE = 0x8000

KEYEVENTF_EXTENDEDKEY = 0x0001
KEYEVENTF_KEYUP = 0x0002
KEYEVENTF_UNICODE = 0x0004

WS_MAGIC_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
FRAME_MAGIC = 0x4B  # 'K'
FRAME_TYPE_JPEG = 0x01
FRAME_TYPE_DIRTY_JPEG = 0x02
_DIRTY_DIFF_LUT = [0] * 7 + [255] * 249

QUALITY_PRESETS: Dict[str, Dict[str, int]] = {
    "original": {"max_width": 2560, "jpeg_quality": 84, "default_fps": 45},
    "hd": {"max_width": 1600, "jpeg_quality": 72, "default_fps": 60},
    "smooth": {"max_width": 1280, "jpeg_quality": 58, "default_fps": 60},
}

# Standard Browser KeyboardEvent.key -> macOS Carbon/Quartz kVK_* Virtual-Key mapping
MAC_VK_MAP: Dict[str, int] = {
    "a": 0x00, "s": 0x01, "d": 0x02, "f": 0x03, "h": 0x04, "g": 0x05, "z": 0x06, "x": 0x07,
    "c": 0x08, "v": 0x09, "b": 0x0B, "q": 0x0C, "w": 0x0D, "e": 0x0E, "r": 0x0F, "y": 0x10,
    "t": 0x11, "1": 0x12, "2": 0x13, "3": 0x14, "4": 0x15, "6": 0x16, "5": 0x17, "=": 0x18,
    "9": 0x19, "7": 0x1A, "-": 0x1B, "8": 0x1C, "0": 0x1D, "]": 0x1E, "o": 0x1F, "u": 0x20,
    "[": 0x21, "i": 0x22, "p": 0x23, "return": 0x24, "enter": 0x24, "l": 0x25, "j": 0x26,
    "'": 0x27, "k": 0x28, ";": 0x29, "\\": 0x2A, ",": 0x2B, "/": 0x2C, "n": 0x2D, "m": 0x2E,
    ".": 0x2F, "tab": 0x30, "space": 0x31, " ": 0x31, "`": 0x32, "backspace": 0x33,
    "escape": 0x35, "esc": 0x35, "meta": 0x37, "win": 0x37, "os": 0x37, "command": 0x37,
    "shift": 0x38, "capslock": 0x39, "alt": 0x3A, "option": 0x3A, "control": 0x3B, "ctrl": 0x3B,
    "f5": 0x60, "f6": 0x61, "f7": 0x62, "f3": 0x63, "f8": 0x64, "f9": 0x65, "f11": 0x67,
    "f10": 0x6D, "f12": 0x6F, "home": 0x73, "pageup": 0x74, "delete": 0x75, "del": 0x75,
    "f4": 0x76, "end": 0x77, "f2": 0x78, "pagedown": 0x79, "f1": 0x7A,
    "arrowleft": 0x7B, "left": 0x7B, "arrowright": 0x7C, "right": 0x7C,
    "arrowdown": 0x7D, "down": 0x7D, "arrowup": 0x7E, "up": 0x7E,
}

# Common Windows Ctrl+<key> shortcuts mapped ergonomically to macOS Command+<key>
MAC_CTRL_TO_CMD_KEYS = {"c", "v", "x", "z", "a", "s", "f", "w", "t", "r"}

K_CG_EVENT_FLAG_SHIFT = 0x00020000
K_CG_EVENT_FLAG_CONTROL = 0x00040000
K_CG_EVENT_FLAG_ALTERNATE = 0x00080000
K_CG_EVENT_FLAG_COMMAND = 0x00100000

# Standard Browser KeyboardEvent.key / code -> Win32 Virtual-Key mapping
WIN_VK_MAP: Dict[str, int] = {
    "backspace": 0x08,
    "tab": 0x09,
    "enter": 0x0D,
    "return": 0x0D,
    "shift": 0x10,
    "control": 0x11,
    "ctrl": 0x11,
    "alt": 0x12,
    "pause": 0x13,
    "capslock": 0x14,
    "escape": 0x1B,
    "esc": 0x1B,
    " ": 0x20,
    "space": 0x20,
    "pageup": 0x21,
    "pagedown": 0x22,
    "end": 0x23,
    "home": 0x24,
    "arrowleft": 0x25,
    "left": 0x25,
    "arrowup": 0x26,
    "up": 0x26,
    "arrowright": 0x27,
    "right": 0x27,
    "arrowdown": 0x28,
    "down": 0x28,
    "printscreen": 0x2C,
    "insert": 0x2D,
    "delete": 0x2E,
    "del": 0x2E,
    "meta": 0x5B,
    "win": 0x5B,
    "os": 0x5B,
    "contextmenu": 0x5D,
    ";": 0xBA,
    "=": 0xBB,
    ",": 0xBC,
    "-": 0xBD,
    ".": 0xBE,
    "/": 0xBF,
    "`": 0xC0,
    "[": 0xDB,
    "\\": 0xDC,
    "]": 0xDD,
    "'": 0xDE,
}
for _i in range(10):
    WIN_VK_MAP[str(_i)] = 0x30 + _i
for _c in range(26):
    WIN_VK_MAP[chr(ord("a") + _c)] = 0x41 + _c
for _f in range(1, 13):
    WIN_VK_MAP[f"f{_f}"] = 0x70 + (_f - 1)

EXTENDED_VKS = {0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28, 0x2D, 0x2E, 0x5B, 0x5C, 0x5D}


if sys.platform == "win32":
    ULONG_PTR = ctypes.c_uint64 if ctypes.sizeof(ctypes.c_void_p) == 8 else ctypes.c_uint32

    class BITMAPINFOHEADER(ctypes.Structure):
        _fields_ = [
            ("biSize", ctypes.c_uint32),
            ("biWidth", ctypes.c_int32),
            ("biHeight", ctypes.c_int32),
            ("biPlanes", ctypes.c_uint16),
            ("biBitCount", ctypes.c_uint16),
            ("biCompression", ctypes.c_uint32),
            ("biSizeImage", ctypes.c_uint32),
            ("biXPelsPerMeter", ctypes.c_int32),
            ("biYPelsPerMeter", ctypes.c_int32),
            ("biClrUsed", ctypes.c_uint32),
            ("biClrImportant", ctypes.c_uint32),
        ]

    class CURSORINFO(ctypes.Structure):
        _fields_ = [
            ("cbSize", wintypes.DWORD),
            ("flags", wintypes.DWORD),
            ("hCursor", wintypes.HANDLE),
            ("ptScreenPos", wintypes.POINT),
        ]

    class ICONINFO(ctypes.Structure):
        _fields_ = [
            ("fIcon", wintypes.BOOL),
            ("xHotspot", wintypes.DWORD),
            ("yHotspot", wintypes.DWORD),
            ("hbmMask", wintypes.HBITMAP),
            ("hbmColor", wintypes.HBITMAP),
        ]

    class MONITORINFOEXW(ctypes.Structure):
        _fields_ = [
            ("cbSize", wintypes.DWORD),
            ("rcMonitor", wintypes.RECT),
            ("rcWork", wintypes.RECT),
            ("dwFlags", wintypes.DWORD),
            ("szDevice", wintypes.WCHAR * 32),
        ]

    class DEVMODEW(ctypes.Structure):
        _fields_ = [
            ("dmDeviceName", wintypes.WCHAR * 32),
            ("dmSpecVersion", wintypes.WORD),
            ("dmDriverVersion", wintypes.WORD),
            ("dmSize", wintypes.WORD),
            ("dmDriverExtra", wintypes.WORD),
            ("dmFields", wintypes.DWORD),
            ("dmPositionX", wintypes.LONG),
            ("dmPositionY", wintypes.LONG),
            ("dmDisplayOrientation", wintypes.DWORD),
            ("dmDisplayFixedOutput", wintypes.DWORD),
            ("dmColor", ctypes.c_short),
            ("dmDuplex", ctypes.c_short),
            ("dmYResolution", ctypes.c_short),
            ("dmTTOption", ctypes.c_short),
            ("dmCollate", ctypes.c_short),
            ("dmFormName", wintypes.WCHAR * 32),
            ("dmLogPixels", wintypes.WORD),
            ("dmBitsPerPel", wintypes.DWORD),
            ("dmPelsWidth", wintypes.DWORD),
            ("dmPelsHeight", wintypes.DWORD),
            ("dmDisplayFlags", wintypes.DWORD),
            ("dmDisplayFrequency", wintypes.DWORD),
        ]

    class MOUSEINPUT(ctypes.Structure):
        _fields_ = [
            ("dx", wintypes.LONG),
            ("dy", wintypes.LONG),
            ("mouseData", wintypes.DWORD),
            ("dwFlags", wintypes.DWORD),
            ("time", wintypes.DWORD),
            ("dwExtraInfo", ULONG_PTR),
        ]

    class KEYBDINPUT(ctypes.Structure):
        _fields_ = [
            ("wVk", wintypes.WORD),
            ("wScan", wintypes.WORD),
            ("dwFlags", wintypes.DWORD),
            ("time", wintypes.DWORD),
            ("dwExtraInfo", ULONG_PTR),
        ]

    class _INPUT_UNION(ctypes.Union):
        _fields_ = [
            ("mi", MOUSEINPUT),
            ("ki", KEYBDINPUT),
        ]

    class INPUT(ctypes.Structure):
        _fields_ = [
            ("type", wintypes.DWORD),
            ("u", _INPUT_UNION),
        ]

    MONITORENUMPROC = ctypes.WINFUNCTYPE(
        wintypes.BOOL,
        wintypes.HMONITOR,
        wintypes.HDC,
        ctypes.POINTER(wintypes.RECT),
        wintypes.LPARAM,
    )

    # Explicit 64-bit Win32 GDI/USER argtypes & restypes (prevents OverflowError on >32-bit HANDLE/HBITMAP/HDC)
    user32.GetMonitorInfoW.argtypes = [wintypes.HMONITOR, ctypes.c_void_p]
    user32.GetMonitorInfoW.restype = wintypes.BOOL
    user32.EnumDisplaySettingsW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, ctypes.c_void_p]
    user32.EnumDisplaySettingsW.restype = wintypes.BOOL
    user32.EnumDisplayMonitors.argtypes = [
        wintypes.HDC,
        ctypes.POINTER(wintypes.RECT),
        MONITORENUMPROC,
        wintypes.LPARAM,
    ]
    user32.EnumDisplayMonitors.restype = wintypes.BOOL
    user32.GetSystemMetrics.argtypes = [ctypes.c_int]
    user32.GetSystemMetrics.restype = ctypes.c_int
    user32.GetDC.argtypes = [wintypes.HWND]
    user32.GetDC.restype = wintypes.HDC
    user32.ReleaseDC.argtypes = [wintypes.HWND, wintypes.HDC]
    user32.ReleaseDC.restype = ctypes.c_int
    user32.GetCursorInfo.argtypes = [ctypes.POINTER(CURSORINFO)]
    user32.GetCursorInfo.restype = wintypes.BOOL
    user32.GetIconInfo.argtypes = [wintypes.HICON, ctypes.POINTER(ICONINFO)]
    user32.GetIconInfo.restype = wintypes.BOOL
    user32.DrawIconEx.argtypes = [
        wintypes.HDC,
        ctypes.c_int,
        ctypes.c_int,
        wintypes.HICON,
        ctypes.c_int,
        ctypes.c_int,
        wintypes.UINT,
        wintypes.HBRUSH,
        wintypes.UINT,
    ]
    user32.DrawIconEx.restype = wintypes.BOOL
    user32.SendInput.argtypes = [wintypes.UINT, ctypes.c_void_p, ctypes.c_int]
    user32.SendInput.restype = wintypes.UINT
    user32.VkKeyScanW.argtypes = [wintypes.WCHAR]
    user32.VkKeyScanW.restype = ctypes.c_short
    user32.MapVirtualKeyW.argtypes = [wintypes.UINT, wintypes.UINT]
    user32.MapVirtualKeyW.restype = wintypes.UINT
    user32.LockWorkStation.argtypes = []
    user32.LockWorkStation.restype = wintypes.BOOL

    gdi32.CreateCompatibleDC.argtypes = [wintypes.HDC]
    gdi32.CreateCompatibleDC.restype = wintypes.HDC
    gdi32.DeleteDC.argtypes = [wintypes.HDC]
    gdi32.DeleteDC.restype = wintypes.BOOL
    gdi32.SetStretchBltMode.argtypes = [wintypes.HDC, ctypes.c_int]
    gdi32.SetStretchBltMode.restype = ctypes.c_int
    gdi32.CreateDIBSection.argtypes = [
        wintypes.HDC,
        ctypes.c_void_p,
        wintypes.UINT,
        ctypes.POINTER(ctypes.c_void_p),
        wintypes.HANDLE,
        wintypes.DWORD,
    ]
    gdi32.CreateDIBSection.restype = wintypes.HBITMAP
    gdi32.SelectObject.argtypes = [wintypes.HDC, wintypes.HGDIOBJ]
    gdi32.SelectObject.restype = wintypes.HGDIOBJ
    gdi32.DeleteObject.argtypes = [wintypes.HGDIOBJ]
    gdi32.DeleteObject.restype = wintypes.BOOL
    gdi32.BitBlt.argtypes = [
        wintypes.HDC,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_int,
        wintypes.HDC,
        ctypes.c_int,
        ctypes.c_int,
        wintypes.DWORD,
    ]
    gdi32.BitBlt.restype = wintypes.BOOL
    gdi32.StretchBlt.argtypes = [
        wintypes.HDC,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_int,
        wintypes.HDC,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_int,
        wintypes.DWORD,
    ]
    gdi32.StretchBlt.restype = wintypes.BOOL


# =============================================================================
# macOS CoreGraphics & TCC Ad-Hoc ScreenCapture / Accessibility Lifecycle
# =============================================================================

_MACOS_CG_CACHE: Any = None
_MACOS_AX_CACHE: Any = None


class _MacCGPoint(ctypes.Structure):
    _fields_ = [("x", ctypes.c_double), ("y", ctypes.c_double)]


class _MacCGSize(ctypes.Structure):
    _fields_ = [("width", ctypes.c_double), ("height", ctypes.c_double)]


class _MacCGRect(ctypes.Structure):
    _fields_ = [("origin", _MacCGPoint), ("size", _MacCGSize)]


def _get_macos_coregraphics():
    global _MACOS_CG_CACHE
    if sys.platform != "darwin":
        return None
    if _MACOS_CG_CACHE is not None:
        return _MACOS_CG_CACHE or None
    for cand in (
        "/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics",
        ctypes.util.find_library("CoreGraphics"),
    ):
        if not cand:
            continue
        try:
            cg = ctypes.cdll.LoadLibrary(cand)
            if hasattr(cg, "CGPreflightScreenCaptureAccess"):
                cg.CGPreflightScreenCaptureAccess.argtypes = []
                cg.CGPreflightScreenCaptureAccess.restype = ctypes.c_bool
            if hasattr(cg, "CGRequestScreenCaptureAccess"):
                cg.CGRequestScreenCaptureAccess.argtypes = []
                cg.CGRequestScreenCaptureAccess.restype = ctypes.c_bool
            cg.CGMainDisplayID.argtypes = []
            cg.CGMainDisplayID.restype = ctypes.c_uint32
            cg.CGGetActiveDisplayList.argtypes = [
                ctypes.c_uint32,
                ctypes.POINTER(ctypes.c_uint32),
                ctypes.POINTER(ctypes.c_uint32),
            ]
            cg.CGGetActiveDisplayList.restype = ctypes.c_int32
            cg.CGDisplayBounds.argtypes = [ctypes.c_uint32]
            cg.CGDisplayBounds.restype = _MacCGRect
            cg.CGDisplayPixelsWide.argtypes = [ctypes.c_uint32]
            cg.CGDisplayPixelsWide.restype = ctypes.c_size_t
            cg.CGDisplayPixelsHigh.argtypes = [ctypes.c_uint32]
            cg.CGDisplayPixelsHigh.restype = ctypes.c_size_t
            if hasattr(cg, "CGDisplayCopyDisplayMode"):
                cg.CGDisplayCopyDisplayMode.argtypes = [ctypes.c_uint32]
                cg.CGDisplayCopyDisplayMode.restype = ctypes.c_void_p
            if hasattr(cg, "CGDisplayModeGetRefreshRate"):
                cg.CGDisplayModeGetRefreshRate.argtypes = [ctypes.c_void_p]
                cg.CGDisplayModeGetRefreshRate.restype = ctypes.c_double
            if hasattr(cg, "CGDisplayModeRelease"):
                cg.CGDisplayModeRelease.argtypes = [ctypes.c_void_p]
                cg.CGDisplayModeRelease.restype = None
            _MACOS_CG_CACHE = cg
            return cg
        except Exception:
            continue
    _MACOS_CG_CACHE = False
    return None


def _get_macos_app_services():
    global _MACOS_AX_CACHE
    if sys.platform != "darwin":
        return None
    if _MACOS_AX_CACHE is not None:
        return _MACOS_AX_CACHE or None
    for cand in (
        "/System/Library/Frameworks/ApplicationServices.framework/ApplicationServices",
        ctypes.util.find_library("ApplicationServices"),
    ):
        if not cand:
            continue
        try:
            ax = ctypes.cdll.LoadLibrary(cand)
            if hasattr(ax, "AXIsProcessTrusted"):
                ax.AXIsProcessTrusted.argtypes = []
                ax.AXIsProcessTrusted.restype = ctypes.c_bool
            _MACOS_AX_CACHE = ax
            return ax
        except Exception:
            continue
    _MACOS_AX_CACHE = False
    return None


def macos_get_bundle_id(default: str = "com.lanbridge.app") -> str:
    if sys.platform != "darwin":
        return default
    cur = os.path.abspath(sys.executable)
    while True:
        parent = os.path.dirname(cur)
        if not parent or parent == cur:
            break
        if cur.endswith(".app"):
            plist_path = os.path.join(cur, "Contents", "Info.plist")
            if os.path.isfile(plist_path):
                try:
                    with open(plist_path, "rb") as f:
                        data = plistlib.load(f)
                    bid = str(data.get("CFBundleIdentifier") or "").strip()
                    if bid:
                        return bid
                except Exception:
                    pass
            break
        cur = parent
    return default


def macos_has_screen_capture_access() -> bool:
    """Return True if the currently running macOS binary cdhash actually has TCC ScreenCapture access."""
    if sys.platform != "darwin":
        return True
    cg = _get_macos_coregraphics()
    if cg is not None and hasattr(cg, "CGPreflightScreenCaptureAccess"):
        try:
            return bool(cg.CGPreflightScreenCaptureAccess())
        except Exception:
            return True
    return True


def macos_request_screen_capture_access() -> bool:
    """Trigger official macOS TCC ScreenCapture consent prompt for the running binary."""
    if sys.platform != "darwin":
        return True
    cg = _get_macos_coregraphics()
    if cg is not None and hasattr(cg, "CGRequestScreenCaptureAccess"):
        try:
            return bool(cg.CGRequestScreenCaptureAccess())
        except Exception:
            return False
    return False


_MACOS_SCK_LIB_LOCK = threading.Lock()
_MACOS_SCK_LIB: Any = None


def load_macos_sck_dylib():
    """
    Load bundled in-process `liblanbridge_sck.dylib` (ScreenCaptureKit 60FPS GPU stream + AX helper).
    Running in-process ensures 100% of macOS TCC permissions bind directly to `LanBridge.app`.
    """
    global _MACOS_SCK_LIB
    if sys.platform != "darwin":
        return None
    if _MACOS_SCK_LIB is not None:
        return _MACOS_SCK_LIB or None

    with _MACOS_SCK_LIB_LOCK:
        if _MACOS_SCK_LIB is not None:
            return _MACOS_SCK_LIB or None

        res_dir = get_resource_dir()
        exe_dir = os.path.dirname(os.path.abspath(sys.executable))
        here_dir = get_app_dir()
        candidates = [
            os.path.join(res_dir, "bin", "liblanbridge_sck.dylib"),
            os.path.join(res_dir, "liblanbridge_sck.dylib"),
            os.path.join(exe_dir, "liblanbridge_sck.dylib"),
            os.path.join(here_dir, "bin", "liblanbridge_sck.dylib"),
        ]

        dylib_path = next((p for p in candidates if os.path.isfile(p)), None)

        # Auto-compile on the fly if running from raw git source on a Mac with Xcode / CommandLineTools
        if dylib_path is None:
            swift_src = os.path.join(here_dir, "native", "mac_sck.swift")
            if not os.path.isfile(swift_src):
                swift_src = os.path.join(here_dir, "mac_sck.swift")
            swiftc_bin = shutil.which("swiftc")
            if os.path.isfile(swift_src) and swiftc_bin:
                out_p = os.path.join(here_dir, "bin", "liblanbridge_sck.dylib")
                try:
                    os.makedirs(os.path.dirname(out_p), exist_ok=True)
                    subprocess.check_call(
                        [
                            swiftc_bin,
                            "-O",
                            "-swift-version",
                            "5",
                            "-emit-library",
                            "-framework",
                            "ScreenCaptureKit",
                            "-framework",
                            "VideoToolbox",
                            "-framework",
                            "CoreMedia",
                            "-framework",
                            "CoreVideo",
                            "-framework",
                            "CoreGraphics",
                            "-framework",
                            "ApplicationServices",
                            "-framework",
                            "Foundation",
                            swift_src,
                            "-o",
                            out_p,
                        ],
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                        timeout=45.0,
                    )
                    if os.path.isfile(out_p):
                        dylib_path = out_p
                except Exception:
                    pass

        if dylib_path:
            try:
                lib = ctypes.CDLL(dylib_path)
                lib.lb_sck_available.argtypes = []
                lib.lb_sck_available.restype = ctypes.c_int32

                lib.lb_sck_start.argtypes = [
                    ctypes.c_uint32,
                    ctypes.c_int32,
                    ctypes.c_int32,
                    ctypes.c_int32,
                ]
                lib.lb_sck_start.restype = ctypes.c_int32

                lib.lb_sck_grab_bgra.argtypes = [
                    ctypes.POINTER(ctypes.c_ubyte),
                    ctypes.c_int32,
                    ctypes.c_uint64,
                    ctypes.POINTER(ctypes.c_int32),
                    ctypes.POINTER(ctypes.c_int32),
                    ctypes.POINTER(ctypes.c_uint64),
                ]
                lib.lb_sck_grab_bgra.restype = ctypes.c_int32

                lib.lb_sck_stop.argtypes = []
                lib.lb_sck_stop.restype = None

                if hasattr(lib, "lb_h264_start"):
                    lib.lb_h264_start.argtypes = [
                        ctypes.c_uint32,
                        ctypes.c_int32,
                        ctypes.c_int32,
                        ctypes.c_int32,
                        ctypes.c_int32,
                    ]
                    lib.lb_h264_start.restype = ctypes.c_int32
                    lib.lb_h264_request_idr.argtypes = []
                    lib.lb_h264_request_idr.restype = None
                    lib.lb_h264_pop_packet.argtypes = [
                        ctypes.POINTER(ctypes.c_ubyte),
                        ctypes.c_int32,
                        ctypes.c_int32,
                    ]
                    lib.lb_h264_pop_packet.restype = ctypes.c_int32
                    lib.lb_h264_stop.argtypes = []
                    lib.lb_h264_stop.restype = None

                if hasattr(lib, "lb_mac_request_accessibility"):
                    lib.lb_mac_request_accessibility.argtypes = []
                    lib.lb_mac_request_accessibility.restype = ctypes.c_int32

                _MACOS_SCK_LIB = lib
                return lib
            except Exception:
                pass

        _MACOS_SCK_LIB = False
        return None


def macos_has_accessibility_access() -> bool:
    if sys.platform != "darwin":
        return True
    ax = _get_macos_app_services()
    if ax is not None and hasattr(ax, "AXIsProcessTrusted"):
        try:
            return bool(ax.AXIsProcessTrusted())
        except Exception:
            return True
    return True


def macos_request_accessibility_access() -> bool:
    """
    Trigger official macOS Accessibility (`辅助功能`) consent prompt via
    `AXIsProcessTrustedWithOptions({kAXTrustedCheckOptionPrompt: true})`.
    """
    if sys.platform != "darwin":
        return True
    lib = load_macos_sck_dylib()
    if lib is not None and hasattr(lib, "lb_mac_request_accessibility"):
        try:
            return bool(lib.lb_mac_request_accessibility() == 1)
        except Exception:
            pass

    # Pure ctypes CoreFoundation fallback
    try:
        cf = ctypes.cdll.LoadLibrary(
            "/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation"
        )
        ax = _get_macos_app_services()
        if ax is not None and hasattr(ax, "AXIsProcessTrustedWithOptions"):
            ax.AXIsProcessTrustedWithOptions.argtypes = [ctypes.c_void_p]
            ax.AXIsProcessTrustedWithOptions.restype = ctypes.c_bool
            cf.CFDictionaryCreate.argtypes = [
                ctypes.c_void_p,
                ctypes.POINTER(ctypes.c_void_p),
                ctypes.POINTER(ctypes.c_void_p),
                ctypes.c_long,
                ctypes.c_void_p,
                ctypes.c_void_p,
            ]
            cf.CFDictionaryCreate.restype = ctypes.c_void_p
            cf.CFRelease.argtypes = [ctypes.c_void_p]
            cf.CFRelease.restype = None

            prompt_key = ctypes.c_void_p.in_dll(ax, "kAXTrustedCheckOptionPrompt")
            cf_true = ctypes.c_void_p.in_dll(cf, "kCFBooleanTrue")
            key_cb = ctypes.c_void_p.in_dll(cf, "kCFTypeDictionaryKeyCallBacks")
            val_cb = ctypes.c_void_p.in_dll(cf, "kCFTypeDictionaryValueCallBacks")
            keys = (ctypes.c_void_p * 1)(prompt_key)
            vals = (ctypes.c_void_p * 1)(cf_true)
            opts = cf.CFDictionaryCreate(
                None, keys, vals, 1, ctypes.byref(key_cb), ctypes.byref(val_cb)
            )
            if opts:
                res = bool(ax.AXIsProcessTrustedWithOptions(opts))
                cf.CFRelease(opts)
                return res
    except Exception:
        pass
    return macos_has_accessibility_access()


def macos_open_accessibility_settings() -> None:
    if sys.platform != "darwin":
        return
    try:
        subprocess.Popen(
            ["open", "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
    except Exception:
        pass


def macos_reset_tcc_permissions(
    reset_screen: bool = True,
    reset_accessibility: bool = False,
    bundle_id: Optional[str] = None,
) -> bool:
    """
    Purge stale old-version ad-hoc cdhash TCC entries via Apple's documented `/usr/bin/tccutil`
    so macOS removes dead toggles in System Settings and cleanly prompts for the updated app.
    """
    if sys.platform != "darwin":
        return False
    tcc_bin = "/usr/bin/tccutil" if os.path.isfile("/usr/bin/tccutil") else shutil.which("tccutil")
    if not tcc_bin:
        return False
    bid = (bundle_id or macos_get_bundle_id()).strip()
    if not bid:
        return False
    ok_any = False
    services: List[str] = []
    if reset_screen:
        services.append("ScreenCapture")
    if reset_accessibility:
        services.append("Accessibility")
    for svc in services:
        try:
            rc = subprocess.call(
                [tcc_bin, "reset", svc, bid],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=3.0,
            )
            if rc == 0:
                ok_any = True
        except Exception:
            continue
    return ok_any


def macos_open_screen_capture_settings() -> None:
    if sys.platform != "darwin":
        return
    try:
        subprocess.Popen(
            ["open", "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
    except Exception:
        pass


# =============================================================================
# Monitor Enumeration & Zero-Copy Screen Capture
# =============================================================================


@contextmanager
def physical_desktop_coordinates():
    """Keep capture, monitor enumeration and UIA on the same DPI-aware worker thread."""
    previous = None
    if sys.platform == "win32" and user32 is not None:
        try:
            set_context = user32.SetThreadDpiAwarenessContext
            set_context.argtypes = [ctypes.c_void_p]
            set_context.restype = ctypes.c_void_p
            previous = set_context(-4)  # DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2
        except (AttributeError, OSError):
            pass
    try:
        yield
    finally:
        if previous:
            set_context(previous)


def monitor_point(mon: Dict[str, Any], nx: float, ny: float) -> Tuple[int, int]:
    """Map a point in the captured image to the same pixel for hit-testing and input."""
    def axis(origin, extent, fraction):
        size = max(1, int(extent))
        # A normalized integer pixel can become 211.99999999999997 on the return trip.
        return int(origin) + max(0, min(size - 1, int(fraction * size + 1e-9)))

    return axis(mon["x"], mon["w"], nx), axis(mon["y"], mon["h"], ny)


def _win_absolute(pixel: int, origin: int, extent: int) -> int:
    # SendInput divides the virtual desktop into 65536 bins. Aim at the pixel
    # centre, including monitors with a negative desktop origin.
    return min(65535, max(0, ((pixel - origin) * 65536 + 32768) // extent))


def list_host_monitors() -> List[Dict[str, Any]]:
    """
    Return physical displays + optional combined virtual screen when multi-monitor.
    Each item: {"id": int, "name": str, "x": int, "y": int, "w": int, "h": int, "primary": bool}
    """
    if sys.platform == "win32" and user32 is not None:
        raw_mons: List[Dict[str, Any]] = []

        @MONITORENUMPROC
        def _enum_proc(hmon, _hdc, _lprc, _lparam):
            mi = MONITORINFOEXW()
            mi.cbSize = ctypes.sizeof(MONITORINFOEXW)
            if user32.GetMonitorInfoW(hmon, ctypes.byref(mi)):
                x1, y1 = int(mi.rcMonitor.left), int(mi.rcMonitor.top)
                x2, y2 = int(mi.rcMonitor.right), int(mi.rcMonitor.bottom)
                w, h = max(1, x2 - x1), max(1, y2 - y1)
                is_primary = bool(mi.dwFlags & 1)
                hz = 60
                try:
                    dm = DEVMODEW()
                    dm.dmSize = ctypes.sizeof(DEVMODEW)
                    # ENUM_CURRENT_SETTINGS == -1 (0xFFFFFFFF)
                    if user32.EnumDisplaySettingsW(mi.szDevice, 0xFFFFFFFF, ctypes.byref(dm)):
                        freq = int(dm.dmDisplayFrequency)
                        if 24 <= freq <= 500:
                            hz = freq
                except Exception:
                    pass
                raw_mons.append(
                    {
                        "x": x1,
                        "y": y1,
                        "w": w,
                        "h": h,
                        "hz": hz,
                        "primary": is_primary,
                    }
                )
            return True

        try:
            user32.EnumDisplayMonitors(None, None, _enum_proc, 0)
        except Exception:
            pass

        if raw_mons:
            # Sort primary monitor first, then left-to-right
            raw_mons.sort(key=lambda m: (0 if m["primary"] else 1, m["x"], m["y"]))
            out: List[Dict[str, Any]] = []
            for idx, m in enumerate(raw_mons):
                tag = "主屏" if m["primary"] else f"副屏 {idx + 1}"
                hz_val = int(m.get("hz", 60))
                out.append(
                    {
                        "id": idx,
                        "name": f"{tag} ({m['w']}×{m['h']} · {hz_val}Hz)",
                        "x": m["x"],
                        "y": m["y"],
                        "w": m["w"],
                        "h": m["h"],
                        "hz": hz_val,
                        "primary": m["primary"],
                    }
                )
            if len(raw_mons) > 1:
                vx = int(user32.GetSystemMetrics(SM_XVIRTUALSCREEN))
                vy = int(user32.GetSystemMetrics(SM_YVIRTUALSCREEN))
                vw = int(user32.GetSystemMetrics(SM_CXVIRTUALSCREEN))
                vh = int(user32.GetSystemMetrics(SM_CYVIRTUALSCREEN))
                max_hz = max((int(m.get("hz", 60)) for m in raw_mons), default=60)
                if vw > 0 and vh > 0:
                    out.append(
                        {
                            "id": -1,
                            "name": f"全部屏幕 ({vw}×{vh})",
                            "x": vx,
                            "y": vy,
                            "w": vw,
                            "h": vh,
                            "hz": max_hz,
                            "primary": False,
                        }
                    )
            return out

    if sys.platform == "darwin":
        cg = _get_macos_coregraphics()
        if cg is not None:
            try:
                max_disp = 16
                disp_arr = (ctypes.c_uint32 * max_disp)()
                disp_cnt = ctypes.c_uint32(0)
                main_id = int(cg.CGMainDisplayID())
                if cg.CGGetActiveDisplayList(max_disp, disp_arr, ctypes.byref(disp_cnt)) == 0 and disp_cnt.value > 0:
                    ns_fps_by_id: Dict[int, int] = {}
                    try:
                        from AppKit import NSScreen  # type: ignore

                        for scr in NSScreen.screens() or []:
                            desc = scr.deviceDescription() or {}
                            num = desc.get("NSScreenNumber")
                            if num is not None and hasattr(scr, "maximumFramesPerSecond"):
                                ns_fps_by_id[int(num)] = int(scr.maximumFramesPerSecond())
                    except Exception:
                        pass

                    mac_mons: List[Dict[str, Any]] = []
                    for i in range(int(disp_cnt.value)):
                        did = int(disp_arr[i])
                        rect = cg.CGDisplayBounds(did)
                        x = int(round(rect.origin.x))
                        y = int(round(rect.origin.y))
                        w = int(round(rect.size.width))
                        h = int(round(rect.size.height))
                        if w <= 0 or h <= 0:
                            w = max(1, int(cg.CGDisplayPixelsWide(did)))
                            h = max(1, int(cg.CGDisplayPixelsHigh(did)))
                        hz = ns_fps_by_id.get(did, 0)
                        if hz <= 0 and hasattr(cg, "CGDisplayCopyDisplayMode"):
                            mode_ptr = cg.CGDisplayCopyDisplayMode(did)
                            if mode_ptr:
                                try:
                                    rate = float(cg.CGDisplayModeGetRefreshRate(mode_ptr))
                                    if 24.0 <= rate <= 500.0:
                                        hz = int(round(rate))
                                finally:
                                    if hasattr(cg, "CGDisplayModeRelease"):
                                        cg.CGDisplayModeRelease(mode_ptr)
                        if hz < 24 or hz > 500:
                            hz = 60
                        mac_mons.append(
                            {
                                "cg_display_id": did,
                                "x": x,
                                "y": y,
                                "w": w,
                                "h": h,
                                "hz": hz,
                                "primary": did == main_id,
                            }
                        )
                    mac_mons.sort(key=lambda m: (0 if m["primary"] else 1, m["x"], m["y"]))
                    return [
                        {
                            "id": idx,
                            "cg_display_id": m["cg_display_id"],
                            "name": f"{'主屏幕' if m['primary'] else f'副屏 {idx + 1}'} ({m['w']}×{m['h']} · {m['hz']}Hz)",
                            "x": m["x"],
                            "y": m["y"],
                            "w": m["w"],
                            "h": m["h"],
                            "hz": m["hz"],
                            "primary": m["primary"],
                        }
                        for idx, m in enumerate(mac_mons)
                    ]
            except Exception:
                pass
        return [{"id": 0, "name": "主屏幕 (1440×900 · 60Hz)", "x": 0, "y": 0, "w": 1440, "h": 900, "hz": 60, "primary": True}]

    # Fallback for Linux desktop (detect active refresh rate via xrandr if available)
    linux_hz = 60
    try:
        xr = subprocess.check_output(["xrandr", "--current"], stderr=subprocess.DEVNULL, timeout=1.2).decode(
            "utf-8", errors="ignore"
        )
        for line in xr.splitlines():
            if "*" in line:
                for tok in line.split():
                    if "*" in tok:
                        num_str = tok.replace("*", "").replace("+", "").strip()
                        val = int(round(float(num_str)))
                        if 24 <= val <= 500:
                            linux_hz = max(linux_hz, val)
    except Exception:
        pass
    try:
        im = ImageGrab.grab()
        w, h = im.size
        return [{"id": 0, "name": f"主屏幕 ({w}×{h} · {linux_hz}Hz)", "x": 0, "y": 0, "w": w, "h": h, "hz": linux_hz, "primary": True}]
    except Exception:
        return [{"id": 0, "name": "主屏幕", "x": 0, "y": 0, "w": 1920, "h": 1080, "hz": linux_hz, "primary": True}]


class _MacScreenCaptureKitGrabber:
    """
    In-process 60 FPS macOS ScreenCaptureKit (`SCStream`) GPU screen grabber backed by
    `liblanbridge_sck.dylib`. Eliminates `/usr/sbin/screencapture` disk/PNG bottlenecks
    (jumping from ~6 FPS to 50-60 FPS) while keeping TCC bound directly to `LanBridge.app`.
    """

    def __init__(self):
        self._lib = load_macos_sck_dylib()
        self._buf: Any = None
        self._cap = 0
        self._last_seq = 0
        self._active_cfg: Optional[Tuple[int, int, int, int]] = None

    @property
    def available(self) -> bool:
        return self._lib is not None

    def grab_frame(
        self,
        cg_display_id: int,
        target_w: int,
        target_h: int,
        target_fps: int,
        need_keyframe: bool,
    ) -> Tuple[Optional[Image.Image], bool]:
        """
        Returns `(pil_image_or_None, sck_ok)`.
        `sck_ok == True` with `pil_image == None` means stream is healthy and frame is unchanged.
        `sck_ok == False` means SCStream could not start (e.g. ScreenCapture permission missing).
        """
        if self._lib is None:
            return None, False

        tw = max(64, int(target_w) & ~1)
        th = max(64, int(target_h) & ~1)
        fps = max(5, min(240, int(target_fps)))
        cfg = (int(cg_display_id), tw, th, fps)

        if self._active_cfg != cfg:
            ok = int(self._lib.lb_sck_start(int(cg_display_id), tw, th, fps))
            if ok != 1:
                self._active_cfg = None
                return None, False
            self._active_cfg = cfg
            self._last_seq = 0

        needed = tw * th * 4
        if self._buf is None or self._cap < needed:
            self._buf = (ctypes.c_ubyte * needed)()
            self._cap = needed

        out_w = ctypes.c_int32(0)
        out_h = ctypes.c_int32(0)
        out_seq = ctypes.c_uint64(0)
        query_seq = 0 if need_keyframe else self._last_seq

        rc = int(
            self._lib.lb_sck_grab_bgra(
                self._buf,
                self._cap,
                ctypes.c_uint64(query_seq),
                ctypes.byref(out_w),
                ctypes.byref(out_h),
                ctypes.byref(out_seq),
            )
        )
        if rc == -2:
            real_need = max(needed, int(out_w.value) * int(out_h.value) * 4)
            self._buf = (ctypes.c_ubyte * real_need)()
            self._cap = real_need
            rc = int(
                self._lib.lb_sck_grab_bgra(
                    self._buf,
                    self._cap,
                    ctypes.c_uint64(query_seq),
                    ctypes.byref(out_w),
                    ctypes.byref(out_h),
                    ctypes.byref(out_seq),
                )
            )

        if rc == -1:
            self._active_cfg = None
            return None, False

        if rc == 0:
            # First frame right after stream start may take ~12-20ms to arrive from WindowServer
            if out_seq.value == 0:
                for _ in range(10):
                    time.sleep(0.004)
                    rc = int(
                        self._lib.lb_sck_grab_bgra(
                            self._buf,
                            self._cap,
                            ctypes.c_uint64(0),
                            ctypes.byref(out_w),
                            ctypes.byref(out_h),
                            ctypes.byref(out_seq),
                        )
                    )
                    if rc == 1:
                        break
            if rc != 1:
                return None, True

        w_val = int(out_w.value)
        h_val = int(out_h.value)
        if rc == 1 and w_val > 0 and h_val > 0:
            self._last_seq = int(out_seq.value)
            im = Image.frombuffer("RGB", (w_val, h_val), self._buf, "raw", "BGRX", 0, 1).copy()
            if (w_val, h_val) != (tw, th):
                im = im.resize((tw, th), Image.Resampling.BILINEAR)
            return im, True

        return None, True

    @staticmethod
    def stop_global_stream():
        lib = load_macos_sck_dylib()
        if lib is not None:
            try:
                lib.lb_sck_stop()
            except Exception:
                pass


class _Win32DibCapturer:
    """
    Persistent zero-copy Win32 CreateDIBSection screen grabber + real hardware cursor compositor.
    Avoids per-frame GDI allocations and skips JPEG encoding when screen + cursor are unchanged.
    """

    def __init__(self):
        self._hdc_screen = 0
        self._hdc_mem = 0
        self._hbmp = 0
        self._bits_ptr = ctypes.c_void_p()
        self._buf_arr: Any = None
        self._alloc_size = (0, 0)

    def _ensure_surface(self, target_w: int, target_h: int):
        if (
            self._hdc_screen
            and self._hdc_mem
            and self._hbmp
            and self._alloc_size == (target_w, target_h)
        ):
            return
        self.close()
        self._hdc_screen = user32.GetDC(0)
        self._hdc_mem = gdi32.CreateCompatibleDC(self._hdc_screen)
        gdi32.SetStretchBltMode(self._hdc_mem, COLORONCOLOR)

        bmi = BITMAPINFOHEADER()
        bmi.biSize = ctypes.sizeof(BITMAPINFOHEADER)
        bmi.biWidth = target_w
        bmi.biHeight = -target_h  # Top-down DIB
        bmi.biPlanes = 1
        bmi.biBitCount = 32
        bmi.biCompression = 0
        bmi.biSizeImage = target_w * target_h * 4

        self._bits_ptr = ctypes.c_void_p()
        self._hbmp = gdi32.CreateDIBSection(
            self._hdc_screen,
            ctypes.byref(bmi),
            0,
            ctypes.byref(self._bits_ptr),
            None,
            0,
        )
        if not self._hbmp or not self._bits_ptr.value:
            self.close()
            raise RuntimeError("CreateDIBSection failed")

        gdi32.SelectObject(self._hdc_mem, self._hbmp)
        self._buf_arr = (ctypes.c_ubyte * (target_w * target_h * 4)).from_address(self._bits_ptr.value)
        self._alloc_size = (target_w, target_h)

    def grab_frame(
        self,
        src_x: int,
        src_y: int,
        src_w: int,
        src_h: int,
        target_w: int,
        target_h: int,
        prev_signature: Optional[Tuple[int, int, int]],
    ) -> Tuple[Optional[Image.Image], Tuple[int, int, int]]:
        """
        Capture (src_x, src_y, src_w, src_h) scaled directly into (target_w, target_h).
        Returns (pil_image_or_None_if_unchanged, new_signature).
        """
        self._ensure_surface(target_w, target_h)
        if target_w == src_w and target_h == src_h:
            ok = gdi32.BitBlt(
                self._hdc_mem, 0, 0, target_w, target_h, self._hdc_screen, src_x, src_y, SRCCOPY
            )
        else:
            ok = gdi32.StretchBlt(
                self._hdc_mem,
                0,
                0,
                target_w,
                target_h,
                self._hdc_screen,
                src_x,
                src_y,
                src_w,
                src_h,
                SRCCOPY,
            )
        if not ok:
            # Desktop switched (e.g. UAC / lock transition) — reset DC handle next tick
            self.close()
            raise RuntimeError("GDI Blt failed")

        cur_x, cur_y = self._draw_cursor(src_x, src_y, src_w, src_h, target_w, target_h)

        # Full contiguous SIMD C checksum (~0.6 ms, zero copy) across DIB buffer
        stride_checksum = zlib.adler32(self._buf_arr)
        sig = (stride_checksum, cur_x, cur_y)
        if prev_signature is not None and sig == prev_signature:
            return None, sig

        im = Image.frombuffer("RGB", (target_w, target_h), self._buf_arr, "raw", "BGRX", 0, 1).copy()
        return im, sig

    def _draw_cursor(
        self, src_x: int, src_y: int, src_w: int, src_h: int, target_w: int, target_h: int
    ) -> Tuple[int, int]:
        try:
            ci = CURSORINFO()
            ci.cbSize = ctypes.sizeof(CURSORINFO)
            if not user32.GetCursorInfo(ctypes.byref(ci)):
                return (-1, -1)
            if not (ci.flags & CURSOR_SHOWING) or not ci.hCursor:
                return (-1, -1)

            px, py = int(ci.ptScreenPos.x), int(ci.ptScreenPos.y)
            if not (src_x <= px <= src_x + src_w and src_y <= py <= src_y + src_h):
                return (-1, -1)

            hot_x, hot_y = 0, 0
            ii = ICONINFO()
            if user32.GetIconInfo(ci.hCursor, ctypes.byref(ii)):
                hot_x = int(ii.xHotspot)
                hot_y = int(ii.yHotspot)
                if ii.hbmMask:
                    gdi32.DeleteObject(ii.hbmMask)
                if ii.hbmColor:
                    gdi32.DeleteObject(ii.hbmColor)

            scale_x = target_w / float(max(1, src_w))
            scale_y = target_h / float(max(1, src_h))
            draw_x = int(round((px - src_x - hot_x) * scale_x))
            draw_y = int(round((py - src_y - hot_y) * scale_y))
            cur_w = max(16, int(round(32 * scale_x)))
            cur_h = max(16, int(round(32 * scale_y)))
            user32.DrawIconEx(self._hdc_mem, draw_x, draw_y, ci.hCursor, cur_w, cur_h, 0, 0, DI_NORMAL)
            return (px, py)
        except Exception:
            return (-1, -1)

    def close(self):
        self._buf_arr = None
        if self._hbmp and gdi32:
            try:
                gdi32.DeleteObject(self._hbmp)
            except Exception:
                pass
            self._hbmp = 0
        if self._hdc_mem and gdi32:
            try:
                gdi32.DeleteDC(self._hdc_mem)
            except Exception:
                pass
            self._hdc_mem = 0
        if self._hdc_screen and user32:
            try:
                user32.ReleaseDC(0, self._hdc_screen)
            except Exception:
                pass
            self._hdc_screen = 0
        self._alloc_size = (0, 0)


def capture_monitor_pil(mon: Dict[str, Any], max_width: int = 1280, *, alignment: int = 2) -> Image.Image:
    """
    Capture the whole monitor in a single resize. Alignment affects only the
    model's image, never the remote video, monitor bounds or cursor coordinates.
    """
    src_x = int(mon.get("x", 0))
    src_y = int(mon.get("y", 0))
    src_w = max(64, int(mon.get("w", 1920)))
    src_h = max(64, int(mon.get("h", 1080)))
    if src_w > max_width:
        scale = float(max_width) / float(src_w)
        tw = max(64, int(round(src_w * scale)) & ~1)
        th = max(64, int(round(src_h * scale)) & ~1)
    else:
        tw = max(64, src_w & ~1)
        th = max(64, src_h & ~1)
    if alignment > 2 and min(tw, th) >= 320:
        tw = (tw // alignment) * alignment
        th = round(tw * src_h / src_w / alignment) * alignment

    if sys.platform == "win32" and user32 is not None and gdi32 is not None:
        grabber = _Win32DibCapturer()
        try:
            im, _ = grabber.grab_frame(src_x, src_y, src_w, src_h, tw, th, None)
            if im is not None:
                return im
        finally:
            grabber.close()

    if sys.platform == "darwin":
        mac_grab = _MacScreenCaptureKitGrabber()
        if mac_grab.available:
            cg_id = int(mon.get("cg_display_id", 0))
            for _ in range(4):
                im, sck_ok = mac_grab.grab_frame(cg_id, tw, th, 30, need_keyframe=True)
                if im is not None:
                    return im
                if not sck_ok:
                    break
                time.sleep(0.03)
        # Fallback to macOS screencapture CLI
        tmp_png = os.path.join(tempfile.gettempdir(), f"lb_ai_cap_{os.getpid()}.png")
        try:
            rc = subprocess.call(
                ["/usr/sbin/screencapture", "-x", "-C", "-t", "png", tmp_png],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=3.0,
            )
            if rc == 0 and os.path.isfile(tmp_png):
                with Image.open(tmp_png) as raw_im:
                    rgb = raw_im.convert("RGB")
                    if rgb.size != (tw, th):
                        rgb = rgb.resize((tw, th), Image.Resampling.BILINEAR)
                    return rgb
        finally:
            try:
                if os.path.exists(tmp_png):
                    os.remove(tmp_png)
            except OSError:
                pass

    # Generic PIL ImageGrab fallback (Windows/Linux)
    bbox = (src_x, src_y, src_x + src_w, src_y + src_h) if sys.platform == "win32" else None
    im = (ImageGrab.grab(bbox=bbox, all_screens=True) if bbox else ImageGrab.grab()).convert("RGB")
    if im.size != (tw, th):
        im = im.resize((tw, th), Image.Resampling.BILINEAR)
    return im


def release_ai_capture(active_ws_sessions: int = 0) -> None:
    """Stop on-demand macOS BGRA SCStream after AI task completes if no WS fallback viewer is active."""
    if sys.platform == "darwin" and int(active_ws_sessions) <= 0:
        _MacScreenCaptureKitGrabber.stop_global_stream()


# =============================================================================
# Cross-Platform Mouse / Keyboard / Hotkey Input Injector
# =============================================================================


class HostInputInjector:
    """Hardware-level mouse, keyboard, Unicode text, and system shortcut injector."""

    def __init__(self, write_clipboard_fn: Optional[Callable[[str], bool]] = None):
        self._write_clipboard_fn = write_clipboard_fn
        self._mac_cg = self._load_macos_quartz() if sys.platform == "darwin" else None
        self._mac_pressed_btn: Optional[str] = None
        self._mac_last_click: Tuple[float, int, int, int] = (0.0, -999, -999, 0)
        self._mac_lock = threading.Lock()

    @staticmethod
    def _load_macos_quartz():
        try:
            cg = ctypes.cdll.LoadLibrary(
                "/System/Library/Frameworks/ApplicationServices.framework/ApplicationServices"
            )

            class CGPoint(ctypes.Structure):
                _fields_ = [("x", ctypes.c_double), ("y", ctypes.c_double)]

            cg.CGEventCreateMouseEvent.argtypes = [
                ctypes.c_void_p,
                ctypes.c_uint32,
                CGPoint,
                ctypes.c_uint32,
            ]
            cg.CGEventCreateMouseEvent.restype = ctypes.c_void_p

            cg.CGEventSetIntegerValueField.argtypes = [
                ctypes.c_void_p,
                ctypes.c_uint32,
                ctypes.c_int64,
            ]
            cg.CGEventSetIntegerValueField.restype = None

            # Non-variadic scroll wheel constructor (safe on both Apple Silicon arm64 & Intel x86_64!)
            cg.CGEventCreateScrollWheelEvent2.argtypes = [
                ctypes.c_void_p,
                ctypes.c_uint32,
                ctypes.c_uint32,
                ctypes.c_int32,
                ctypes.c_int32,
                ctypes.c_int32,
            ]
            cg.CGEventCreateScrollWheelEvent2.restype = ctypes.c_void_p

            cg.CGEventCreateKeyboardEvent.argtypes = [
                ctypes.c_void_p,
                ctypes.c_uint16,
                ctypes.c_bool,
            ]
            cg.CGEventCreateKeyboardEvent.restype = ctypes.c_void_p

            cg.CGEventSetFlags.argtypes = [ctypes.c_void_p, ctypes.c_uint64]
            cg.CGEventSetFlags.restype = None

            cg.CGEventKeyboardSetUnicodeString.argtypes = [
                ctypes.c_void_p,
                ctypes.c_ulong,
                ctypes.POINTER(ctypes.c_uint16),
            ]
            cg.CGEventKeyboardSetUnicodeString.restype = None

            cg.CGEventPost.argtypes = [ctypes.c_uint32, ctypes.c_void_p]
            cg.CGEventPost.restype = None

            cg.CFRelease.argtypes = [ctypes.c_void_p]
            cg.CFRelease.restype = None
            return (cg, CGPoint)
        except Exception:
            return None

    # ---------------- Mouse ----------------

    @staticmethod
    def physical_cursor():
        """Read back the physical cursor after aiming, without injecting another event."""
        if sys.platform == "win32" and user32 is not None:
            try:
                point = wintypes.POINT()
                if user32.GetPhysicalCursorPos(ctypes.byref(point)):
                    return point.x, point.y
            except (OSError, AttributeError):
                pass
        return None

    def inject_mouse(self, mon: Dict[str, Any], payload: Dict[str, Any]):
        action = str(payload.get("a") or "")
        nx = max(0.0, min(1.0, float(payload.get("x", 0.5))))
        ny = max(0.0, min(1.0, float(payload.get("y", 0.5))))
        btn = str(payload.get("b") or "left")

        sx, sy = monitor_point(mon, nx, ny)

        if sys.platform == "win32" and user32 is not None:
            self._win_mouse(action, sx, sy, btn, payload)
        elif sys.platform == "darwin" and self._mac_cg is not None:
            self._mac_mouse(action, sx, sy, btn, payload)
        elif sys.platform.startswith("linux"):
            self._linux_mouse(action, sx, sy, btn, payload)

    def _win_mouse(self, action: str, sx: int, sy: int, btn: str, payload: Dict[str, Any]):
        vx = int(user32.GetSystemMetrics(SM_XVIRTUALSCREEN))
        vy = int(user32.GetSystemMetrics(SM_YVIRTUALSCREEN))
        vw = max(2, int(user32.GetSystemMetrics(SM_CXVIRTUALSCREEN)))
        vh = max(2, int(user32.GetSystemMetrics(SM_CYVIRTUALSCREEN)))

        abs_x = _win_absolute(sx, vx, vw)
        abs_y = _win_absolute(sy, vy, vh)
        base_move = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK

        down_flag = {
            "left": MOUSEEVENTF_LEFTDOWN,
            "right": MOUSEEVENTF_RIGHTDOWN,
            "middle": MOUSEEVENTF_MIDDLEDOWN,
        }.get(btn, MOUSEEVENTF_LEFTDOWN)
        up_flag = {
            "left": MOUSEEVENTF_LEFTUP,
            "right": MOUSEEVENTF_RIGHTUP,
            "middle": MOUSEEVENTF_MIDDLEUP,
        }.get(btn, MOUSEEVENTF_LEFTUP)

        events: List[Tuple[int, int, int, int]] = []
        if action == "move":
            events.append((abs_x, abs_y, 0, base_move))
        elif action == "down":
            events.append((abs_x, abs_y, 0, base_move | down_flag))
        elif action == "up":
            events.append((abs_x, abs_y, 0, base_move | up_flag))
        elif action == "click":
            events.append((abs_x, abs_y, 0, base_move | down_flag))
            events.append((abs_x, abs_y, 0, base_move | up_flag))
        elif action == "dblclick":
            events.append((abs_x, abs_y, 0, base_move | down_flag))
            events.append((abs_x, abs_y, 0, base_move | up_flag))
            events.append((abs_x, abs_y, 0, base_move | down_flag))
            events.append((abs_x, abs_y, 0, base_move | up_flag))
        elif action == "wheel":
            dy = int(payload.get("dy", 0))
            dx = int(payload.get("dx", 0))
            events.append((abs_x, abs_y, 0, base_move))
            if dy != 0:
                events.append((0, 0, ctypes.c_ulong(dy & 0xFFFFFFFF).value, MOUSEEVENTF_WHEEL))
            if dx != 0:
                events.append((0, 0, ctypes.c_ulong(dx & 0xFFFFFFFF).value, MOUSEEVENTF_HWHEEL))

        if not events:
            return
        arr = (INPUT * len(events))()
        for idx, (mx, my, mdata, flags) in enumerate(events):
            arr[idx].type = INPUT_MOUSE
            arr[idx].u.mi = MOUSEINPUT(mx, my, mdata, flags, 0, 0)
        _send_windows_input(arr, len(events))

    def _mac_mouse(self, action: str, sx: int, sy: int, btn: str, payload: Dict[str, Any]):
        cg, CGPoint = self._mac_cg
        pt = CGPoint(float(sx), float(sy))

        # Event types: LeftDown=1, LeftUp=2, RightDown=3, RightUp=4, Moved=5,
        # LeftDragged=6, RightDragged=7, OtherDown=25, OtherUp=26, OtherDragged=27
        if btn == "right":
            down_t, up_t, btn_num = 3, 4, 1
        elif btn == "middle":
            down_t, up_t, btn_num = 25, 26, 2
        else:
            down_t, up_t, btn_num = 1, 2, 0

        def _post(ev_type: int, b_num: int = btn_num, click_state: int = 0):
            ev = cg.CGEventCreateMouseEvent(None, ev_type, pt, b_num)
            if ev:
                if click_state > 0:
                    # kCGMouseEventClickState == 1
                    cg.CGEventSetIntegerValueField(ev, 1, int(click_state))
                cg.CGEventPost(0, ev)
                cg.CFRelease(ev)

        with self._mac_lock:
            if action == "move":
                if self._mac_pressed_btn == "left":
                    _post(6, 0)
                elif self._mac_pressed_btn == "right":
                    _post(7, 1)
                elif self._mac_pressed_btn == "middle":
                    _post(27, 2)
                else:
                    _post(5, 0)
            elif action == "down":
                now = time.monotonic()
                last_ts, lx, ly, lcnt = self._mac_last_click
                if (now - last_ts) < 0.45 and abs(sx - lx) <= 8 and abs(sy - ly) <= 8:
                    cnt = (lcnt % 3) + 1
                else:
                    cnt = 1
                self._mac_last_click = (now, sx, sy, cnt)
                self._mac_pressed_btn = btn
                _post(down_t, btn_num, cnt)
            elif action == "up":
                cnt = max(1, self._mac_last_click[3])
                self._mac_pressed_btn = None
                _post(up_t, btn_num, cnt)
            elif action == "click":
                now = time.monotonic()
                last_ts, lx, ly, lcnt = self._mac_last_click
                if (now - last_ts) < 0.45 and abs(sx - lx) <= 8 and abs(sy - ly) <= 8:
                    cnt = (lcnt % 3) + 1
                else:
                    cnt = 1
                self._mac_last_click = (now, sx, sy, cnt)
                self._mac_pressed_btn = None
                _post(5, 0)
                _post(down_t, btn_num, cnt)
                _post(up_t, btn_num, cnt)
            elif action == "dblclick":
                self._mac_pressed_btn = None
                self._mac_last_click = (0.0, sx, sy, 0)
                _post(5, 0)
                _post(down_t, btn_num, 1)
                _post(up_t, btn_num, 1)
                _post(down_t, btn_num, 2)
                _post(up_t, btn_num, 2)
            elif action == "wheel":
                dy = int(payload.get("dy", 0))
                dx = int(payload.get("dx", 0))
                _post(5, 0)
                px_y = int(round(dy * 0.45))
                px_x = int(round(dx * 0.45))
                if px_y != 0 or px_x != 0:
                    # units=0 (kCGScrollEventUnitPixel), wheelCount=2
                    ev = cg.CGEventCreateScrollWheelEvent2(None, 0, 2, px_y, px_x, 0)
                    if ev:
                        cg.CGEventPost(0, ev)
                        cg.CFRelease(ev)

    def _linux_mouse(self, action: str, sx: int, sy: int, btn: str, payload: Dict[str, Any]):
        btn_code = {"left": "1", "middle": "2", "right": "3"}.get(btn, "1")
        try:
            if action == "move":
                subprocess.Popen(["xdotool", "mousemove", str(sx), str(sy)])
            elif action == "click":
                subprocess.Popen(["xdotool", "mousemove", str(sx), str(sy), "click", btn_code])
            elif action == "dblclick":
                subprocess.Popen(
                    ["xdotool", "mousemove", str(sx), str(sy), "click", "--repeat", "2", btn_code]
                )
            elif action == "down":
                subprocess.Popen(["xdotool", "mousemove", str(sx), str(sy), "mousedown", btn_code])
            elif action == "up":
                subprocess.Popen(["xdotool", "mousemove", str(sx), str(sy), "mouseup", btn_code])
            elif action == "wheel":
                for axis, positive, negative in (("dy", "4", "5"), ("dx", "7", "6")):
                    delta = int(payload.get(axis, 0))
                    if delta:
                        ticks = str(min(12, max(1, round(abs(delta) / 120))))
                        subprocess.Popen(["xdotool", "mousemove", str(sx), str(sy), "click", "--repeat",
                                          ticks, "--delay", "15", positive if delta > 0 else negative])
        except Exception:
            pass

    # ---------------- Keyboard & Text & System Hotkeys ----------------

    def inject_key(self, payload: Dict[str, Any]):
        if sys.platform == "darwin" and self._mac_cg is not None:
            self._mac_key(payload)
            return
        if sys.platform != "win32" or user32 is None:
            return
        action = str(payload.get("a") or "tap")
        key_raw = str(payload.get("k") or "")
        mods: List[str] = [str(m).lower() for m in (payload.get("mods") or [])]

        key_lower = key_raw.lower()
        vk = WIN_VK_MAP.get(key_lower)
        if vk is None and len(key_raw) == 1:
            # Single printable character without modifier -> send direct Unicode; with modifier -> VkKeyScanW
            if not mods and action in ("tap", "down"):
                self.inject_text(key_raw)
                return
            scan_res = user32.VkKeyScanW(ord(key_raw))
            if scan_res != -1:
                vk = scan_res & 0xFF

        if vk is None:
            return

        mod_vks = []
        for m in mods:
            mvk = WIN_VK_MAP.get(m)
            if mvk and mvk != vk and mvk not in mod_vks:
                mod_vks.append(mvk)

        seq: List[Tuple[int, bool]] = []
        if action == "down":
            seq.append((vk, False))
        elif action == "up":
            seq.append((vk, True))
        else:
            for mvk in mod_vks:
                seq.append((mvk, False))
            seq.append((vk, False))
            seq.append((vk, True))
            for mvk in reversed(mod_vks):
                seq.append((mvk, True))

        self._send_win_vk_sequence(seq)

    def _mac_send_key_combo(self, vk: int, flags: int = 0, action: str = "tap"):
        if self._mac_cg is None:
            return
        cg, _ = self._mac_cg
        steps: List[bool] = []
        if action == "down":
            steps = [True]
        elif action == "up":
            steps = [False]
        else:
            steps = [True, False]

        with self._mac_lock:
            for is_down in steps:
                ev = cg.CGEventCreateKeyboardEvent(None, int(vk) & 0xFFFF, bool(is_down))
                if ev:
                    cg.CGEventSetFlags(ev, int(flags) if is_down else 0)
                    cg.CGEventPost(0, ev)
                    cg.CFRelease(ev)

    def _mac_key(self, payload: Dict[str, Any]):
        action = str(payload.get("a") or "tap")
        key_raw = str(payload.get("k") or "")
        mods_set = {str(m).lower() for m in (payload.get("mods") or [])}
        if not key_raw:
            return

        key_lower = key_raw.lower()
        # Ignore standalone modifier keydowns; modifiers are attached as CGEventFlags on the chord
        if key_lower in ("shift", "control", "ctrl", "alt", "option", "meta", "win", "os", "command"):
            return

        non_shift_mods = mods_set - {"shift"}
        # Single printable character without Command/Ctrl/Alt -> type exact Unicode glyph directly!
        if len(key_raw) == 1 and not non_shift_mods and key_raw not in (" ", "\t", "\r", "\n"):
            if action in ("tap", "down"):
                self._mac_unicode_text(key_raw)
            return

        vk = MAC_VK_MAP.get(key_lower)
        if vk is None:
            if len(key_raw) == 1 and action in ("tap", "down"):
                self._mac_unicode_text(key_raw)
            return

        flags = 0
        if "shift" in mods_set:
            flags |= K_CG_EVENT_FLAG_SHIFT
        if "alt" in mods_set or "option" in mods_set:
            flags |= K_CG_EVENT_FLAG_ALTERNATE
        if "meta" in mods_set or "command" in mods_set or "win" in mods_set:
            flags |= K_CG_EVENT_FLAG_COMMAND
        if "ctrl" in mods_set or "control" in mods_set:
            # Ergonomic Windows->Mac bridge: Ctrl+C/V/X/Z/A/S/F/W/T/R without Shift triggers Command
            if (
                key_lower in MAC_CTRL_TO_CMD_KEYS
                and "shift" not in mods_set
                and "meta" not in mods_set
            ):
                flags |= K_CG_EVENT_FLAG_COMMAND
            else:
                flags |= K_CG_EVENT_FLAG_CONTROL

        self._mac_send_key_combo(vk, flags=flags, action=action)

    def _mac_unicode_text(self, text: str):
        if not text or self._mac_cg is None:
            return
        cg, _ = self._mac_cg
        # Split on newlines so Enter triggers actual Return key events
        parts = text.replace("\r\n", "\n").replace("\r", "\n").split("\n")
        for idx, segment in enumerate(parts):
            if segment:
                utf16_bytes = segment.encode("utf-16-le")
                total_units = len(utf16_bytes) // 2
                # Chunk into 16 UTF-16 code units per CGEvent (Apple Quartz limit is ~20 UniChars/event)
                offset = 0
                with self._mac_lock:
                    while offset < total_units:
                        chunk_len = min(16, total_units - offset)
                        arr = (ctypes.c_uint16 * chunk_len).from_buffer_copy(
                            utf16_bytes[offset * 2 : (offset + chunk_len) * 2]
                        )
                        for is_down in (True, False):
                            ev = cg.CGEventCreateKeyboardEvent(None, 0, is_down)
                            if ev:
                                cg.CGEventSetFlags(ev, 0)
                                cg.CGEventKeyboardSetUnicodeString(ev, chunk_len, arr)
                                cg.CGEventPost(0, ev)
                                cg.CFRelease(ev)
                        offset += chunk_len
            if idx < len(parts) - 1:
                self._mac_send_key_combo(0x24, flags=0, action="tap")

    def inject_text(self, text: str, via_clipboard_paste: bool = False):
        if not text:
            return
        if via_clipboard_paste and self._write_clipboard_fn is not None:
            try:
                if self._write_clipboard_fn(text):
                    time.sleep(0.04)
                    self.inject_hotkey("ctrl_v")
                    return
            except PermissionError:
                raise
            except Exception:
                pass

        if sys.platform == "darwin" and self._mac_cg is not None:
            self._mac_unicode_text(text)
            return

        if sys.platform != "win32" or user32 is None:
            return

        # Send UTF-16 code units via KEYEVENTF_UNICODE (supports Chinese, emoji surrogate pairs, symbols)
        utf16_units = text.encode("utf-16-le")
        count = len(utf16_units) // 2
        if count <= 0:
            return
        arr = (INPUT * (count * 2))()
        out_idx = 0
        for i in range(count):
            code_unit = struct.unpack_from("<H", utf16_units, i * 2)[0]
            if code_unit == 0x000D:
                continue
            if code_unit == 0x000A:
                # Enter key for newlines
                arr[out_idx].type = INPUT_KEYBOARD
                arr[out_idx].u.ki = KEYBDINPUT(0x0D, 0, 0, 0, 0)
                out_idx += 1
                arr[out_idx].type = INPUT_KEYBOARD
                arr[out_idx].u.ki = KEYBDINPUT(0x0D, 0, KEYEVENTF_KEYUP, 0, 0)
                out_idx += 1
            else:
                arr[out_idx].type = INPUT_KEYBOARD
                arr[out_idx].u.ki = KEYBDINPUT(0, code_unit, KEYEVENTF_UNICODE, 0, 0)
                out_idx += 1
                arr[out_idx].type = INPUT_KEYBOARD
                arr[out_idx].u.ki = KEYBDINPUT(
                    0, code_unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP, 0, 0
                )
                out_idx += 1
        if out_idx > 0:
            _send_windows_input(arr, out_idx)

    def inject_hotkey(self, hotkey_id: str):
        hid = (hotkey_id or "").lower()
        if sys.platform == "darwin" and self._mac_cg is not None:
            mac_combos: Dict[str, Tuple[int, int]] = {
                "ctrl_c": (0x08, K_CG_EVENT_FLAG_COMMAND),
                "ctrl_v": (0x09, K_CG_EVENT_FLAG_COMMAND),
                "ctrl_x": (0x07, K_CG_EVENT_FLAG_COMMAND),
                "ctrl_z": (0x06, K_CG_EVENT_FLAG_COMMAND),
                "ctrl_a": (0x00, K_CG_EVENT_FLAG_COMMAND),
                "alt_tab": (0x30, K_CG_EVENT_FLAG_COMMAND),
                "win": (0x7E, K_CG_EVENT_FLAG_CONTROL),  # Mission Control (Ctrl + Up)
                "win_d": (0x67, 0),  # Show Desktop (F11)
                "task_mgr": (0x35, K_CG_EVENT_FLAG_COMMAND | K_CG_EVENT_FLAG_ALTERNATE),  # Cmd+Opt+Esc
                "alt_f4": (0x0C, K_CG_EVENT_FLAG_COMMAND),  # Cmd+Q
                "lock": (0x0C, K_CG_EVENT_FLAG_COMMAND | K_CG_EVENT_FLAG_CONTROL),  # Ctrl+Cmd+Q
                "esc": (0x35, 0),
            }
            combo = mac_combos.get(hid)
            if combo:
                self._mac_send_key_combo(combo[0], flags=combo[1], action="tap")
            return

        if sys.platform != "win32" or user32 is None:
            return
        if hid == "lock":
            try:
                user32.LockWorkStation()
            except Exception:
                pass
            return

        combos: Dict[str, List[int]] = {
            "win": [0x5B],
            "alt_tab": [0x12, 0x09],
            "win_d": [0x5B, 0x44],
            "task_mgr": [0x11, 0x10, 0x1B],  # Ctrl + Shift + Esc
            "ctrl_c": [0x11, 0x43],
            "ctrl_v": [0x11, 0x56],
            "ctrl_x": [0x11, 0x58],
            "ctrl_z": [0x11, 0x5A],
            "ctrl_a": [0x11, 0x41],
            "alt_f4": [0x12, 0x73],
            "esc": [0x1B],
        }
        vks = combos.get(hid)
        if not vks:
            return
        seq: List[Tuple[int, bool]] = [(vk, False) for vk in vks] + [
            (vk, True) for vk in reversed(vks)
        ]
        self._send_win_vk_sequence(seq)

    def inject_drag(
        self,
        mon: Dict[str, Any],
        nx1: float,
        ny1: float,
        nx2: float,
        ny2: float,
        button: str = "left",
        steps: int = 8,
    ):
        """Smoothly drag from normalized (nx1, ny1) to (nx2, ny2) so OS drag thresholds register."""
        self.inject_mouse(mon, {"a": "move", "x": nx1, "y": ny1, "b": button})
        time.sleep(0.02)
        self.inject_mouse(mon, {"a": "down", "x": nx1, "y": ny1, "b": button})
        n_steps = max(3, int(steps))
        for i in range(1, n_steps + 1):
            t = i / float(n_steps)
            cx = nx1 + (nx2 - nx1) * t
            cy = ny1 + (ny2 - ny1) * t
            time.sleep(0.018)
            self.inject_mouse(mon, {"a": "move", "x": cx, "y": cy, "b": button})
        time.sleep(0.02)
        self.inject_mouse(mon, {"a": "up", "x": nx2, "y": ny2, "b": button})

    def inject_combo(self, keys: List[str]):
        """
        Execute an arbitrary key or chord produced by an AI Computer Use model,
        e.g. ['cmd', 'space'], ['ctrl', 'l'], ['win'], ['enter'], ['alt', 'tab'].
        """
        cleaned = [str(k).strip().lower() for k in (keys or []) if str(k).strip()]
        if not cleaned:
            return
        alias_map = {
            "cmd": "meta",
            "command": "meta",
            "super": "meta",
            "win": "meta",
            "windows": "meta",
            "control": "ctrl",
            "option": "alt",
            "opt": "alt",
            "esc": "escape",
            "return": "enter",
            "pgup": "pageup",
            "pgdn": "pagedown",
            "spacebar": "space",
        }
        norm = [alias_map.get(k, k) for k in cleaned]

        # Single standalone Windows/Command key press
        if norm == ["meta"]:
            self.inject_hotkey("win")
            return
        if norm == ["alt", "tab"] or norm == ["meta", "tab"]:
            self.inject_hotkey("alt_tab")
            return

        mod_names = {"ctrl", "shift", "alt", "meta"}
        mods = [k for k in norm if k in mod_names]
        non_mods = [k for k in norm if k not in mod_names]
        if not non_mods:
            return
        main_key = " " if non_mods[-1] == "space" else non_mods[-1]
        if sys.platform.startswith("linux"):
            # Pass only recognized key names to the existing X11 input backend.
            names = {"tab": "Tab", "left": "Left", "right": "Right", "home": "Home", "end": "End",
                     "up": "Up", "down": "Down", "=": "equal", "-": "minus", " ": "space",
                     "escape": "Escape", "enter": "Return", "backspace": "BackSpace"}
            key = names.get(main_key, main_key if re.fullmatch("[a-z0-9]", main_key) else "")
            if not key:
                raise ValueError("Linux 不支持该快捷键")
            chord = "+".join(["super" if m == "meta" else m for m in mods] + [key])
            subprocess.run(["xdotool", "key", chord], check=True, timeout=2)
            return
        self.inject_key({"a": "tap", "k": main_key, "mods": mods})

    def _send_win_vk_sequence(self, seq: List[Tuple[int, bool]]):
        if not seq or user32 is None:
            return
        arr = (INPUT * len(seq))()
        for idx, (vk, is_up) in enumerate(seq):
            flags = KEYEVENTF_KEYUP if is_up else 0
            if vk in EXTENDED_VKS:
                flags |= KEYEVENTF_EXTENDEDKEY
            scan = int(user32.MapVirtualKeyW(vk, 0)) & 0xFF
            arr[idx].type = INPUT_KEYBOARD
            arr[idx].u.ki = KEYBDINPUT(vk, scan, flags, 0, 0)
        _send_windows_input(arr, len(seq))


def _send_windows_input(events, count):
    sent = user32.SendInput(count, ctypes.byref(events), ctypes.sizeof(INPUT))
    if sent != count:
        raise PermissionError(f"Windows 仅接收了 {sent}/{count} 个输入事件，请检查窗口权限或系统提示")


# =============================================================================
# Minimalist Zero-Dependency RFC 6455 WebSocket Transport (Same Port 8787)
# =============================================================================


class RawWebSocket:
    """Thread-safe RFC 6455 server-side WebSocket wrapper over a raw TCP socket."""

    def __init__(self, sock: socket.socket):
        self.sock = sock
        self._send_lock = threading.Lock()
        self.closed = False
        try:
            self.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            self.sock.settimeout(35.0)
        except Exception:
            pass

    def _recv_exact(self, n: int) -> bytes:
        buf = bytearray()
        while len(buf) < n:
            chunk = self.sock.recv(n - len(buf))
            if not chunk:
                raise ConnectionError("WebSocket EOF")
            buf.extend(chunk)
        return bytes(buf)

    def recv_frame(self) -> Tuple[int, bytes]:
        """Read and unmask next client WebSocket frame; handles Ping/Close automatically."""
        while True:
            hdr = self._recv_exact(2)
            b0, b1 = hdr[0], hdr[1]
            opcode = b0 & 0x0F
            masked = bool(b1 & 0x80)
            length = b1 & 0x7F
            if length == 126:
                length = struct.unpack("!H", self._recv_exact(2))[0]
            elif length == 127:
                length = struct.unpack("!Q", self._recv_exact(8))[0]
            if length > 4 * 1024 * 1024:
                raise ValueError("Client WebSocket frame too large")

            mask_key = self._recv_exact(4) if masked else b""
            payload = bytearray(self._recv_exact(length)) if length > 0 else bytearray()
            if masked and payload:
                for i in range(len(payload)):
                    payload[i] ^= mask_key[i & 3]
            raw = bytes(payload)

            if opcode == 0x8:  # Close
                self.close()
                raise ConnectionError("Client closed WebSocket")
            if opcode == 0x9:  # Ping -> Pong
                self._send_frame(0xA, raw)
                continue
            if opcode == 0xA:  # Pong
                continue
            return opcode, raw

    def send_json(self, obj: Dict[str, Any]):
        data = json.dumps(obj, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        self._send_frame(0x1, data)

    def send_binary(self, payload: bytes):
        self._send_frame(0x2, payload)

    def _send_frame(self, opcode: int, payload: bytes):
        if self.closed:
            return
        n = len(payload)
        first = 0x80 | (opcode & 0x0F)
        if n < 126:
            header = struct.pack("!BB", first, n)
        elif n < 65536:
            header = struct.pack("!BBH", first, 126, n)
        else:
            header = struct.pack("!BBQ", first, 127, n)

        with self._send_lock:
            if self.closed:
                return
            try:
                self.sock.sendall(header + payload)
            except Exception:
                self.closed = True
                raise

    def close(self):
        if self.closed:
            return
        self.closed = True
        try:
            self.sock.close()
        except Exception:
            pass


# =============================================================================
# Native Rust DXGI + H.264 + WebRTC Sidecar Supervisor
# =============================================================================


class RustRtcSidecar:
    """
    Supervises the native 60 FPS WebRTC H.264 engine over loopback `127.0.0.1:18789`:
      - Windows: `lanbridge-rtc.exe` sidecar (DXGI zero-copy GPU + Media Foundation H.264 + WebRTC UDP)
      - macOS  : in-process `liblanbridge_rtc_lib.dylib` + `liblanbridge_sck.dylib`
                 (ScreenCaptureKit zero-copy NV12 + VideoToolbox hardware H.264 + WebRTC UDP,
                  running in-process so 100% of TCC permissions bind to `LanBridge.app`!)
    """

    def __init__(
        self,
        ctrl_port: int = 18789,
        udp_port: int = 18788,
        injector: Optional[HostInputInjector] = None,
        get_capture_backend_fn: Optional[Callable[[], str]] = None,
    ):
        self.ctrl_port = ctrl_port
        self.udp_port = udp_port
        self._injector = injector
        self._get_capture_backend_fn = get_capture_backend_fn
        self._running_backend: str = ""
        self._lock = threading.Lock()
        self._proc: Optional[subprocess.Popen] = None
        self._mac_rtc_lib: Any = None
        self._mac_cb_refs: List[Any] = []
        self._mac_inproc_started = False
        self._opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        atexit.register(self.stop)

    @staticmethod
    def find_binary() -> Optional[str]:
        exe_name = "lanbridge-rtc.exe" if sys.platform == "win32" else "lanbridge-rtc"
        res_dir = get_resource_dir()
        here = get_app_dir()
        candidates = [
            os.path.join(res_dir, "bin", exe_name),
            os.path.join(res_dir, exe_name),
            os.path.join(here, "bin", exe_name),
            os.path.join(here, "native", "rust-rtc", "target", "release", exe_name),
            os.path.join(here, "rust-rtc", "target", "release", exe_name),
        ]
        for p in candidates:
            if os.path.isfile(p):
                return p
        return None

    @staticmethod
    def find_macos_rtc_dylib() -> Optional[str]:
        if sys.platform != "darwin":
            return None
        res_dir = get_resource_dir()
        exe_dir = os.path.dirname(os.path.abspath(sys.executable))
        here = get_app_dir()
        for dylib_name in ("liblanbridge_rtc_lib.dylib", "liblanbridge_rtc.dylib"):
            for p in (
                os.path.join(res_dir, "bin", dylib_name),
                os.path.join(res_dir, dylib_name),
                os.path.join(exe_dir, dylib_name),
                os.path.join(here, "bin", dylib_name),
                os.path.join(here, "native", "rust-rtc", "target", "release", dylib_name),
                os.path.join(here, "rust-rtc", "target", "release", dylib_name),
            ):
                if os.path.isfile(p):
                    return p
        return None

    def is_available(self) -> bool:
        if sys.platform == "darwin":
            sck = load_macos_sck_dylib()
            return (
                self.find_macos_rtc_dylib() is not None
                and sck is not None
                and hasattr(sck, "lb_h264_start")
            )
        return self.find_binary() is not None

    def _health_ok(self) -> bool:
        try:
            with self._opener.open(
                f"http://127.0.0.1:{self.ctrl_port}/health", timeout=0.45
            ) as resp:
                return resp.status == 200
        except Exception:
            return False

    def _ensure_started_macos_inproc(self) -> bool:
        if self._health_ok():
            return True
        sck_lib = load_macos_sck_dylib()
        rtc_path = self.find_macos_rtc_dylib()
        if sck_lib is None or not rtc_path or not hasattr(sck_lib, "lb_h264_start"):
            return False

        with self._lock:
            if self._health_ok():
                return True
            if not self._mac_inproc_started:
                try:
                    rtc_lib = ctypes.CDLL(rtc_path)
                    EnumMonsFn = ctypes.CFUNCTYPE(
                        ctypes.c_int32, ctypes.POINTER(ctypes.c_ubyte), ctypes.c_int32
                    )
                    InputJsonFn = ctypes.CFUNCTYPE(
                        None, ctypes.c_int32, ctypes.POINTER(ctypes.c_ubyte), ctypes.c_int32
                    )

                    def _on_enum_mons(dst_buf, dst_cap) -> int:
                        try:
                            raw = json.dumps(list_host_monitors(), ensure_ascii=False).encode("utf-8")
                            if len(raw) <= int(dst_cap):
                                ctypes.memmove(dst_buf, raw, len(raw))
                                return len(raw)
                        except Exception:
                            pass
                        return 0

                    def _on_input_json(monitor_id: int, json_ptr, json_len: int) -> None:
                        if self._injector is None or int(json_len) <= 0:
                            return
                        try:
                            raw = ctypes.string_at(json_ptr, int(json_len))
                            msg = json.loads(raw.decode("utf-8"))
                            mtype = msg.get("t")
                            if mtype == "mouse":
                                mons = list_host_monitors()
                                target_mon = next(
                                    (m for m in mons if m["id"] == int(monitor_id)),
                                    mons[0] if mons else {"x": 0, "y": 0, "w": 1440, "h": 900},
                                )
                                self._injector.inject_mouse(target_mon, msg)
                            elif mtype == "key":
                                self._injector.inject_key(msg)
                            elif mtype == "text":
                                self._injector.inject_text(
                                    str(msg.get("v") or ""),
                                    via_clipboard_paste=bool(msg.get("paste", False)),
                                )
                            elif mtype == "hotkey":
                                self._injector.inject_hotkey(str(msg.get("id") or ""))
                        except Exception:
                            pass

                    cb_enum = EnumMonsFn(_on_enum_mons)
                    cb_input = InputJsonFn(_on_input_json)
                    self._mac_cb_refs = [cb_enum, cb_input]

                    ptr_start = ctypes.cast(sck_lib.lb_h264_start, ctypes.c_void_p).value
                    ptr_pop = ctypes.cast(sck_lib.lb_h264_pop_packet, ctypes.c_void_p).value
                    ptr_idr = ctypes.cast(sck_lib.lb_h264_request_idr, ctypes.c_void_p).value
                    ptr_stop = ctypes.cast(sck_lib.lb_h264_stop, ctypes.c_void_p).value

                    rtc_lib.lb_rtc_start_macos_inproc.argtypes = [
                        ctypes.c_uint16,
                        ctypes.c_uint16,
                        ctypes.c_void_p,
                        ctypes.c_void_p,
                        ctypes.c_void_p,
                        ctypes.c_void_p,
                        EnumMonsFn,
                        InputJsonFn,
                    ]
                    rtc_lib.lb_rtc_start_macos_inproc.restype = ctypes.c_int32

                    rc = int(
                        rtc_lib.lb_rtc_start_macos_inproc(
                            int(self.ctrl_port),
                            int(self.udp_port),
                            ptr_start,
                            ptr_pop,
                            ptr_idr,
                            ptr_stop,
                            cb_enum,
                            cb_input,
                        )
                    )
                    if rc != 1:
                        return False
                    self._mac_rtc_lib = rtc_lib
                    self._mac_inproc_started = True
                except Exception:
                    return False

            deadline = time.monotonic() + 3.0
            while time.monotonic() < deadline:
                if self._health_ok():
                    return True
                time.sleep(0.05)
            return self._health_ok()

    def _desired_backend(self) -> str:
        raw = "auto"
        if self._get_capture_backend_fn is not None:
            try:
                raw = str(self._get_capture_backend_fn() or "auto")
            except Exception:
                raw = "auto"
        norm = raw.strip().lower()
        return norm if norm in ("auto", "wgc", "dxgi") else "auto"

    def ensure_started(self) -> bool:
        if sys.platform == "darwin":
            return self._ensure_started_macos_inproc()
        bin_path = self.find_binary()
        if not bin_path:
            return False
        desired = self._desired_backend()
        if self._health_ok() and self._running_backend == desired:
            return True

        with self._lock:
            if self._health_ok() and self._running_backend == desired:
                return True
            if self._proc is not None and self._proc.poll() is None:
                try:
                    self._proc.terminate()
                    self._proc.wait(timeout=1.5)
                except Exception:
                    try:
                        self._proc.kill()
                    except Exception:
                        pass
                self._proc = None
                self._running_backend = ""

            env = os.environ.copy()
            env["LANBRIDGE_RTC_CTRL_PORT"] = str(self.ctrl_port)
            env["LANBRIDGE_RTC_UDP_PORT"] = str(self.udp_port)
            env["LANBRIDGE_CAPTURE_BACKEND"] = desired
            try:
                self._proc = subprocess.Popen(
                    [bin_path],
                    env=env,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
                )
            except Exception:
                self._proc = None
                return False

            deadline = time.monotonic() + 3.0
            while time.monotonic() < deadline:
                if self._health_ok():
                    self._running_backend = desired
                    return True
                if self._proc.poll() is not None:
                    break
                time.sleep(0.06)
            ok = self._health_ok()
            if ok:
                self._running_backend = desired
            return ok

    def negotiate_offer(self, payload: Dict[str, Any]) -> Dict[str, Any]:
        if not self.ensure_started():
            raise RuntimeError("Rust WebRTC 加速内核未能启动")
        raw = json.dumps(payload).encode("utf-8")
        req = urllib.request.Request(
            f"http://127.0.0.1:{self.ctrl_port}/offer",
            data=raw,
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with self._opener.open(req, timeout=5.0) as resp:
            return json.loads(resp.read().decode("utf-8"))

    def stop(self):
        if sys.platform == "darwin":
            sck = load_macos_sck_dylib()
            if sck is not None and hasattr(sck, "lb_h264_stop"):
                try:
                    sck.lb_h264_stop()
                except Exception:
                    pass
        with self._lock:
            if self._proc is not None and self._proc.poll() is None:
                try:
                    self._proc.terminate()
                    self._proc.wait(timeout=1.5)
                except Exception:
                    try:
                        self._proc.kill()
                    except Exception:
                        pass
            self._proc = None


# =============================================================================
# Remote Desktop Session Manager (PIN Auth + Demand-Driven 0% Idle Capture)
# =============================================================================


class RemoteDesktopManager:
    """
    Coordinates PIN authentication, brute-force protection, and demand-driven WebSocket
    remote control sessions. Uses 0% CPU and 0 RAM frames when no viewer is connected.
    """

    def __init__(self, db, write_clipboard_fn: Optional[Callable[[str], bool]] = None):
        self.db = db
        try:
            self._secret = db.get_or_create_remote_secret()
        except Exception:
            self._secret = secrets.token_bytes(32)
        self._auth_lock = threading.Lock()
        self._failed_attempts: Dict[str, List[float]] = {}
        self._active_sessions = 0
        self._sessions_lock = threading.Lock()
        self.injector = HostInputInjector(write_clipboard_fn=write_clipboard_fn)
        self.sidecar = RustRtcSidecar(
            injector=self.injector,
            get_capture_backend_fn=lambda: self.db.get_settings().get("capture_backend", "auto"),
        )

    def apply_capture_backend(self, mode: str) -> str:
        saved = self.db.set_capture_backend(mode)
        # Restart sidecar only if currently running; otherwise next remote session picks it up.
        if sys.platform == "win32" and self.sidecar._health_ok():
            try:
                self.sidecar.stop()
            except Exception:
                pass
        return saved

    @property
    def active_count(self) -> int:
        with self._sessions_lock:
            return self._active_sessions

    def get_public_status(self) -> Dict[str, Any]:
        settings = self.db.get_settings()
        enabled = bool(settings.get("remote_control_enabled", True))
        pin = str(self.db.get_remote_pin() or "")
        rtc_ok = self.sidecar.is_available()
        all_mons = list_host_monitors()
        monitors = [m for m in all_mons if m["id"] >= 0] if rtc_ok else all_mons
        sck_ok = sys.platform == "darwin" and load_macos_sck_dylib() is not None
        if rtc_ok:
            engine_name = (
                "mac-webrtc-videotoolbox-h264"
                if sys.platform == "darwin"
                else "rust-webrtc-h264"
            )
        else:
            engine_name = "mac-sck-60fps" if sck_ok else "ws-dirty-jpeg"
        return {
            "enabled": enabled,
            "pin_required": bool(pin),
            "platform": sys.platform,
            "webrtc_available": rtc_ok,
            "engine": engine_name,
            "capture_backend": settings.get("capture_backend", "auto"),
            "screen_permission": macos_has_screen_capture_access(),
            "input_permission": macos_has_accessibility_access(),
            "monitors": monitors,
            "active_sessions": self.active_count,
        }

    def issue_token(self, pin: str) -> str:
        """Create an HMAC-signed token invalidated automatically whenever the host PIN changes."""
        exp = int(time.time()) + 30 * 86400  # 30 days on trusted browser unless PIN changes
        payload = f"{exp}"
        key = hashlib.sha256(self._secret + f":{pin}".encode("utf-8")).digest()
        sig = hmac.new(key, payload.encode("ascii"), hashlib.sha256).hexdigest()
        return f"{exp}.{sig}"

    def verify_token(self, token: str) -> bool:
        settings = self.db.get_settings()
        if not settings.get("remote_control_enabled", True):
            return False
        pin = str(self.db.get_remote_pin() or "")
        if not pin:
            return True
        if not token or "." not in token:
            return False
        exp_str, sig = token.split(".", 1)
        try:
            exp = int(exp_str)
        except ValueError:
            return False
        if exp < int(time.time()):
            return False
        key = hashlib.sha256(self._secret + f":{pin}".encode("utf-8")).digest()
        expected = hmac.new(key, exp_str.encode("ascii"), hashlib.sha256).hexdigest()
        return hmac.compare_digest(sig, expected)

    def authenticate_pin(self, client_ip: str, candidate_pin: str) -> Tuple[bool, str, str]:
        """Returns (ok, token_or_empty, error_message)."""
        settings = self.db.get_settings()
        if not settings.get("remote_control_enabled", True):
            return False, "", "宿主机已在桌面设置中关闭网页远程控制"

        now = time.time()
        with self._auth_lock:
            hist = [t for t in self._failed_attempts.get(client_ip, []) if now - t < 30.0]
            if len(hist) >= 5:
                self._failed_attempts[client_ip] = hist
                return False, "", "PIN 尝试过于频繁，请等待 30 秒后再试"

            real_pin = str(self.db.get_remote_pin() or "")
            if not real_pin:
                return True, self.issue_token(""), ""

            cand = (candidate_pin or "").strip()
            if hmac.compare_digest(cand.encode("utf-8"), real_pin.encode("utf-8")):
                self._failed_attempts.pop(client_ip, None)
                return True, self.issue_token(real_pin), ""

            hist.append(now)
            self._failed_attempts[client_ip] = hist
            left = max(0, 5 - len(hist))
            return False, "", f"PIN 密码错误（剩余重试次数 {left}）"

    # ---------------- Live WebSocket Session ----------------

    def serve_websocket(self, ws: RawWebSocket):
        with self._sessions_lock:
            self._active_sessions += 1

        monitors = list_host_monitors()
        session_cfg = {
            "monitor_id": monitors[0]["id"] if monitors else 0,
            "quality": "hd",
            "fps": QUALITY_PRESETS["hd"]["default_fps"],
        }
        state_lock = threading.Lock()
        last_sent_seq = [0]
        last_acked_seq = [0]
        force_keyframe = threading.Event()
        force_keyframe.set()
        stop_evt = threading.Event()

        def _resolve_active_monitor(mons: List[Dict[str, Any]], mid: int) -> Dict[str, Any]:
            for m in mons:
                if m["id"] == mid:
                    return m
            return mons[0] if mons else {"id": 0, "name": "主屏", "x": 0, "y": 0, "w": 1920, "h": 1080}

        def _compute_dirty_rect(
            prev_im: Image.Image, curr_im: Image.Image
        ) -> Optional[Tuple[int, int, int, int]]:
            """
            0.3ms pure-C downsampled dirty bounding-box detector.
            Returns (rx, ry, rw, rh) in curr_im coordinates, or None if virtually identical.
            """
            w, h = curr_im.size
            if prev_im.size != (w, h):
                return (0, 0, w, h)
            step = 8
            sw_s = max(16, w // step)
            sh_s = max(16, h // step)
            s_prev = prev_im.resize((sw_s, sh_s), Image.Resampling.NEAREST)
            s_curr = curr_im.resize((sw_s, sh_s), Image.Resampling.NEAREST)
            bb = ImageChops.difference(s_prev, s_curr).convert("L").point(_DIRTY_DIFF_LUT).getbbox()
            if not bb:
                # Subtle sub-8px change (e.g. caret blink): check 2x coarser full-res diff bbox
                bb_full = ImageChops.difference(prev_im, curr_im).convert("L").point(_DIRTY_DIFF_LUT).getbbox()
                if not bb_full:
                    return None
                x1, y1, x2, y2 = bb_full
            else:
                scale_x = w / float(sw_s)
                scale_y = h / float(sh_s)
                x1 = int(bb[0] * scale_x)
                y1 = int(bb[1] * scale_y)
                x2 = int(bb[2] * scale_x + scale_x)
                y2 = int(bb[3] * scale_y + scale_y)

            pad = 16
            rx1 = max(0, (x1 - pad) & ~1)
            ry1 = max(0, (y1 - pad) & ~1)
            rx2 = min(w, ((x2 + pad + 1) & ~1))
            ry2 = min(h, ((y2 + pad + 1) & ~1))
            rw = max(2, rx2 - rx1)
            rh = max(2, ry2 - ry1)
            return (rx1, ry1, rw, rh)

        shared_mons_lock = threading.Lock()
        shared_mons = [list_host_monitors()]

        def _get_cached_monitors() -> List[Dict[str, Any]]:
            with shared_mons_lock:
                return list(shared_mons[0])

        def _capture_loop():
            win_grabber = _Win32DibCapturer() if (sys.platform == "win32" and user32 and gdi32) else None
            mac_grabber = _MacScreenCaptureKitGrabber() if sys.platform == "darwin" else None
            prev_sig: Optional[Tuple[int, int, int]] = None
            prev_full_im: Optional[Image.Image] = None
            last_push_time = 0.0
            last_keyframe_time = 0.0
            local_mons = _get_cached_monitors()
            last_mon_refresh = time.time()

            try:
                active_mon = _resolve_active_monitor(local_mons, session_cfg["monitor_id"])
                ws.send_json(
                    {
                        "type": "hello",
                        "monitors": local_mons,
                        "active_monitor": active_mon["id"],
                        "screen_w": active_mon["w"],
                        "screen_h": active_mon["h"],
                        "quality": session_cfg["quality"],
                        "platform": sys.platform,
                        "screen_permission": macos_has_screen_capture_access(),
                        "input_permission": macos_has_accessibility_access(),
                    }
                )

                while not stop_evt.is_set() and not ws.closed:
                    if not self.db.get_settings().get("remote_control_enabled", True):
                        ws.send_json({"type": "error", "message": "宿主机已关闭远程控制"})
                        break

                    t_loop = time.perf_counter()
                    now = time.time()
                    if now - last_mon_refresh > 4.0:
                        local_mons = list_host_monitors()
                        with shared_mons_lock:
                            shared_mons[0] = local_mons
                        last_mon_refresh = now

                    with state_lock:
                        q_name = session_cfg["quality"]
                        target_fps = max(5, min(60, int(session_cfg["fps"])))
                        mon_id = session_cfg["monitor_id"]
                        in_flight = (last_sent_seq[0] - last_acked_seq[0]) & 0xFFFF

                    preset = QUALITY_PRESETS.get(q_name, QUALITY_PRESETS["hd"])
                    frame_interval = 1.0 / float(target_fps)

                    # Windowed flow control: allow up to 10 frames in flight so 60 FPS streams saturate LAN/WAN smoothly
                    if in_flight >= 10 and (now - last_push_time) < 0.45:
                        stop_evt.wait(0.004)
                        continue

                    active_mon = _resolve_active_monitor(local_mons, mon_id)
                    sw, sh = max(1, active_mon["w"]), max(1, active_mon["h"])
                    max_w = preset["max_width"]
                    if sw > max_w:
                        scale = max_w / float(sw)
                        tw = max(64, int(round(sw * scale)) & ~1)
                        th = max(64, int(round(sh * scale)) & ~1)
                    else:
                        tw, th = sw & ~1, sh & ~1

                    need_keyframe = (
                        force_keyframe.is_set()
                        or prev_full_im is None
                        or prev_full_im.size != (tw, th)
                        or (now - last_keyframe_time >= 4.0)
                    )
                    if force_keyframe.is_set():
                        force_keyframe.clear()
                        prev_sig = None

                    pil_im: Optional[Image.Image] = None
                    used_mac_sck = False
                    try:
                        if win_grabber is not None:
                            pil_im, prev_sig = win_grabber.grab_frame(
                                active_mon["x"], active_mon["y"], sw, sh, tw, th, None if need_keyframe else prev_sig
                            )
                        elif mac_grabber is not None and mac_grabber.available:
                            cg_did = int(active_mon.get("cg_display_id") or 0)
                            pil_im, used_mac_sck = mac_grabber.grab_frame(
                                cg_did, tw, th, target_fps, need_keyframe
                            )
                        if not used_mac_sck and win_grabber is None:
                            raw = ImageGrab.grab(
                                bbox=(
                                    active_mon["x"],
                                    active_mon["y"],
                                    active_mon["x"] + sw,
                                    active_mon["y"] + sh,
                                )
                            ).convert("RGB")
                            if raw.size != (tw, th):
                                raw = raw.resize((tw, th), Image.Resampling.BILINEAR)
                            sig_val = zlib.adler32(raw.tobytes()[::256])
                            new_sig = (sig_val, 0, 0)
                            if need_keyframe or prev_sig is None or new_sig != prev_sig:
                                pil_im = raw
                                prev_sig = new_sig
                    except Exception:
                        stop_evt.wait(0.10)
                        continue

                    if pil_im is not None:
                        ftype = FRAME_TYPE_JPEG
                        rx, ry, rw, rh = 0, 0, tw, th
                        encode_im = pil_im

                        if not need_keyframe and prev_full_im is not None:
                            drect = _compute_dirty_rect(prev_full_im, pil_im)
                            if drect is None:
                                encode_im = None
                            else:
                                dx, dy, dw, dh = drect
                                # Send delta patch if dirty area < 58% of total canvas; otherwise send clean full frame
                                if (dw * dh) < int(tw * th * 0.58):
                                    ftype = FRAME_TYPE_DIRTY_JPEG
                                    rx, ry, rw, rh = dx, dy, dw, dh
                                    encode_im = pil_im.crop((rx, ry, rx + rw, ry + rh))

                        if encode_im is not None:
                            prev_full_im = pil_im
                            if ftype == FRAME_TYPE_JPEG:
                                last_keyframe_time = now

                            buf = io.BytesIO()
                            encode_im.save(
                                buf,
                                format="JPEG",
                                quality=preset["jpeg_quality"],
                                subsampling=1 if preset["jpeg_quality"] < 82 else 0,
                            )
                            jpeg_bytes = buf.getvalue()
                            with state_lock:
                                seq = (last_sent_seq[0] + 1) & 0xFFFF
                                last_sent_seq[0] = seq
                            hdr = struct.pack(
                                "!BBHHHHHHHHH",
                                FRAME_MAGIC,
                                ftype,
                                seq,
                                min(65535, sw),
                                min(65535, sh),
                                min(65535, tw),
                                min(65535, th),
                                min(65535, rx),
                                min(65535, ry),
                                min(65535, rw),
                                min(65535, rh),
                            )
                            ws.send_binary(hdr + jpeg_bytes)
                            last_push_time = now

                    elapsed = time.perf_counter() - t_loop
                    if used_mac_sck and pil_im is None:
                        # Poll non-blocking SCK ring buffer with low jitter so new 60Hz VSync frames push immediately
                        stop_evt.wait(0.003)
                    else:
                        rem = frame_interval - elapsed
                        if rem > 0.002:
                            stop_evt.wait(rem)
            except Exception:
                pass
            finally:
                stop_evt.set()
                if win_grabber is not None:
                    win_grabber.close()
                ws.close()

        cap_thread = threading.Thread(target=_capture_loop, name="LanBridgeRemoteStream", daemon=True)
        cap_thread.start()

        try:
            while not stop_evt.is_set() and not ws.closed:
                opcode, raw = ws.recv_frame()
                if opcode != 0x1 or not raw:
                    continue
                try:
                    msg = json.loads(raw.decode("utf-8"))
                except Exception:
                    continue

                mtype = msg.get("t")
                if mtype == "ack":
                    with state_lock:
                        last_acked_seq[0] = int(msg.get("s", 0)) & 0xFFFF
                elif mtype == "ping":
                    ws.send_json({"type": "pong", "ts": msg.get("ts", 0)})
                elif mtype == "keyframe":
                    force_keyframe.set()
                elif mtype == "mouse":
                    mons = _get_cached_monitors()
                    with state_lock:
                        mid = session_cfg["monitor_id"]
                    mon = _resolve_active_monitor(mons, mid)
                    self.injector.inject_mouse(mon, msg)
                elif mtype == "key":
                    self.injector.inject_key(msg)
                elif mtype == "text":
                    self.injector.inject_text(
                        str(msg.get("v") or ""),
                        via_clipboard_paste=bool(msg.get("paste", False)),
                    )
                elif mtype == "hotkey":
                    self.injector.inject_hotkey(str(msg.get("id") or ""))
                elif mtype == "cfg":
                    mons = list_host_monitors()
                    with state_lock:
                        if "monitor" in msg:
                            session_cfg["monitor_id"] = int(msg["monitor"])
                        if "quality" in msg and str(msg["quality"]) in QUALITY_PRESETS:
                            q = str(msg["quality"])
                            session_cfg["quality"] = q
                            session_cfg["fps"] = QUALITY_PRESETS[q]["default_fps"]
                        if "fps" in msg:
                            session_cfg["fps"] = max(5, min(60, int(msg["fps"])))
                        mid = session_cfg["monitor_id"]
                        q_cur = session_cfg["quality"]
                    force_keyframe.set()
                    mon = _resolve_active_monitor(mons, mid)
                    ws.send_json(
                        {
                            "type": "hello",
                            "monitors": mons,
                            "active_monitor": mon["id"],
                            "screen_w": mon["w"],
                            "screen_h": mon["h"],
                            "quality": q_cur,
                            "platform": sys.platform,
                            "screen_permission": macos_has_screen_capture_access(),
                            "input_permission": macos_has_accessibility_access(),
                        }
                    )
        except Exception:
            pass
        finally:
            stop_evt.set()
            ws.close()
            cap_thread.join(timeout=1.0)
            no_more = False
            with self._sessions_lock:
                self._active_sessions = max(0, self._active_sessions - 1)
                no_more = self._active_sessions == 0
            if no_more and sys.platform == "darwin":
                _MacScreenCaptureKitGrabber.stop_global_stream()


def compute_ws_accept_key(sec_ws_key: str) -> str:
    digest = hashlib.sha1((sec_ws_key.strip() + WS_MAGIC_GUID).encode("ascii")).digest()
    return base64.b64encode(digest).decode("ascii")
