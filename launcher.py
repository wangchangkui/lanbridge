import argparse
import ctypes
import glob
import io
import json
import logging
import os
import plistlib
import queue
import secrets
import shutil
import signal
import socket
import subprocess
import sys
import threading
import time
import traceback
import urllib.request
import uuid
import webbrowser
from typing import Callable, Optional

# Ensure project root and src/* sub-layers are on sys.path regardless of working directory
BASE_DIR = os.path.dirname(os.path.abspath(__file__))
for _p in (
    BASE_DIR,
    os.path.join(BASE_DIR, "src", "core"),
    os.path.join(BASE_DIR, "src", "desktop"),
    os.path.join(BASE_DIR, "src", "remote"),
    os.path.join(BASE_DIR, "src", "ai"),
):
    if _p not in sys.path:
        sys.path.insert(0, _p)

# Reconfigure stdout/stderr to UTF-8 with replacement so frozen Windows builds
# never crash with cp1252 UnicodeEncodeError when printing Chinese status lines.
for _stream in (sys.stdout, sys.stderr):
    if _stream is not None and hasattr(_stream, "reconfigure"):
        try:
            _stream.reconfigure(encoding="utf-8", errors="replace")
        except Exception:
            pass

if "--self-test-updater" in sys.argv:
    try:
        from updater import _get_ssl_context, _make_opener, check_for_updates

        ctx = _get_ssl_context()
        ca_stats = ctx.cert_store_stats()
        opener = _make_opener(use_system_proxy=True)
        req = urllib.request.Request(
            "https://data.jsdelivr.com/v1/package/gh/wangchangkui/lanbridge",
            headers={"User-Agent": "LanBridge-SelfTest"},
        )
        with opener.open(req, timeout=8.0) as resp:
            urllib_ok = resp.status == 200 and len(resp.read(512)) > 10
        res = check_for_updates("v1.0.0")
        res["ssl_ca_stats"] = ca_stats
        res["urllib_native_tls_ok"] = urllib_ok
        mac_sck_ok = True
        mac_rtc_ok = True
        if sys.platform == "darwin":
            from remote_control import RustRtcSidecar, load_macos_sck_dylib

            sck_lib = load_macos_sck_dylib()
            mac_sck_ok = bool(
                sck_lib is not None
                and int(sck_lib.lb_sck_available()) == 1
                and hasattr(sck_lib, "lb_h264_start")
            )
            rtc_dylib_path = RustRtcSidecar.find_macos_rtc_dylib()
            if rtc_dylib_path:
                try:
                    rtc_cdll = ctypes.CDLL(rtc_dylib_path)
                    mac_rtc_ok = hasattr(rtc_cdll, "lb_rtc_start_macos_inproc")
                except Exception as exc:
                    mac_rtc_ok = False
                    res["macos_rtc_dylib_err"] = str(exc)
            else:
                mac_rtc_ok = False
            res["macos_sck_dylib_ok"] = mac_sck_ok
            res["macos_rtc_dylib_ok"] = mac_rtc_ok
        payload = "UPDATER_SELF_TEST: " + json.dumps(res, ensure_ascii=True)
        if sys.stdout is not None:
            print(payload, flush=True)
        for stream in (sys.stdout, sys.stderr):
            if stream is not None:
                try:
                    stream.flush()
                except Exception:
                    pass
        ok_all = bool(
            urllib_ok
            and mac_sck_ok
            and mac_rtc_ok
            and ca_stats.get("x509_ca", 0) >= 10
            and res.get("ok")
            and res.get("has_update")
        )
        os._exit(0 if ok_all else 1)
    except BaseException:
        if sys.stderr is not None:
            traceback.print_exc(file=sys.stderr)
            try:
                sys.stderr.flush()
            except Exception:
                pass
        os._exit(1)

if sys.platform == "win32":
    import winreg

    try:
        ctypes.windll.shcore.SetProcessDpiAwareness(1)
    except Exception:
        try:
            ctypes.windll.user32.SetProcessDPIAware()
        except Exception:
            pass
else:
    winreg = None

try:
    import tkinter as tk
    from tkinter import filedialog, messagebox
except Exception:
    tk = None
    filedialog = None
    messagebox = None

from flask import jsonify
from PIL import Image, ImageDraw, ImageTk
from werkzeug.serving import make_server

import chatgpt_auth
from ai_agent import MASK_SENTINEL, _is_local_or_lan_url
from app import (
    create_app,
    find_available_port,
    make_lanbridge_request_handler,
    start_dual_werkzeug_servers,
)
from db import Database
from desktop_context import windows_admin
from net_utils import get_lan_addresses, get_tailscale_info, launch_tailscale_client
from paths import get_app_dir, get_data_dir, get_default_save_dir, get_resource_dir, is_frozen
from remote_control import (
    RustRtcSidecar,
    load_macos_sck_dylib,
    macos_has_accessibility_access,
    macos_has_screen_capture_access,
    macos_open_accessibility_settings,
    macos_open_screen_capture_settings,
    macos_request_accessibility_access,
    macos_request_screen_capture_access,
    macos_reset_tcc_permissions,
)
from screenshot_tool import (
    GlobalHotkeyManager,
    ScreenshotOverlay,
    macos_app_is_active,
    macos_hide_app,
    prewarm_screen_capture,
)
from tray import WindowsSystemTray, ensure_tray_icon_file
from updater import (
    apply_verified_update_and_relaunch,
    check_for_updates,
    cleanup_stale_updates,
    download_and_verify_update,
    sha256_file,
)
from version import APP_VERSION

DEFAULT_PORT = int(os.environ.get("LANBRIDGE_PORT", "8787"))
ICON_PATH = os.path.join(get_resource_dir(), "static", "lanbridge.ico")
RUN_REG_PATH = r"Software\Microsoft\Windows\CurrentVersion\Run"
RUN_REG_NAME = "LanBridge"


def _get_pythonw_exe() -> str:
    exe = sys.executable
    if sys.platform == "win32" and exe.lower().endswith("python.exe"):
        candidate = exe[:-10] + "pythonw.exe"
        if os.path.isfile(candidate):
            return candidate
    return exe


def request_admin_restart(port):
    """Local GUI only. ShellExecute returns after Windows grants or rejects consent."""
    exe = _get_pythonw_exe()
    args = [] if is_frozen() else [os.path.abspath(__file__)]
    args.extend(["--port", str(int(port)), "--wait-for-instance", str(os.getpid())])
    run = ctypes.windll.shell32.ShellExecuteW
    run.argtypes = [ctypes.c_void_p, ctypes.c_wchar_p, ctypes.c_wchar_p, ctypes.c_wchar_p,
                    ctypes.c_wchar_p, ctypes.c_int]
    run.restype = ctypes.c_void_p
    result = run(None, "runas", exe, subprocess.list2cmdline(args), get_app_dir(), 1)
    return bool(result and result > 32)


def wait_for_instance(pid):
    """Let the previous instance release the listener before single-instance detection."""
    import win32api
    import win32event
    try:
        previous = win32api.OpenProcess(0x00100000, False, pid)  # SYNCHRONIZE
    except Exception:
        return  # Already exited or inaccessible. Normal instance check still applies.
    try:
        win32event.WaitForSingleObject(previous, 15000)
    finally:
        previous.Close()


def get_autostart_command() -> str:
    if is_frozen():
        return f'"{os.path.abspath(sys.executable)}" --silent'
    return f'"{_get_pythonw_exe()}" "{os.path.abspath(__file__)}" --silent'


def _linux_desktop_entry_path() -> str:
    cfg = os.environ.get("XDG_CONFIG_HOME") or os.path.join(os.path.expanduser("~"), ".config")
    return os.path.join(cfg, "autostart", "lanbridge.desktop")


def _macos_launch_agent_path() -> str:
    return os.path.join(
        os.path.expanduser("~"), "Library", "LaunchAgents", "com.lanbridge.app.plist"
    )


def _macos_program_args() -> list:
    if is_frozen():
        return [os.path.abspath(sys.executable), "--silent"]
    return [os.path.abspath(sys.executable), os.path.abspath(__file__), "--silent"]


def is_autostart_enabled() -> bool:
    if sys.platform == "win32" and winreg is not None:
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, RUN_REG_PATH, 0, winreg.KEY_READ) as key:
                val, _ = winreg.QueryValueEx(key, RUN_REG_NAME)
                return bool(val)
        except FileNotFoundError:
            return False
        except Exception:
            return False
    if sys.platform == "darwin":
        return os.path.isfile(_macos_launch_agent_path())
    if sys.platform.startswith("linux"):
        return os.path.isfile(_linux_desktop_entry_path())
    return False


def set_autostart(enabled: bool) -> bool:
    if sys.platform == "win32" and winreg is not None:
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, RUN_REG_PATH, 0, winreg.KEY_SET_VALUE) as key:
                if enabled:
                    winreg.SetValueEx(key, RUN_REG_NAME, 0, winreg.REG_SZ, get_autostart_command())
                else:
                    try:
                        winreg.DeleteValue(key, RUN_REG_NAME)
                    except FileNotFoundError:
                        pass
            return True
        except Exception:
            return False

    if sys.platform == "darwin":
        plist_path = _macos_launch_agent_path()
        try:
            if enabled:
                os.makedirs(os.path.dirname(plist_path), exist_ok=True)
                plist_data = {
                    "Label": "com.lanbridge.app",
                    "ProgramArguments": _macos_program_args(),
                    "RunAtLoad": True,
                    "KeepAlive": False,
                }
                with open(plist_path, "wb") as f:
                    plistlib.dump(plist_data, f)
            else:
                if os.path.exists(plist_path):
                    os.remove(plist_path)
            return True
        except Exception:
            return False

    if sys.platform.startswith("linux"):
        path = _linux_desktop_entry_path()
        try:
            if enabled:
                os.makedirs(os.path.dirname(path), exist_ok=True)
                content = (
                    "[Desktop Entry]\n"
                    "Type=Application\n"
                    "Name=LanBridge\n"
                    "Comment=LAN Clipboard Sync & Resumable File Transfer\n"
                    f"Exec={get_autostart_command()}\n"
                    "Terminal=false\n"
                    "X-GNOME-Autostart-enabled=true\n"
                )
                with open(path, "w", encoding="utf-8") as f:
                    f.write(content)
            else:
                if os.path.exists(path):
                    os.remove(path)
            return True
        except Exception:
            return False
    return False


def _local_opener():
    return urllib.request.build_opener(urllib.request.ProxyHandler({}))


def try_wake_existing_instance(port: int) -> bool:
    """If LanBridge is already running on this port, ask it to pop its window back to front."""
    opener = _local_opener()
    try:
        req = urllib.request.Request(
            f"http://127.0.0.1:{port}/api/launcher/show",
            method="POST",
            data=b"{}",
            headers={"Content-Type": "application/json"},
        )
        with opener.open(req, timeout=0.8) as resp:
            if resp.status == 200:
                return True
    except Exception:
        pass

    try:
        with opener.open(f"http://127.0.0.1:{port}/api/info", timeout=0.6) as resp:
            if resp.status == 200:
                info = json.loads(resp.read().decode("utf-8"))
                url = info.get("primary_url", f"http://127.0.0.1:{port}")
                if tk is not None and messagebox is not None and _has_gui_display():
                    root = tk.Tk()
                    root.withdraw()
                    open_now = messagebox.askyesno(
                        "LanBridge 已在运行",
                        f"LanBridge 服务已在运行！\n\n"
                        f"局域网访问地址：\n{url}\n\n"
                        f"是否立即在浏览器中打开？",
                    )
                    root.destroy()
                    if open_now:
                        webbrowser.open(f"http://127.0.0.1:{port}")
                else:
                    print(f"LanBridge 已在运行: {url}")
                return True
    except Exception:
        pass
    return False


def _has_gui_display() -> bool:
    if sys.platform in ("win32", "darwin"):
        return True
    return bool(os.environ.get("DISPLAY") or os.environ.get("WAYLAND_DISPLAY"))


def _render_brand_badge(size: int = 28) -> Image.Image:
    """Render 4x supersampled anti-aliased LanBridge rounded dark logo badge."""
    ss = 4
    s = size * ss
    im = Image.new("RGBA", (s, s), (0, 0, 0, 0))
    d = ImageDraw.Draw(im)
    d.rounded_rectangle([0, 0, s - 1, s - 1], radius=int(s * 0.24), fill=(15, 23, 42, 255))
    d.rounded_rectangle(
        [int(s * 0.18), int(s * 0.35), int(s * 0.62), int(s * 0.65)],
        radius=int(s * 0.15),
        outline=(59, 130, 246, 255),
        width=max(2, int(s * 0.085)),
    )
    d.rounded_rectangle(
        [int(s * 0.38), int(s * 0.35), int(s * 0.82), int(s * 0.65)],
        radius=int(s * 0.15),
        outline=(255, 255, 255, 255),
        width=max(2, int(s * 0.085)),
    )
    return im.resize((size, size), Image.Resampling.LANCZOS)


def _hex_to_rgba(hex_color: str) -> tuple:
    h = (hex_color or "#FFFFFF").lstrip("#")
    if len(h) == 6:
        try:
            return (int(h[0:2], 16), int(h[2:4], 16), int(h[4:6], 16), 255)
        except ValueError:
            pass
    return (255, 255, 255, 255)


def _is_tcp_port_free(port: int) -> bool:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        try:
            s.bind(("0.0.0.0", int(port)))
            return True
        except OSError:
            return False


def _start_werkzeug_server(flask_app, port: int):
    return start_dual_werkzeug_servers(flask_app, int(port))


def _render_pill_switch(on: bool, width: int = 38, height: int = 22, bg_hex: str = "#FFFFFF") -> Image.Image:
    """Render 4x supersampled anti-aliased iOS/macOS style pill toggle switch."""
    ss = 4
    w, h = width * ss, height * ss
    im = Image.new("RGBA", (w, h), _hex_to_rgba(bg_hex))
    d = ImageDraw.Draw(im)
    track_color = (37, 99, 235, 255) if on else (203, 213, 225, 255)
    d.rounded_rectangle([0, 0, w - 1, h - 1], radius=h // 2, fill=track_color)

    pad = int(2.5 * ss)
    thumb_d = h - pad * 2
    tx = (w - pad - thumb_d) if on else pad
    d.ellipse([tx, pad, tx + thumb_d, pad + thumb_d], fill=(255, 255, 255, 255))
    return im.resize((width, height), Image.Resampling.LANCZOS)


class PillToggle(tk.Label):
    """Crisp anti-aliased pill switch bound to a tk.BooleanVar."""

    _img_cache = {}

    def __init__(self, parent, variable: tk.BooleanVar, command: Callable[[], None], bg: str = "#FFFFFF"):
        super().__init__(parent, bg=bg, bd=0, cursor="hand2")
        self.variable = variable
        self.command = command
        self._bg_hex = bg
        self._refresh_image()
        self.bind("<Button-1>", self._on_click)

    def _get_photo(self, state: bool) -> ImageTk.PhotoImage:
        key = (state, self._bg_hex)
        if key not in PillToggle._img_cache:
            PillToggle._img_cache[key] = ImageTk.PhotoImage(_render_pill_switch(state, bg_hex=self._bg_hex))
        return PillToggle._img_cache[key]

    def _refresh_image(self):
        photo = self._get_photo(bool(self.variable.get()))
        self.configure(image=photo)
        self._photo_ref = photo

    def _on_click(self, _event=None):
        self.variable.set(not bool(self.variable.get()))
        self._refresh_image()
        if self.command:
            self.command()

    def sync(self):
        self._refresh_image()


class FlatButton(tk.Label):
    """
    Cross-platform flat chip/button built on tk.Label so macOS Cocoa/Aqua, Windows, and Linux
    render true surface fills, crisp Retina CoreText typography, hover/press feedback, and zero
    ugly native NSButton rounded-grey bezels.
    """

    _HOVER_MAP = {
        "#2563EB": "#1D4ED8",
        "#EFF6FF": "#DBEAFE",
        "#DBEAFE": "#BFDBFE",
        "#E4EAF2": "#D5DFEC",
        "#E8EDF5": "#DCE3EE",
        "#F1F5F9": "#E2E8F0",
        "#F8FAFC": "#EFF6FF",
        "#FFFFFF": "#EFF6FF",
        "#F4F6F9": "#E2E8F0",
        "#DCFCE7": "#BBF7D0",
        "#FEF2F2": "#FEE2E2",
        "#FEE2E2": "#FECACA",
        "#64748B": "#475569",
    }

    def __init__(
        self,
        parent,
        text: str,
        font,
        command: Optional[Callable[[], None]] = None,
        bg: str = "#EFF6FF",
        fg: str = "#2563EB",
        hover_bg: Optional[str] = None,
        hover_fg: Optional[str] = None,
        disabled_bg: str = "#F1F5F9",
        disabled_fg: str = "#94A3B8",
        padx: int = 12,
        pady: int = 5,
        anchor: str = "center",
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
            anchor=anchor,
        )
        self._command = command
        self._normal_bg = bg
        self._normal_fg = fg
        self._hover_bg = hover_bg or self._auto_hover_bg(bg)
        self._hover_fg = hover_fg
        self._disabled_bg = disabled_bg
        self._disabled_fg = disabled_fg
        self._enabled = True
        self._hovered = False

        self.bind("<Enter>", self._on_enter)
        self.bind("<Leave>", self._on_leave)
        self.bind("<ButtonPress-1>", self._on_press)
        self.bind("<ButtonRelease-1>", self._on_release)

    @classmethod
    def _darken_hex(cls, hex_color: str, factor: float = 0.92) -> str:
        h = (hex_color or "#EFF6FF").lstrip("#")
        if len(h) == 6:
            try:
                r = max(0, min(255, int(int(h[0:2], 16) * factor)))
                g = max(0, min(255, int(int(h[2:4], 16) * factor)))
                b = max(0, min(255, int(int(h[4:6], 16) * factor)))
                return f"#{r:02X}{g:02X}{b:02X}"
            except ValueError:
                pass
        return hex_color

    @classmethod
    def _auto_hover_bg(cls, hex_color: str) -> str:
        key = (hex_color or "").upper()
        if key in cls._HOVER_MAP:
            return cls._HOVER_MAP[key]
        return cls._darken_hex(hex_color, 0.93)

    def _apply_visual_state(self, pressed: bool = False):
        if not self._enabled:
            bg = self._disabled_bg
            fg = self._disabled_fg
            cur = "arrow"
        elif pressed:
            bg = self._darken_hex(self._hover_bg, 0.94)
            fg = self._hover_fg or self._normal_fg
            cur = "hand2"
        elif self._hovered:
            bg = self._hover_bg
            fg = self._hover_fg or self._normal_fg
            cur = "hand2"
        else:
            bg = self._normal_bg
            fg = self._normal_fg
            cur = "hand2"

        super().configure(bg=bg, fg=fg, cursor=cur, highlightthickness=0)

    def configure(self, cnf=None, **kw):
        if cnf is None and not kw:
            return super().configure()
        opts = dict(cnf or {})
        opts.update(kw)

        if "command" in opts:
            self._command = opts.pop("command")

        explicit_hover_bg = False
        for k in ("hover_bg", "activebackground"):
            if k in opts:
                self._hover_bg = opts.pop(k)
                explicit_hover_bg = True

        explicit_hover_fg = False
        for k in ("hover_fg", "activeforeground"):
            if k in opts:
                self._hover_fg = opts.pop(k)
                explicit_hover_fg = True

        if "disabledforeground" in opts:
            self._disabled_fg = opts.pop("disabledforeground")
        if "disabledbackground" in opts:
            self._disabled_bg = opts.pop("disabledbackground")
        opts.pop("border_color", None)
        opts.pop("hover_border", None)

        for k in ("bg", "background"):
            if k in opts:
                self._normal_bg = opts.pop(k)
                if not explicit_hover_bg:
                    self._hover_bg = self._auto_hover_bg(self._normal_bg)

        for k in ("fg", "foreground"):
            if k in opts:
                self._normal_fg = opts.pop(k)
                if not explicit_hover_fg:
                    self._hover_fg = None

        if "state" in opts:
            st = opts.pop("state")
            self._enabled = st != "disabled"

        for drop_k in ("relief", "bd", "borderwidth"):
            opts.pop(drop_k, None)

        if opts:
            super().configure(**opts)
        self._apply_visual_state()

    config = configure

    def set_enabled(self, enabled: bool, text: Optional[str] = None):
        self._enabled = bool(enabled)
        if text is not None:
            super().configure(text=text)
        self._apply_visual_state()

    def _on_enter(self, _event=None):
        self._hovered = True
        if self._enabled:
            self._apply_visual_state()

    def _on_leave(self, _event=None):
        self._hovered = False
        if self._enabled:
            self._apply_visual_state()

    def _on_press(self, _event=None):
        if self._enabled:
            self._apply_visual_state(pressed=True)

    def _on_release(self, event=None):
        if not self._enabled:
            return
        inside = True
        if event is not None:
            inside = 0 <= event.x <= self.winfo_width() and 0 <= event.y <= self.winfo_height()
        self._hovered = inside
        self._apply_visual_state(pressed=False)
        if inside and self._command:
            self._command()


class SolidPrimaryButton(FlatButton):
    """
    Cross-platform solid primary CTA button that renders true #2563EB blue fill + #FFFFFF text
    on Windows, Linux, AND macOS Cocoa/Aqua (where native tk.Button ignores bg colors).
    """

    def __init__(
        self,
        parent,
        text: str,
        font,
        command: Callable[[], None],
        bg: str = "#2563EB",
        hover_bg: str = "#1D4ED8",
        fg: str = "#FFFFFF",
        disabled_bg: str = "#CBD5E1",
        disabled_fg: str = "#64748B",
        pady: int = 9,
        padx: int = 14,
    ):
        super().__init__(
            parent,
            text=text,
            font=font,
            command=command,
            bg=bg,
            fg=fg,
            hover_bg=hover_bg,
            hover_fg=fg,
            disabled_bg=disabled_bg,
            disabled_fg=disabled_fg,
            padx=padx,
            pady=pady,
        )


class LanBridgeLauncherApp:
    """
    Minimalist two-view desktop utility window:
      - Main View: compact LAN URL hero card, 1-line receive folder shortcut, primary browser CTA.
      - Settings View: progressive disclosure for receive folder picker & 4 system pill switches.
    """

    WIN_WIDTH = 448

    def _fs(self, pt: int) -> int:
        """Calibrate point size on macOS 72-DPI Cocoa Tk so PingFang SC / Menlo match native HIG legibility."""
        if not self._is_mac:
            return pt
        if pt <= 9:
            return pt + 2
        return pt + 1

    def __init__(
        self,
        port: int,
        lan_urls: list,
        server,
        watcher,
        flask_app=None,
        db=None,
        bus=None,
        remote_mgr=None,
        ai_mgr=None,
        start_silent: bool = False,
    ):
        self.port = port
        self.lan_urls = lan_urls
        self.primary_url = lan_urls[0]["url"] if lan_urls else f"http://127.0.0.1:{port}"
        self.adapter_name = lan_urls[0].get("adapter", "") if lan_urls else ""
        self.local_url = f"http://127.0.0.1:{port}"
        self.server = server
        self.watcher = watcher
        self.flask_app = flask_app
        self.db = db
        self.bus = bus
        self.remote_mgr = remote_mgr
        self.ai_mgr = ai_mgr or (flask_app.extensions.get("ai_mgr") if flask_app else None)
        self._svc_lock = threading.Lock()
        self._svc_transitioning = False
        self._closing = False
        self._shown_tray_hint = start_silent
        self._is_win = sys.platform == "win32"
        self._is_mac = sys.platform == "darwin"
        if self._is_mac:
            self.WIN_WIDTH = 468
        self._current_view = "main"
        self._active_screenshot: Optional[ScreenshotOverlay] = None
        self._ts_info = get_tailscale_info(self.port)
        self._ts_queue: "queue.Queue[dict]" = queue.Queue()
        self._ui_cb_queue: "queue.Queue[Callable[[], None]]" = queue.Queue()
        self._ts_guide_win: Optional[tk.Toplevel] = None
        self._ai_cfg_win: Optional[tk.Toplevel] = None
        self._upd_win: Optional[tk.Toplevel] = None
        self._upd_info: Optional[dict] = None
        self._upd_checking = False
        self._upd_downloading = False
        self._upd_cancel_evt: Optional[threading.Event] = None
        self._mac_screen_ok = macos_has_screen_capture_access() if self._is_mac else True
        self._mac_ax_ok = macos_has_accessibility_access() if self._is_mac else True
        self._mac_perm_ticks = 0
        self._mac_suppress_reopen_until = 0.0
        self.hotkey_mgr = GlobalHotkeyManager(on_trigger=self.schedule_screenshot)

        ico = ensure_tray_icon_file(ICON_PATH)

        self.root = tk.Tk()
        self.root.title("LanBridge")
        self.root.configure(bg="#F4F6F9")
        self.root.resizable(False, False)
        if self._is_win:
            try:
                self.root.iconbitmap(ico)
            except Exception:
                pass

        self._build_ui()
        self._show_view("main", center=True)
        self._start_tailscale_watcher()
        if self._is_mac:
            self.root.after(15, self._poll_mac_hotkey)
            prewarm_screen_capture()
        if self._is_mac and is_frozen():
            self.root.after(650, self._check_macos_tcc_on_startup)
        self.root.after(4500, lambda: self.trigger_update_check(manual=False))

        self.root.bind("<Escape>", self._on_escape)

        if start_silent and (self._is_win or self._is_mac):
            self.root.withdraw()
        else:
            self._bring_to_front()

        if self._is_win:
            self.root.protocol("WM_DELETE_WINDOW", self.hide_to_tray)
            self.tray = WindowsSystemTray(
                ico_path=ico,
                tooltip=f"LanBridge ({self.primary_url})",
                on_open=self.schedule_show,
                on_exit=self.schedule_exit,
            )
            self.tray.start()
            cur_s = self.db.get_settings() if self.db else {"screenshot_hotkey_enabled": True}
            if cur_s.get("screenshot_hotkey_enabled", True):
                self.hotkey_mgr.start()
        elif self._is_mac:
            self.tray = None
            self.root.protocol("WM_DELETE_WINDOW", self.hide_to_tray)
            try:
                self.root.createcommand("::tk::mac::ReopenApplication", self.schedule_show)
                self.root.createcommand("::tk::mac::Quit", self.schedule_exit)
                self.root.createcommand("::tk::mac::OnShow", self._mac_on_app_show)
            except Exception:
                pass
            cur_s = self.db.get_settings() if self.db else {"screenshot_hotkey_enabled": True}
            if cur_s.get("screenshot_hotkey_enabled", True):
                self.hotkey_mgr.start()
        else:
            self.tray = None
            self.root.protocol("WM_DELETE_WINDOW", self.quit_app)

    def _fit_window_height(self, center: bool = False):
        self.root.update_idletasks()
        sh = int(self.root.winfo_screenheight() or 900)
        if self._current_view == "settings":
            req_h = min(560 if self._is_win else 576, max(440, sh - 120))
        else:
            req_h = int(self.main_frame.winfo_reqheight() or self.root.winfo_reqheight())
            if self._is_mac:
                req_h += 10
            max_h = max(320, sh - 90)
            if req_h > max_h:
                req_h = max_h
        w = self.WIN_WIDTH
        if center:
            sw = self.root.winfo_screenwidth()
            x = max(0, (sw - w) // 2)
            y = max(0, (sh - req_h) // 2 - 24)
            self.root.geometry(f"{w}x{req_h}+{x}+{y}")
        else:
            x = self.root.winfo_x()
            y = max(0, min(self.root.winfo_y(), max(0, sh - req_h - 40)))
            self.root.geometry(f"{w}x{req_h}+{x}+{y}")
        if self._current_view == "settings" and hasattr(self, "_sync_settings_scrollregion"):
            self._sync_settings_scrollregion()

    def _on_settings_mousewheel(self, event):
        if self._current_view != "settings" or not hasattr(self, "_settings_canvas"):
            return
        canvas = self._settings_canvas
        try:
            bbox = canvas.bbox("all")
            if not bbox or (bbox[3] - bbox[1]) <= canvas.winfo_height():
                return
            if getattr(event, "num", None) == 4:
                delta = -1
            elif getattr(event, "num", None) == 5:
                delta = 1
            elif self._is_mac:
                d = int(event.delta)
                if d == 0:
                    return
                delta = -1 if d > 0 else 1
            else:
                delta = -int(event.delta / 120) if abs(event.delta) >= 120 else (-1 if event.delta > 0 else 1)
            canvas.yview_scroll(delta, "units")
        except Exception:
            pass

    def _sync_settings_scrollregion(self):
        if not hasattr(self, "_settings_canvas"):
            return
        canvas = self._settings_canvas
        try:
            canvas.update_idletasks()
            cw = max(1, canvas.winfo_width())
            if hasattr(self, "_settings_inner_win_id"):
                canvas.itemconfigure(self._settings_inner_win_id, width=cw)
            bbox = canvas.bbox("all")
            if bbox:
                canvas.configure(scrollregion=(0, 0, cw, bbox[3]))
                need_scroll = bbox[3] > canvas.winfo_height() + 2
                if hasattr(self, "_settings_scrollbar"):
                    if need_scroll:
                        if not self._settings_scrollbar.winfo_ismapped():
                            self._settings_scrollbar.pack(side="right", fill="y", padx=(2, 0))
                    else:
                        if self._settings_scrollbar.winfo_ismapped():
                            self._settings_scrollbar.pack_forget()
                        canvas.yview_moveto(0)
        except Exception:
            pass

    def _mac_reopen_suppressed(self) -> bool:
        if not getattr(self, "_is_mac", False):
            return False
        if getattr(self, "_active_screenshot", None) is not None:
            return True
        return time.monotonic() < float(getattr(self, "_mac_suppress_reopen_until", 0.0) or 0.0)

    def _bring_to_front(self):
        if self._mac_reopen_suppressed():
            return
        self.root.deiconify()
        try:
            self.root.state("normal")
        except Exception:
            pass
        self.root.lift()
        if self._is_win:
            self.root.attributes("-topmost", True)
            self.root.focus_force()
            self.root.after(300, lambda: self.root.attributes("-topmost", False))

    def _on_escape(self, _event=None):
        if self._current_view == "settings":
            self._show_view("main", center=False)

    def _show_view(self, view_name: str, center: bool = False):
        self._current_view = view_name
        if view_name == "settings":
            self.main_frame.pack_forget()
            self.settings_frame.pack(fill="both", expand=True)
            if hasattr(self, "_settings_canvas"):
                self._settings_canvas.yview_moveto(0)
            self.root.bind_all("<MouseWheel>", self._on_settings_mousewheel)
            self.root.bind_all("<Button-4>", self._on_settings_mousewheel)
            self.root.bind_all("<Button-5>", self._on_settings_mousewheel)
        else:
            self.settings_frame.pack_forget()
            self.main_frame.pack(fill="both", expand=True)
            try:
                self.root.unbind_all("<MouseWheel>")
                self.root.unbind_all("<Button-4>")
                self.root.unbind_all("<Button-5>")
            except Exception:
                pass
        self._fit_window_height(center=center)
        if view_name == "settings":
            self.root.after(40, self._sync_settings_scrollregion)
        elif self._is_mac:
            self.root.after(40, lambda: self._fit_window_height(center=False))

    # ==================== Studio Minimalist UI ====================

    def _build_ui(self):
        if self._is_win:
            ui_font, mono_font, os_label, copy_key = "Microsoft YaHei UI", "Consolas", "Windows", "Ctrl+C"
        elif self._is_mac:
            ui_font, mono_font, os_label, copy_key = "PingFang SC", "Menlo", "Mac", "Cmd+C"
        else:
            ui_font, mono_font, os_label, copy_key = "Sans", "Monospace", "Linux", "Ctrl+C"

        self._ui_font = ui_font
        self._mono_font = mono_font

        current_settings = (
            self.db.get_settings()
            if self.db
            else {
                "watcher_enabled": True,
                "auto_sync_to_windows": True,
                "screenshot_hotkey_enabled": True,
                "remote_control_enabled": True,
            }
        )
        current_save_dir = self.db.get_save_dir() if self.db else get_default_save_dir()
        current_pin = self.db.get_remote_pin() if self.db else ""
        self.save_dir_var = tk.StringVar(value=current_save_dir)
        self.remote_pin_var = tk.StringVar(value=current_pin)
        self.port_var = tk.StringVar(value=str(self.port))
        self.service_running_var = tk.BooleanVar(value=True)
        self.foot_note_var = tk.StringVar(value="")

        # -------------------- VIEW 1: MAIN VIEW --------------------
        self.main_frame = tk.Frame(self.root, bg="#F4F6F9", padx=22, pady=18)

        # Top Bar: Brand + Live Status + Service Master Switch + Settings Trigger
        top_bar = tk.Frame(self.main_frame, bg="#F4F6F9")
        top_bar.pack(fill="x", pady=(0, 16))

        brand_left = tk.Frame(top_bar, bg="#F4F6F9")
        brand_left.pack(side="left")

        fs = self._fs
        self._brand_photo = ImageTk.PhotoImage(_render_brand_badge(28 if self._is_mac else 26))
        tk.Label(brand_left, image=self._brand_photo, bg="#F4F6F9", bd=0).pack(side="left", padx=(0, 9))
        tk.Label(
            brand_left,
            text="LanBridge",
            font=(ui_font, fs(14), "bold"),
            bg="#F4F6F9",
            fg="#0F172A",
        ).pack(side="left", padx=(0, 10))

        self.status_badge_lbl = tk.Label(
            brand_left,
            text=" ● 运行中 ",
            font=(ui_font, fs(8), "bold"),
            bg="#DCFCE7",
            fg="#15803D",
            padx=7,
            pady=2,
        )
        self.status_badge_lbl.pack(side="left")

        self.service_switch = PillToggle(
            brand_left,
            variable=self.service_running_var,
            command=self.toggle_service_running,
            bg="#F4F6F9",
        )
        self.service_switch.pack(side="left", padx=(8, 0))

        settings_btn = FlatButton(
            top_bar,
            text="设置",
            font=(ui_font, fs(9), "bold"),
            bg="#E4EAF2",
            fg="#1E293B",
            hover_bg="#DBEAFE",
            hover_fg="#1D4ED8",
            padx=14,
            pady=5 if self._is_mac else 4,
            command=lambda: self._show_view("settings"),
        )
        settings_btn.pack(side="right")

        self.update_pill_btn = FlatButton(
            top_bar,
            text="",
            font=(ui_font, fs(8), "bold"),
            bg="#DBEAFE",
            fg="#1D4ED8",
            hover_bg="#BFDBFE",
            hover_fg="#1E40AF",
            padx=10,
            pady=5 if self._is_mac else 4,
            command=self.open_update_dialog,
        )

        # Hero Card: LAN Access URL
        url_card = tk.Frame(
            self.main_frame,
            bg="#FFFFFF",
            highlightbackground="#E2E8F0",
            highlightthickness=1,
            padx=16,
            pady=14,
        )
        url_card.pack(fill="x", pady=(0, 10))

        url_meta = tk.Frame(url_card, bg="#FFFFFF")
        url_meta.pack(fill="x", pady=(0, 6))

        tk.Label(
            url_meta,
            text="局域网访问地址",
            font=(ui_font, fs(9), "bold"),
            bg="#FFFFFF",
            fg="#64748B",
        ).pack(side="left")

        if self.adapter_name:
            short_adapter = self.adapter_name.replace("以太网适配器 ", "").replace("无线局域网适配器 ", "")
            tk.Label(
                url_meta,
                text=short_adapter,
                font=(ui_font, fs(8)),
                bg="#FFFFFF",
                fg="#94A3B8",
            ).pack(side="right")

        url_row = tk.Frame(url_card, bg="#FFFFFF")
        url_row.pack(fill="x")

        self.lan_entry = tk.Entry(
            url_row,
            font=(mono_font, fs(13), "bold"),
            bg="#FFFFFF",
            fg="#0F172A",
            relief="flat",
            bd=0,
            highlightthickness=0,
            readonlybackground="#FFFFFF",
        )
        self.lan_entry.insert(0, self.primary_url)
        self.lan_entry.configure(state="readonly")
        self.lan_entry.pack(side="left", fill="x", expand=True, padx=(0, 10))

        self.copy_btn = FlatButton(
            url_row,
            text="复制",
            font=(ui_font, fs(9), "bold"),
            bg="#EFF6FF",
            fg="#2563EB",
            hover_bg="#DBEAFE",
            hover_fg="#1D4ED8",
            padx=15,
            pady=5,
            command=self.copy_lan_url,
        )
        self.copy_btn.pack(side="right")

        # Quiet 1-line Tailscale WAN P2P Direct Bar (Main View)
        ts_bar = tk.Frame(
            self.main_frame,
            bg="#FFFFFF",
            highlightbackground="#E2E8F0",
            highlightthickness=1,
            padx=14,
            pady=9,
        )
        ts_bar.pack(fill="x", pady=(0, 10))

        tk.Label(
            ts_bar,
            text="外网直连",
            font=(ui_font, fs(9)),
            bg="#FFFFFF",
            fg="#64748B",
        ).pack(side="left", padx=(0, 10))

        self.main_ts_value_lbl = tk.Label(
            ts_bar,
            text="",
            font=(mono_font, fs(9), "bold"),
            bg="#FFFFFF",
            fg="#0F172A",
            anchor="w",
        )
        self.main_ts_value_lbl.pack(side="left", fill="x", expand=True)

        self.main_ts_badge = tk.Label(
            ts_bar,
            text="",
            font=(ui_font, fs(8), "bold"),
            bg="#F1F5F9",
            fg="#64748B",
            padx=6,
            pady=2,
        )
        self.main_ts_badge.pack(side="left", padx=(0, 8))

        self.main_ts_btn = FlatButton(
            ts_bar,
            text="配置",
            font=(ui_font, fs(9), "bold"),
            bg="#F1F5F9",
            fg="#334155",
            hover_bg="#EFF6FF",
            hover_fg="#2563EB",
            padx=10,
            pady=3,
            command=self._on_main_tailscale_action,
        )
        self.main_ts_btn.pack(side="right")

        # Quiet 1-line Remote Control PIN Summary Bar (Main View)
        pin_bar = tk.Frame(
            self.main_frame,
            bg="#FFFFFF",
            highlightbackground="#E2E8F0",
            highlightthickness=1,
            padx=14,
            pady=9,
        )
        pin_bar.pack(fill="x", pady=(0, 10))

        tk.Label(
            pin_bar,
            text="远程控制 PIN",
            font=(ui_font, fs(9)),
            bg="#FFFFFF",
            fg="#64748B",
        ).pack(side="left", padx=(0, 10))

        self.main_pin_value_lbl = tk.Label(
            pin_bar,
            text="",
            font=(mono_font, fs(12), "bold"),
            bg="#FFFFFF",
            fg="#0F172A",
            anchor="w",
        )
        self.main_pin_value_lbl.pack(side="left", fill="x", expand=True)

        self.main_pin_status_badge = tk.Label(
            pin_bar,
            text="",
            font=(ui_font, fs(8), "bold"),
            bg="#DCFCE7",
            fg="#15803D",
            padx=6,
            pady=2,
        )
        self.main_pin_status_badge.pack(side="left", padx=(0, 8))

        self.main_pin_action_btn = FlatButton(
            pin_bar,
            text="刷新",
            font=(ui_font, fs(9), "bold"),
            bg="#F1F5F9",
            fg="#334155",
            hover_bg="#EFF6FF",
            hover_fg="#2563EB",
            padx=10,
            pady=3,
            command=self._on_main_pin_action,
        )
        self.main_pin_action_btn.pack(side="right")

        # Quiet 1-line Receive Directory Summary Bar
        dir_bar = tk.Frame(
            self.main_frame,
            bg="#FFFFFF",
            highlightbackground="#E2E8F0",
            highlightthickness=1,
            padx=14,
            pady=9,
        )
        dir_bar.pack(fill="x", pady=(0, 16))

        tk.Label(
            dir_bar,
            text="保存目录",
            font=(ui_font, fs(9)),
            bg="#FFFFFF",
            fg="#64748B",
        ).pack(side="left", padx=(0, 10))

        tk.Label(
            dir_bar,
            textvariable=self.save_dir_var,
            font=(mono_font, fs(9)),
            bg="#FFFFFF",
            fg="#0F172A",
            anchor="w",
        ).pack(side="left", fill="x", expand=True)

        FlatButton(
            dir_bar,
            text="打开",
            font=(ui_font, fs(9), "bold"),
            bg="#F1F5F9",
            fg="#334155",
            hover_bg="#EFF6FF",
            hover_fg="#2563EB",
            padx=10,
            pady=3,
            command=self.open_save_dir,
        ).pack(side="right")

        # Primary Full-Width CTA (cross-platform solid fill so macOS Aqua renders true blue + white!)
        self.open_web_btn = SolidPrimaryButton(
            self.main_frame,
            text="在浏览器打开",
            font=(ui_font, fs(10), "bold"),
            pady=10 if self._is_mac else 9,
            command=self.open_browser,
        )
        self.open_web_btn.pack(fill="x", pady=(0, 10))

        tk.Label(
            self.main_frame,
            textvariable=self.foot_note_var,
            font=(ui_font, fs(8)),
            bg="#F4F6F9",
            fg="#94A3B8",
        ).pack()

        # -------------------- VIEW 2: SETTINGS VIEW (Sticky Header + Scrollable Body + Sticky Footer) --------------------
        self.settings_frame = tk.Frame(self.root, bg="#F4F6F9")

        # Sticky Top Header
        st_header_wrap = tk.Frame(self.settings_frame, bg="#F4F6F9", padx=20, pady=12)
        st_header_wrap.pack(fill="x", side="top")

        back_btn = FlatButton(
            st_header_wrap,
            text="← 返回",
            font=(ui_font, fs(9), "bold"),
            bg="#E4EAF2",
            fg="#1E293B",
            hover_bg="#DBEAFE",
            hover_fg="#1D4ED8",
            padx=11,
            pady=4,
            command=lambda: self._show_view("main"),
        )
        back_btn.pack(side="left")

        tk.Label(
            st_header_wrap,
            text="偏好设置",
            font=(ui_font, fs(12), "bold"),
            bg="#F4F6F9",
            fg="#0F172A",
        ).pack(side="left", padx=(12, 0))

        tk.Label(
            st_header_wrap,
            text="上下滑动查看更多",
            font=(ui_font, fs(8)),
            bg="#F4F6F9",
            fg="#94A3B8",
        ).pack(side="right")

        tk.Frame(self.settings_frame, height=1, bg="#E2E8F0").pack(fill="x", side="top")

        # Sticky Bottom Version & Update Footer (ALWAYS visible without scrolling)
        ver_bar_divider = tk.Frame(self.settings_frame, height=1, bg="#E2E8F0")
        ver_bar_divider.pack(fill="x", side="bottom")
        ver_card = tk.Frame(
            self.settings_frame,
            bg="#FFFFFF",
            padx=20,
            pady=9,
        )
        ver_card.pack(fill="x", side="bottom")

        # Scrollable Middle Body
        scroll_host = tk.Frame(self.settings_frame, bg="#F4F6F9", padx=18, pady=0)
        scroll_host.pack(fill="both", expand=True, side="top")

        self._settings_scrollbar = tk.Scrollbar(
            scroll_host,
            orient="vertical",
            width=8,
            bg="#F4F6F9",
            troughcolor="#F4F6F9",
            activebackground="#CBD5E1",
            relief="flat",
            bd=0,
        )
        self._settings_canvas = tk.Canvas(
            scroll_host,
            bg="#F4F6F9",
            highlightthickness=0,
            bd=0,
            yscrollcommand=self._settings_scrollbar.set,
        )
        self._settings_scrollbar.configure(command=self._settings_canvas.yview)
        self._settings_canvas.pack(side="left", fill="both", expand=True)

        settings_body = tk.Frame(self._settings_canvas, bg="#F4F6F9", pady=12)
        self._settings_inner_win_id = self._settings_canvas.create_window(
            (0, 0), window=settings_body, anchor="nw"
        )
        settings_body.bind(
            "<Configure>",
            lambda _e: self._sync_settings_scrollregion(),
        )
        self._settings_canvas.bind(
            "<Configure>",
            lambda _e: self._sync_settings_scrollregion(),
        )

        # Settings Group 1: Storage & Network (unified calm card)
        net_card = tk.Frame(
            settings_body,
            bg="#FFFFFF",
            highlightbackground="#E2E8F0",
            highlightthickness=1,
            padx=14,
            pady=10,
        )
        net_card.pack(fill="x", pady=(0, 10))

        tk.Label(
            net_card,
            text="文件接收保存目录",
            font=(ui_font, fs(9), "bold"),
            bg="#FFFFFF",
            fg="#64748B",
            anchor="w",
        ).pack(fill="x", pady=(0, 5))

        folder_row = tk.Frame(net_card, bg="#FFFFFF")
        folder_row.pack(fill="x")

        self.save_dir_entry = tk.Entry(
            folder_row,
            textvariable=self.save_dir_var,
            font=(mono_font, fs(9)),
            bg="#EEF2F7",
            fg="#0F172A",
            relief="flat",
            bd=4,
            highlightthickness=0,
            readonlybackground="#EEF2F7",
        )
        self.save_dir_entry.configure(state="readonly")
        self.save_dir_entry.pack(side="left", fill="x", expand=True, padx=(0, 6))

        FlatButton(
            folder_row,
            text="更改",
            font=(ui_font, fs(9), "bold"),
            bg="#EFF6FF",
            fg="#2563EB",
            hover_bg="#DBEAFE",
            hover_fg="#1D4ED8",
            padx=10,
            pady=4,
            command=self.choose_save_dir,
        ).pack(side="left", padx=(0, 5))

        FlatButton(
            folder_row,
            text="打开",
            font=(ui_font, fs(9), "bold"),
            bg="#F1F5F9",
            fg="#334155",
            hover_bg="#E2E8F0",
            hover_fg="#0F172A",
            padx=10,
            pady=4,
            command=self.open_save_dir,
        ).pack(side="right")

        tk.Frame(net_card, height=1, bg="#F1F5F9").pack(fill="x", pady=9)

        port_hdr = tk.Frame(net_card, bg="#FFFFFF")
        port_hdr.pack(fill="x", pady=(0, 5))

        tk.Label(
            port_hdr,
            text="服务监听端口",
            font=(ui_font, fs(9), "bold"),
            bg="#FFFFFF",
            fg="#64748B",
        ).pack(side="left")

        tk.Label(
            port_hdr,
            text="1024 ~ 65535（默认 8787）",
            font=(ui_font, fs(8)),
            bg="#FFFFFF",
            fg="#94A3B8",
        ).pack(side="right")

        port_row = tk.Frame(net_card, bg="#FFFFFF")
        port_row.pack(fill="x")

        self.port_entry = tk.Entry(
            port_row,
            textvariable=self.port_var,
            font=(mono_font, fs(9), "bold"),
            bg="#EEF2F7",
            fg="#0F172A",
            insertbackground="#2563EB",
            relief="flat",
            bd=4,
            highlightthickness=0,
        )
        self.port_entry.pack(side="left", fill="x", expand=True, padx=(0, 6))
        self.port_entry.bind("<Return>", lambda _e: self.apply_server_port())

        FlatButton(
            port_row,
            text="默认",
            font=(ui_font, fs(9), "bold"),
            bg="#F1F5F9",
            fg="#334155",
            hover_bg="#E2E8F0",
            hover_fg="#0F172A",
            padx=10,
            pady=4,
            command=self.reset_default_port,
        ).pack(side="left", padx=(0, 5))

        self.apply_port_btn = FlatButton(
            port_row,
            text="应用",
            font=(ui_font, fs(9), "bold"),
            bg="#EFF6FF",
            fg="#2563EB",
            hover_bg="#DBEAFE",
            hover_fg="#1D4ED8",
            padx=11,
            pady=4,
            command=self.apply_server_port,
        )
        self.apply_port_btn.pack(side="right")

        # Settings Group 2: Remote Control & AI Model Card
        remote_card = tk.Frame(
            settings_body,
            bg="#FFFFFF",
            highlightbackground="#E2E8F0",
            highlightthickness=1,
            padx=14,
            pady=4,
        )
        remote_card.pack(fill="x", pady=(0, 10))

        self.remote_ctrl_var = tk.BooleanVar(
            value=bool(current_settings.get("remote_control_enabled", True))
        )
        self._add_toggle_row(
            remote_card,
            title="允许开启网页远程控制",
            subtitle="允许在 iPhone / iPad / Mac 浏览器实时查看并操控本机",
            variable=self.remote_ctrl_var,
            command=self.toggle_remote_control,
            show_divider=True,
        )

        rc_pin_area = tk.Frame(remote_card, bg="#FFFFFF", pady=8)
        rc_pin_area.pack(fill="x")

        rc_top = tk.Frame(rc_pin_area, bg="#FFFFFF")
        rc_top.pack(fill="x", pady=(0, 6))

        tk.Label(
            rc_top,
            text="访问 PIN 码",
            font=(ui_font, fs(9), "bold"),
            bg="#FFFFFF",
            fg="#64748B",
        ).pack(side="left")

        tk.Label(
            rc_top,
            text="留空保存为免密直连",
            font=(ui_font, fs(8)),
            bg="#FFFFFF",
            fg="#94A3B8",
        ).pack(side="right")

        rc_row = tk.Frame(rc_pin_area, bg="#FFFFFF")
        rc_row.pack(fill="x")

        self.pin_entry = tk.Entry(
            rc_row,
            textvariable=self.remote_pin_var,
            font=(mono_font, fs(10), "bold"),
            bg="#EEF2F7",
            fg="#0F172A",
            disabledbackground="#F1F5F9",
            disabledforeground="#94A3B8",
            insertbackground="#2563EB",
            relief="flat",
            bd=5,
            highlightthickness=0,
        )
        self.pin_entry.pack(side="left", fill="x", expand=True, padx=(0, 8))
        self.pin_entry.bind("<Return>", lambda _e: self.save_remote_pin())

        self.rand_pin_btn = FlatButton(
            rc_row,
            text="随机",
            font=(ui_font, fs(9), "bold"),
            bg="#F1F5F9",
            fg="#334155",
            hover_bg="#E2E8F0",
            hover_fg="#0F172A",
            padx=11,
            pady=5,
            command=self.randomize_remote_pin,
        )
        self.rand_pin_btn.pack(side="left", padx=(0, 6))

        self.save_pin_btn = FlatButton(
            rc_row,
            text="保存",
            font=(ui_font, fs(9), "bold"),
            bg="#EFF6FF",
            fg="#2563EB",
            hover_bg="#DBEAFE",
            hover_fg="#1D4ED8",
            padx=13,
            pady=5,
            command=self.save_remote_pin,
        )
        self.save_pin_btn.pack(side="right")

        tk.Frame(remote_card, height=1, bg="#F1F5F9").pack(fill="x", pady=(4, 0))
        ai_https_row = tk.Frame(remote_card, bg="#FFFFFF", pady=8)
        ai_https_row.pack(fill="x")

        tk.Label(
            ai_https_row,
            text="AI 操控模型",
            font=(ui_font, fs(9)),
            bg="#FFFFFF",
            fg="#64748B",
        ).pack(side="left", padx=(0, 8))

        # Pack action button RIGHT FIRST so long badge text never pushes it off-screen on macOS!
        self.open_ai_cfg_btn = FlatButton(
            ai_https_row,
            text="配置模型",
            font=(ui_font, fs(9), "bold"),
            bg="#EFF6FF",
            fg="#2563EB",
            hover_bg="#DBEAFE",
            hover_fg="#1D4ED8",
            padx=11,
            pady=4,
            command=self.open_ai_config_dialog,
        )
        self.open_ai_cfg_btn.pack(side="right", padx=(8, 0))

        self.https_ai_badge = tk.Label(
            ai_https_row,
            text="",
            font=(mono_font, fs(8), "bold"),
            bg="#EFF6FF",
            fg="#1D4ED8",
            padx=6,
            pady=2,
        )
        self.https_ai_badge.pack(side="left")

        if self._is_win:
            elevated = windows_admin()
            row = tk.Frame(remote_card, bg="#FFFFFF", pady=6)
            row.pack(fill="x")
            tk.Label(row, text="Windows 权限", font=(ui_font, fs(9)), bg="#FFFFFF",
                     fg="#64748B").pack(side="left", padx=(0, 8))
            tk.Label(row, text="管理员" if elevated else "普通用户",
                     font=(ui_font, fs(8), "bold"), bg="#FEF3C7" if elevated else "#F1F5F9",
                     fg="#92400E" if elevated else "#334155", padx=6, pady=2).pack(side="left")
            if not elevated:
                FlatButton(row, text="以管理员身份重启", font=(ui_font, fs(9), "bold"),
                           bg="#EFF6FF", fg="#2563EB", hover_bg="#DBEAFE", hover_fg="#1D4ED8",
                           padx=10, pady=4, command=self.restart_as_admin).pack(side="right")

            tk.Frame(remote_card, height=1, bg="#F1F5F9").pack(fill="x", pady=(2, 0))
            cap_row = tk.Frame(remote_card, bg="#FFFFFF", pady=7)
            cap_row.pack(fill="x")
            tk.Label(
                cap_row,
                text="采集引擎",
                font=(ui_font, fs(9)),
                bg="#FFFFFF",
                fg="#64748B",
            ).pack(side="left", padx=(0, 8))
            cap_pills = tk.Frame(cap_row, bg="#F1F5F9", padx=2, pady=2)
            cap_pills.pack(side="right")
            self._cap_backend_btns = {}
            cur_backend = str(current_settings.get("capture_backend", "auto") or "auto")
            for key, label in (("auto", "自动"), ("wgc", "WGC"), ("dxgi", "DXGI")):
                btn = FlatButton(
                    cap_pills,
                    text=label,
                    font=(ui_font, fs(8), "bold"),
                    bg="#2563EB" if cur_backend == key else "#F1F5F9",
                    fg="#FFFFFF" if cur_backend == key else "#475569",
                    hover_bg="#1D4ED8" if cur_backend == key else "#E2E8F0",
                    hover_fg="#FFFFFF" if cur_backend == key else "#0F172A",
                    padx=9,
                    pady=3,
                    command=lambda m=key: self.set_capture_backend(m),
                )
                btn.pack(side="left", padx=1)
                self._cap_backend_btns[key] = btn

        if self._is_mac:
            tk.Frame(remote_card, height=1, bg="#F1F5F9").pack(fill="x", pady=(4, 0))
            mac_perm_row = tk.Frame(remote_card, bg="#FFFFFF", pady=8)
            mac_perm_row.pack(fill="x")

            tk.Label(
                mac_perm_row,
                text="macOS 远控权限",
                font=(ui_font, fs(9)),
                bg="#FFFFFF",
                fg="#64748B",
            ).pack(side="left", padx=(0, 8))

            self.mac_perm_badge = tk.Label(
                mac_perm_row,
                text="",
                font=(ui_font, fs(8), "bold"),
                bg="#DCFCE7",
                fg="#15803D",
                padx=6,
                pady=2,
            )
            self.mac_perm_badge.pack(side="left")

            self.mac_perm_btn = FlatButton(
                mac_perm_row,
                text="重置并授权",
                font=(ui_font, fs(9), "bold"),
                bg="#EFF6FF",
                fg="#2563EB",
                hover_bg="#DBEAFE",
                hover_fg="#1D4ED8",
                padx=11,
                pady=4,
                command=self.reauthorize_macos_permissions,
            )
            self.mac_perm_btn.pack(side="right")

        # Settings Group 3: System & Shortcut Toggles (inside scrollable body)
        toggles_card = tk.Frame(
            settings_body,
            bg="#FFFFFF",
            highlightbackground="#E2E8F0",
            highlightthickness=1,
            padx=14,
            pady=4,
        )
        toggles_card.pack(fill="x", pady=(0, 4))

        self.watcher_var = tk.BooleanVar(value=bool(current_settings.get("watcher_enabled", True)))
        self._add_toggle_row(
            toggles_card,
            title=f"监听本机 {copy_key} 剪贴板",
            subtitle="复制文字或截图时自动同步到网页端",
            variable=self.watcher_var,
            command=self.toggle_watcher,
            show_divider=True,
        )

        self.auto_sync_var = tk.BooleanVar(value=bool(current_settings.get("auto_sync_to_windows", True)))
        self._add_toggle_row(
            toggles_card,
            title=f"自动写入 {os_label} 剪贴板",
            subtitle="其他设备发送的内容可直接在本机粘贴",
            variable=self.auto_sync_var,
            command=self.toggle_auto_sync,
            show_divider=True,
        )

        if self._is_win or self._is_mac:
            self.screenshot_hk_var = tk.BooleanVar(
                value=bool(current_settings.get("screenshot_hotkey_enabled", True))
            )
            hk_label = "启用 Control+1 快捷截图" if self._is_mac else "启用 Ctrl+1 快捷截图"
            hk_sub = (
                "支持区域标注、长截图与剪贴板同步"
                if self._is_mac
                else "支持窗口吸附、长截图、OCR 识别与图形马赛克标注"
            )
            self._add_toggle_row(
                toggles_card,
                title=hk_label,
                subtitle=hk_sub,
                variable=self.screenshot_hk_var,
                command=self.toggle_screenshot_hotkey,
                show_divider=True,
            )

        self.autostart_var = tk.BooleanVar(value=is_autostart_enabled())
        self._add_toggle_row(
            toggles_card,
            title="开机自动静默启动",
            subtitle="登录系统时自动在后台驻留运行，不弹窗打扰",
            variable=self.autostart_var,
            command=self.toggle_autostart,
            show_divider=False,
        )

        # Sticky Footer contents (ver_card was already packed at bottom of settings_frame)
        tk.Label(
            ver_card,
            text="软件版本",
            font=(ui_font, fs(9)),
            bg="#FFFFFF",
            fg="#64748B",
        ).pack(side="left", padx=(0, 8))

        tk.Label(
            ver_card,
            text=APP_VERSION,
            font=(mono_font, fs(9), "bold"),
            bg="#FFFFFF",
            fg="#0F172A",
        ).pack(side="left", padx=(0, 8))

        self.settings_ver_badge = tk.Label(
            ver_card,
            text="",
            font=(ui_font, fs(8), "bold"),
            bg="#FFFFFF",
            fg="#64748B",
            padx=6,
            pady=2,
        )
        self.settings_ver_badge.pack(side="left")

        self.check_upd_btn = FlatButton(
            ver_card,
            text="检查更新",
            font=(ui_font, fs(9), "bold"),
            bg="#EFF6FF",
            fg="#2563EB",
            hover_bg="#DBEAFE",
            hover_fg="#1D4ED8",
            padx=12,
            pady=4,
            command=self._on_settings_update_click,
        )
        self.check_upd_btn.pack(side="right")

        self._refresh_remote_ui_state()
        self._refresh_tailscale_ui()

        if self._is_mac:
            FlatButton(
                self.settings_frame,
                text="退出 LanBridge 服务",
                font=(ui_font, fs(9), "bold"),
                bg="#FEE2E2",
                fg="#DC2626",
                hover_bg="#FECACA",
                hover_fg="#B91C1C",
                pady=8,
                command=self.quit_app,
            ).pack(fill="x", pady=(12, 0))

    def _add_toggle_row(
        self,
        parent: tk.Frame,
        title: str,
        subtitle: str,
        variable: tk.BooleanVar,
        command: Callable[[], None],
        show_divider: bool = True,
    ):
        row = tk.Frame(parent, bg="#FFFFFF", pady=9)
        row.pack(fill="x")

        text_col = tk.Frame(row, bg="#FFFFFF")
        text_col.pack(side="left", fill="x", expand=True, padx=(0, 12))

        tk.Label(
            text_col,
            text=title,
            font=(self._ui_font, self._fs(9), "bold"),
            bg="#FFFFFF",
            fg="#0F172A",
            anchor="w",
        ).pack(fill="x")

        tk.Label(
            text_col,
            text=subtitle,
            font=(self._ui_font, self._fs(8)),
            bg="#FFFFFF",
            fg="#64748B",
            anchor="w",
        ).pack(fill="x")

        sw = PillToggle(row, variable=variable, command=command, bg="#FFFFFF")
        sw.pack(side="right")

        if show_divider:
            tk.Frame(parent, height=1, bg="#F1F5F9").pack(fill="x")

    # ==================== Self-Update (China No-VPN Multi-Mirror + SHA-256) ====================

    def _on_settings_update_click(self):
        if self._upd_info and self._upd_info.get("has_update"):
            self.open_update_dialog()
            return
        self.trigger_update_check(manual=True)

    def trigger_update_check(self, manual: bool = False):
        if self._upd_checking or self._closing:
            return
        self._upd_checking = True
        if manual:
            self.check_upd_btn.configure(text="检查中...", state="disabled")

        def _worker():
            res = check_for_updates(APP_VERSION)

            def _apply():
                self._upd_checking = False
                self.check_upd_btn.configure(state="normal")
                if not res.get("ok"):
                    self.check_upd_btn.configure(text="检查更新", bg="#EFF6FF", fg="#2563EB")
                    if manual and messagebox is not None:
                        err_msg = res.get("error") or "网络连接异常，请稍后再试"
                        details = (res.get("details") or "").strip()
                        if details:
                            err_msg = f"{err_msg}\n\n诊断详情：{details[:220]}"
                        messagebox.showwarning("检查更新失败", err_msg)
                    return

                self._upd_info = res
                if res.get("has_update"):
                    new_ver = res["latest_version"]
                    self.update_pill_btn.configure(text=f"↑ 新版 {new_ver}")
                    if not self.update_pill_btn.winfo_ismapped():
                        self.update_pill_btn.pack(side="right", padx=(0, 8))
                    self.settings_ver_badge.configure(
                        text=f" 可升级 {new_ver} ", bg="#DBEAFE", fg="#1D4ED8"
                    )
                    self.check_upd_btn.configure(text="立即更新", bg="#DBEAFE", fg="#1D4ED8")
                    if manual:
                        self.open_update_dialog()
                else:
                    if self.update_pill_btn.winfo_ismapped():
                        self.update_pill_btn.pack_forget()
                    self.settings_ver_badge.configure(
                        text=" 已是最新 ", bg="#DCFCE7", fg="#15803D"
                    )
                    self.check_upd_btn.configure(text="检查更新", bg="#EFF6FF", fg="#2563EB")

            self._ui_cb_queue.put(_apply)

        threading.Thread(target=_worker, name="LanBridgeUpdateCheck", daemon=True).start()

    def open_update_dialog(self):
        info = self._upd_info
        if not info or not info.get("has_update"):
            self.trigger_update_check(manual=True)
            return

        if self._upd_win is not None and self._upd_win.winfo_exists():
            self._upd_win.lift()
            self._upd_win.focus_force()
            return

        win = tk.Toplevel(self.root)
        win.title(f"LanBridge 在线更新 · {info['latest_version']}")
        win.configure(bg="#F4F6F9")
        win.resizable(False, False)
        win.transient(self.root)
        if self._is_win:
            try:
                win.iconbitmap(ensure_tray_icon_file(ICON_PATH))
            except Exception:
                pass
        self._upd_win = win

        ui_font = self._ui_font
        mono_font = self._mono_font
        fs = self._fs

        wrap = tk.Frame(win, bg="#F4F6F9", padx=20, pady=18)
        wrap.pack(fill="both", expand=True)

        # Header
        hdr = tk.Frame(wrap, bg="#F4F6F9")
        hdr.pack(fill="x", pady=(0, 12))

        tk.Label(
            hdr,
            text=f"发现新版本 {info['latest_version']}",
            font=(ui_font, fs(13), "bold"),
            bg="#F4F6F9",
            fg="#0F172A",
        ).pack(anchor="w")

        tk.Label(
            hdr,
            text=f"当前版本 {info['current_version']}  ·  原地覆盖升级，自动保留全部剪贴板与配置",
            font=(ui_font, fs(8)),
            bg="#F4F6F9",
            fg="#64748B",
        ).pack(anchor="w", pady=(3, 0))

        # Release Notes Card
        notes_card = tk.Frame(
            wrap,
            bg="#FFFFFF",
            highlightbackground="#E2E8F0",
            highlightthickness=1,
            padx=12,
            pady=10,
        )
        notes_card.pack(fill="x", pady=(0, 10))

        tk.Label(
            notes_card,
            text=f"更新说明 ({info.get('asset_name', '')})",
            font=(ui_font, fs(8), "bold"),
            bg="#FFFFFF",
            fg="#64748B",
        ).pack(anchor="w", pady=(0, 6))

        notes_txt = tk.Text(
            notes_card,
            height=6,
            width=46,
            font=(ui_font, fs(9)),
            bg="#F1F5F9",
            fg="#1E293B",
            relief="flat",
            bd=6,
            highlightthickness=0,
            wrap="word",
        )
        raw_notes = (info.get("release_notes") or "").strip() or f"LanBridge {info['latest_version']} 正式版更新。"
        notes_txt.insert("1.0", raw_notes[:1800])
        notes_txt.configure(state="disabled")
        notes_txt.pack(fill="x")

        # Download Route Selector (China No-VPN Acceleration)
        route_card = tk.Frame(
            wrap,
            bg="#FFFFFF",
            highlightbackground="#E2E8F0",
            highlightthickness=1,
            padx=12,
            pady=10,
        )
        route_card.pack(fill="x", pady=(0, 12))

        tk.Label(
            route_card,
            text="下载线路（国内免 VPN 智能测速切换 + 官方 SHA-256 强校验）",
            font=(ui_font, fs(8), "bold"),
            bg="#FFFFFF",
            fg="#64748B",
        ).pack(anchor="w", pady=(0, 7))

        route_row = tk.Frame(route_card, bg="#FFFFFF")
        route_row.pack(fill="x")

        self._upd_route_var = tk.StringVar(value="auto")
        route_opts = [
            ("auto", "智能加速"),
            ("ghfast", "国内镜像 1"),
            ("gh_proxy", "国内镜像 2"),
            ("github_sysproxy", "GitHub 官方"),
        ]
        route_btns: dict = {}

        def _select_route(rid: str):
            if self._upd_downloading:
                return
            self._upd_route_var.set(rid)
            for k, b in route_btns.items():
                if k == rid:
                    b.configure(bg="#DBEAFE", fg="#1D4ED8")
                else:
                    b.configure(bg="#F1F5F9", fg="#475569")

        for rid, rlabel in route_opts:
            b = tk.Label(
                route_row,
                text=rlabel,
                font=(ui_font, fs(8), "bold"),
                bg="#DBEAFE" if rid == "auto" else "#F1F5F9",
                fg="#1D4ED8" if rid == "auto" else "#475569",
                padx=9,
                pady=4,
                cursor="hand2",
            )
            b.pack(side="left", padx=(0, 6))
            b.bind("<Button-1>", lambda _e, r=rid: _select_route(r))
            route_btns[rid] = b

        # Progress Bar & Live Speed Label
        prog_wrap = tk.Frame(wrap, bg="#F4F6F9")
        prog_wrap.pack(fill="x", pady=(0, 12))

        bar_width = 416 if self._is_mac else 396
        bar_canvas = tk.Canvas(
            prog_wrap,
            width=bar_width,
            height=8,
            bg="#E2E8F0",
            highlightthickness=0,
            bd=0,
        )
        bar_canvas.pack(fill="x", pady=(0, 6))
        bar_fill = bar_canvas.create_rectangle(0, 0, 0, 8, fill="#2563EB", width=0)

        status_var = tk.StringVar(value="准备就绪 · 下载完成后自动校验 SHA-256 并原地覆盖重启")
        tk.Label(
            prog_wrap,
            textvariable=status_var,
            font=(mono_font, fs(8)),
            bg="#F4F6F9",
            fg="#475569",
            anchor="w",
        ).pack(fill="x")

        def _set_progress(pct: float, msg: str, color: str = "#2563EB"):
            if not win.winfo_exists():
                return
            px = int(max(0.0, min(100.0, pct)) / 100.0 * bar_width)
            bar_canvas.coords(bar_fill, 0, 0, px, 8)
            bar_canvas.itemconfigure(bar_fill, fill=color)
            status_var.set(msg)

        # Action Buttons
        btn_col = tk.Frame(wrap, bg="#F4F6F9")
        btn_col.pack(fill="x")

        def _start_or_cancel_download():
            if self._upd_downloading:
                if self._upd_cancel_evt:
                    self._upd_cancel_evt.set()
                return

            self._upd_downloading = True
            cancel_evt = threading.Event()
            self._upd_cancel_evt = cancel_evt
            start_btn.configure(bg="#64748B", hover_bg="#475569", text="取消下载")
            chosen_route = self._upd_route_var.get()

            def _on_prog(ev: dict):
                pct = float(ev.get("percent") or 0.0)
                detail = str(ev.get("detail") or "")
                self._ui_cb_queue.put(lambda p=pct, d=detail: _set_progress(p, d))

            def _dl_worker():
                try:
                    pkg_path = download_and_verify_update(
                        info,
                        preferred_route_id=chosen_route,
                        on_progress=_on_prog,
                        cancel_event=cancel_evt,
                    )

                    def _apply_now():
                        self._upd_downloading = False
                        if not win.winfo_exists():
                            return
                        _set_progress(100.0, "SHA-256 校验通过！正在原地覆盖并重启新版...", "#16A34A")
                        start_btn.set_enabled(False, "正在重启应用更新...")
                        win.update_idletasks()
                        should_quit, msg = apply_verified_update_and_relaunch(pkg_path)
                        if should_quit:
                            self.root.after(250, self.quit_app)
                        else:
                            _set_progress(100.0, "更新包已准备完成", "#16A34A")
                            start_btn.configure(bg="#2563EB", hover_bg="#1D4ED8")
                            start_btn.set_enabled(True, "已完成")
                            if messagebox is not None:
                                messagebox.showinfo("更新已就绪", msg, parent=win)

                    self._ui_cb_queue.put(_apply_now)
                except InterruptedError:
                    def _on_cancel():
                        self._upd_downloading = False
                        if not win.winfo_exists():
                            return
                        _set_progress(0.0, "已取消下载，可重新点击开始或切换线路")
                        start_btn.configure(bg="#2563EB", hover_bg="#1D4ED8")
                        start_btn.set_enabled(True, "一键下载并覆盖更新")

                    self._ui_cb_queue.put(_on_cancel)
                except Exception as err:
                    err_txt = str(err)

                    def _on_err():
                        self._upd_downloading = False
                        if not win.winfo_exists():
                            return
                        _set_progress(100.0, f"下载或校验未通过：{err_txt[:60]}", "#DC2626")
                        start_btn.configure(bg="#2563EB", hover_bg="#1D4ED8")
                        start_btn.set_enabled(True, "重试下载并覆盖更新")
                        if messagebox is not None:
                            messagebox.showwarning(
                                "在线更新失败",
                                f"{err_txt}\n\n你也可以切换上方其他下载线路重试，或点击「浏览器手动下载」。",
                                parent=win,
                            )

                    self._ui_cb_queue.put(_on_err)

            threading.Thread(target=_dl_worker, name="LanBridgeUpdateDownload", daemon=True).start()

        start_btn = SolidPrimaryButton(
            btn_col,
            text="一键下载并覆盖更新",
            font=(ui_font, fs(10), "bold"),
            pady=10 if self._is_mac else 9,
            command=_start_or_cancel_download,
        )
        start_btn.pack(fill="x", pady=(0, 8))

        bottom_links = tk.Frame(btn_col, bg="#F4F6F9")
        bottom_links.pack(fill="x")

        FlatButton(
            bottom_links,
            text="浏览器手动下载 (GitHub Release)",
            font=(ui_font, fs(8), "bold"),
            bg="#F4F6F9",
            fg="#2563EB",
            hover_bg="#EFF6FF",
            hover_fg="#1D4ED8",
            padx=8,
            pady=4,
            command=lambda: webbrowser.open(info["release_url"]),
        ).pack(side="left")

        def _on_close_upd():
            if self._upd_downloading and self._upd_cancel_evt:
                self._upd_cancel_evt.set()
            self._upd_downloading = False
            win.destroy()

        FlatButton(
            bottom_links,
            text="稍后更新",
            font=(ui_font, fs(8)),
            bg="#F4F6F9",
            fg="#64748B",
            hover_bg="#E2E8F0",
            hover_fg="#0F172A",
            padx=10,
            pady=4,
            command=_on_close_upd,
        ).pack(side="right")

        win.protocol("WM_DELETE_WINDOW", _on_close_upd)
        win.update_idletasks()
        w = 456 if self._is_mac else 436
        req_h = win.winfo_reqheight()
        rx = self.root.winfo_x() + max(0, (self.WIN_WIDTH - w) // 2)
        ry = max(20, self.root.winfo_y() - 20)
        win.geometry(f"{w}x{req_h}+{rx}+{ry}")

    # ==================== Tailscale WAN P2P Integration ====================

    def _start_tailscale_watcher(self):
        def _worker():
            last_sig = (self._ts_info.get("state"), self._ts_info.get("ip"))
            while not self._closing:
                time.sleep(3.5)
                if self._closing:
                    break
                try:
                    info = get_tailscale_info(self.port, force_refresh=True)
                    sig = (info.get("state"), info.get("ip"))
                    if sig != last_sig:
                        last_sig = sig
                        self._ts_queue.put(info)
                        if self.bus:
                            self.bus.publish("tailscale_updated", info)
                except Exception:
                    pass

        threading.Thread(target=_worker, name="LanBridgeTailscaleProbe", daemon=True).start()
        self.root.after(400, self._poll_tailscale_queue)

    def _drain_ui_cb_queue(self):
        try:
            while True:
                cb = self._ui_cb_queue.get_nowait()
                try:
                    cb()
                except Exception:
                    pass
        except queue.Empty:
            pass

    def _poll_mac_hotkey(self):
        """Dedicated ~60Hz Control+1 poll on macOS so the overlay opens within one frame of the key press."""
        if self._closing:
            return
        try:
            if self.hotkey_mgr is not None and self.hotkey_mgr.poll() > 0:
                self._drain_ui_cb_queue()
        except Exception:
            pass
        self.root.after(15, self._poll_mac_hotkey)

    def _poll_tailscale_queue(self):
        if self._closing:
            return
        try:
            while True:
                cb = self._ui_cb_queue.get_nowait()
                try:
                    cb()
                except Exception:
                    pass
        except queue.Empty:
            pass
        try:
            while True:
                info = self._ts_queue.get_nowait()
                self._ts_info = info
                self._refresh_tailscale_ui()
        except queue.Empty:
            pass

        if self._is_mac:
            self._mac_perm_ticks += 1
            if self._mac_perm_ticks >= 25:
                self._mac_perm_ticks = 0
                cur_scr = macos_has_screen_capture_access()
                cur_ax = macos_has_accessibility_access()
                if cur_scr != self._mac_screen_ok or cur_ax != self._mac_ax_ok:
                    self._mac_screen_ok = cur_scr
                    self._mac_ax_ok = cur_ax
                    self._refresh_remote_ui_state()
        self.root.after(60, self._poll_tailscale_queue)

    def _refresh_tailscale_ui(self):
        st = self._ts_info.get("state", "not_installed")
        ts_url = self._ts_info.get("url", "")

        if st == "running" and ts_url:
            self.main_ts_value_lbl.configure(
                text=ts_url, font=(self._mono_font, self._fs(9), "bold"), fg="#0F172A"
            )
            self.main_ts_badge.configure(text=" P2P 已连通 ", bg="#DCFCE7", fg="#15803D")
            self.main_ts_btn.configure(
                text="复制", bg="#EFF6FF", fg="#2563EB", hover_bg="#DBEAFE", hover_fg="#1D4ED8"
            )
        elif st in ("stopped", "needs_login"):
            self.main_ts_value_lbl.configure(
                text="Tailscale 未连接", font=(self._ui_font, self._fs(9)), fg="#64748B"
            )
            self.main_ts_badge.configure(text=" 待登录 ", bg="#FEF3C7", fg="#B45309")
            self.main_ts_btn.configure(
                text="启动", bg="#EFF6FF", fg="#2563EB", hover_bg="#DBEAFE", hover_fg="#1D4ED8"
            )
        else:
            self.main_ts_value_lbl.configure(
                text="Tailscale 异地组网", font=(self._ui_font, self._fs(9)), fg="#64748B"
            )
            self.main_ts_badge.configure(text=" 未开启 ", bg="#F1F5F9", fg="#64748B")
            self.main_ts_btn.configure(
                text="配置", bg="#F1F5F9", fg="#334155", hover_bg="#EFF6FF", hover_fg="#2563EB"
            )

        if self._ts_guide_win is not None and self._ts_guide_win.winfo_exists():
            self._update_guide_status_labels()

    def _on_main_tailscale_action(self):
        st = self._ts_info.get("state", "not_installed")
        ts_url = self._ts_info.get("url", "")
        if st == "running" and ts_url:
            try:
                self.root.clipboard_clear()
                self.root.clipboard_append(ts_url)
                self.root.update()
                self.main_ts_btn.configure(text="已复制", bg="#DCFCE7", fg="#15803D")
                self.root.after(1600, self._refresh_tailscale_ui)
            except Exception:
                pass
            return

        if st in ("stopped", "needs_login"):
            if launch_tailscale_client():
                self.main_ts_btn.configure(text="启动中...", bg="#F1F5F9", fg="#64748B")
                self.root.after(2200, self._manual_refresh_tailscale)
                return

        self.open_tailscale_guide()

    def _manual_refresh_tailscale(self):
        self._ts_info = get_tailscale_info(self.port, force_refresh=True)
        self._refresh_tailscale_ui()
        if self.bus:
            self.bus.publish("tailscale_updated", self._ts_info)

    def open_tailscale_guide(self):
        if self._ts_guide_win is not None and self._ts_guide_win.winfo_exists():
            self._ts_guide_win.lift()
            self._ts_guide_win.focus_force()
            return

        win = tk.Toplevel(self.root)
        win.title("配置外网 P2P 直连 · Tailscale")
        win.configure(bg="#F4F6F9")
        win.resizable(False, False)
        if self._is_win and os.path.isfile(ICON_PATH):
            try:
                win.iconbitmap(ICON_PATH)
            except Exception:
                pass
        self._ts_guide_win = win

        box = tk.Frame(win, bg="#F4F6F9", padx=22, pady=18)
        box.pack(fill="both", expand=True)

        hdr = tk.Frame(box, bg="#F4F6F9")
        hdr.pack(fill="x", pady=(0, 12))

        fs = self._fs
        tk.Label(
            hdr,
            text="Tailscale 异地外网 P2P 直连",
            font=(self._ui_font, fs(12), "bold"),
            bg="#F4F6F9",
            fg="#0F172A",
        ).pack(side="left")

        self._guide_badge = tk.Label(
            hdr,
            text="",
            font=(self._ui_font, fs(8), "bold"),
            bg="#F1F5F9",
            fg="#64748B",
            padx=7,
            pady=2,
        )
        self._guide_badge.pack(side="right")

        steps_card = tk.Frame(
            box,
            bg="#FFFFFF",
            highlightbackground="#E2E8F0",
            highlightthickness=1,
            padx=16,
            pady=14,
        )
        steps_card.pack(fill="x", pady=(0, 12))

        steps = [
            ("1. 本机安装并登录", "在当前电脑安装免费的 Tailscale 客户端并登录账号"),
            ("2. 手机 / iPad 登录同账号", "在 App Store / 安卓下载 Tailscale，登录同一账号开启开关"),
            ("3. 外网 5G 满速直连", "组网成功后自动生成 100.x.x.x 地址，外网浏览器直接打开即可控屏传文件"),
        ]
        for idx, (st_title, st_desc) in enumerate(steps):
            tk.Label(
                steps_card,
                text=st_title,
                font=(self._ui_font, fs(9), "bold"),
                bg="#FFFFFF",
                fg="#0F172A",
                anchor="w",
            ).pack(fill="x")
            tk.Label(
                steps_card,
                text=st_desc,
                font=(self._ui_font, fs(8)),
                bg="#FFFFFF",
                fg="#64748B",
                anchor="w",
            ).pack(fill="x", pady=(1, 8 if idx < 2 else 0))

        self._guide_status_lbl = tk.Label(
            box,
            text="",
            font=(self._ui_font, fs(9)),
            bg="#F4F6F9",
            fg="#334155",
            anchor="w",
        )
        self._guide_status_lbl.pack(fill="x", pady=(0, 6))

        self._guide_prog_bg = tk.Frame(box, bg="#E2E8F0", height=6)
        self._guide_prog_fill = tk.Frame(self._guide_prog_bg, bg="#2563EB", height=6, width=0)
        self._guide_prog_fill.place(x=0, y=0, relheight=1.0, relwidth=0.0)

        btn_row = tk.Frame(box, bg="#F4F6F9")
        btn_row.pack(fill="x", pady=(6, 0))

        has_winget = self._is_win and bool(shutil.which("winget"))
        if has_winget and not self._ts_info.get("installed"):
            self._winget_btn = FlatButton(
                btn_row,
                text="一键安装 Tailscale",
                font=(self._ui_font, fs(9), "bold"),
                bg="#2563EB",
                fg="#FFFFFF",
                hover_bg="#1D4ED8",
                hover_fg="#FFFFFF",
                padx=14,
                pady=7,
                command=self._install_tailscale_via_winget,
            )
            self._winget_btn.pack(side="left", padx=(0, 8))

        is_sec_dl = has_winget and not self._ts_info.get("installed")
        dl_bg = "#EFF6FF" if is_sec_dl else "#2563EB"
        dl_fg = "#2563EB" if is_sec_dl else "#FFFFFF"
        dl_hbg = "#DBEAFE" if is_sec_dl else "#1D4ED8"
        FlatButton(
            btn_row,
            text="前往官网下载",
            font=(self._ui_font, fs(9), "bold"),
            bg=dl_bg,
            fg=dl_fg,
            hover_bg=dl_hbg,
            hover_fg=dl_fg,
            padx=14,
            pady=7,
            command=lambda: webbrowser.open("https://tailscale.com/download"),
        ).pack(side="left", padx=(0, 8))

        FlatButton(
            btn_row,
            text="刷新检测",
            font=(self._ui_font, fs(9), "bold"),
            bg="#E4EAF2",
            fg="#1E293B",
            hover_bg="#DBEAFE",
            hover_fg="#1D4ED8",
            padx=12,
            pady=7,
            command=self._manual_refresh_tailscale,
        ).pack(side="left")

        FlatButton(
            btn_row,
            text="关闭",
            font=(self._ui_font, fs(9), "bold"),
            bg="#E8EDF5",
            fg="#334155",
            hover_bg="#DCE3EE",
            hover_fg="#0F172A",
            padx=12,
            pady=7,
            command=win.destroy,
        ).pack(side="right")

        self._update_guide_status_labels()
        win.update_idletasks()
        w = max(436, win.winfo_reqwidth())
        h = win.winfo_reqheight()
        rx = self.root.winfo_x() + (self.WIN_WIDTH - w) // 2
        ry = self.root.winfo_y() + 24
        win.geometry(f"{w}x{h}+{max(0, rx)}+{max(0, ry)}")

    def _update_guide_status_labels(self):
        if self._ts_guide_win is None or not self._ts_guide_win.winfo_exists():
            return
        st = self._ts_info.get("state", "not_installed")
        ts_url = self._ts_info.get("url", "")
        if st == "running" and ts_url:
            self._guide_badge.configure(text=" ✓ P2P 已连通 ", bg="#DCFCE7", fg="#15803D")
            self._guide_status_lbl.configure(
                text=f"外网直连地址已就绪：{ts_url}", fg="#15803D"
            )
        elif st in ("stopped", "needs_login"):
            self._guide_badge.configure(text=" 待登录连接 ", bg="#FEF3C7", fg="#B45309")
            self._guide_status_lbl.configure(
                text="检测到已安装 Tailscale，请在右下角托盘登录并连接 Tailscale。", fg="#B45309"
            )
        else:
            self._guide_badge.configure(text=" 未检测到客户端 ", bg="#F1F5F9", fg="#64748B")
            self._guide_status_lbl.configure(
                text="安装并登录 Tailscale 后，此处会自动识别并展示 100.x.x.x 外网地址。", fg="#475569"
            )

    def _install_tailscale_via_winget(self):
        btn = getattr(self, "_winget_btn", None)
        if btn and btn.winfo_exists():
            btn.configure(state="disabled", text="安装进行中...")
        if hasattr(self, "_guide_prog_bg") and self._guide_prog_bg.winfo_exists():
            self._guide_prog_bg.pack(fill="x", pady=(0, 8), before=self._winget_btn.master)
            self._guide_prog_fill.place(x=0, y=0, relheight=1.0, relwidth=0.06)
        if hasattr(self, "_guide_status_lbl") and self._guide_status_lbl.winfo_exists():
            self._guide_status_lbl.configure(
                text="正在连接软件源并准备下载 Tailscale 安装包...",
                fg="#2563EB",
            )

        install_done = [False]

        def _poll_progress_ui():
            if install_done[0] or self._closing:
                return
            if self._ts_guide_win is None or not self._ts_guide_win.winfo_exists():
                return
            temp_root = os.environ.get("TEMP") or os.environ.get("LOCALAPPDATA", "")
            pattern = os.path.join(temp_root, "WinGet", "Tailscale.Tailscale*", "*.msi")
            files = glob.glob(pattern)
            if files:
                try:
                    latest = max(files, key=os.path.getmtime)
                    mb = os.path.getsize(latest) / (1024.0 * 1024.0)
                    est_total = 164.0
                    pct = min(0.92, max(0.08, (mb / est_total) * 0.88))
                    self._guide_prog_fill.place(x=0, y=0, relheight=1.0, relwidth=pct)
                    if mb >= 150.0:
                        self._guide_status_lbl.configure(
                            text=f"安装包已就绪 ({mb:.1f} MB)，正在执行系统安装（如弹权限确认请点是）...",
                            fg="#2563EB",
                        )
                    else:
                        self._guide_status_lbl.configure(
                            text=f"正在后台下载 Tailscale 安装包：已下载 {mb:.1f} MB ...",
                            fg="#2563EB",
                        )
                except Exception:
                    pass
            self.root.after(500, _poll_progress_ui)

        self.root.after(500, _poll_progress_ui)

        def _install_job():
            ok = False
            try:
                res = subprocess.run(
                    [
                        "winget",
                        "install",
                        "--id",
                        "Tailscale.Tailscale",
                        "-e",
                        "--accept-package-agreements",
                        "--accept-source-agreements",
                    ],
                    creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
                    timeout=360,
                )
                ok = res.returncode == 0
            except Exception:
                ok = False

            install_done[0] = True
            if ok:
                launch_tailscale_client()
            info = get_tailscale_info(self.port, force_refresh=True)
            self._ts_queue.put(info)

        threading.Thread(target=_install_job, name="TailscaleWingetInstall", daemon=True).start()

    # ==================== Service Start/Stop & Port Hot-Switch ====================

    def _update_urls_for_port(self, new_port: int):
        self.port = int(new_port)
        self.port_var.set(str(self.port))
        addrs = get_lan_addresses()
        self.lan_urls = [
            {"ip": a["ip"], "adapter": a["adapter"], "url": f"http://{a['ip']}:{self.port}"}
            for a in addrs
        ]
        self.primary_url = self.lan_urls[0]["url"] if self.lan_urls else f"http://127.0.0.1:{self.port}"
        self.adapter_name = self.lan_urls[0].get("adapter", "") if self.lan_urls else ""
        self.local_url = f"http://127.0.0.1:{self.port}"

        self.lan_entry.configure(state="normal")
        self.lan_entry.delete(0, "end")
        self.lan_entry.insert(0, self.primary_url)
        self.lan_entry.configure(state="readonly")

        self._ts_info = get_tailscale_info(self.port, force_refresh=True)
        self._refresh_tailscale_ui()
        self._refresh_service_ui_state()

    def _refresh_service_ui_state(self):
        running = bool(self.service_running_var.get())
        if running:
            self.status_badge_lbl.configure(text=" ● 运行中 ", bg="#DCFCE7", fg="#15803D")
            self.lan_entry.configure(fg="#0F172A")
            self.open_web_btn.set_enabled(True, "在浏览器打开")
            if getattr(self, "tray", None):
                self.tray.update_tooltip(f"LanBridge ({self.primary_url})")
            if hasattr(self, "https_ai_badge"):
                hp = self.flask_app.config.get("HTTPS_PORT") if self.flask_app else None
                if hp:
                    self.https_ai_badge.configure(
                        text=f" HTTPS :{hp} 已就绪 ", bg="#DCFCE7", fg="#15803D"
                    )
        else:
            self.status_badge_lbl.configure(text=" ○ 已停止 ", bg="#E2E8F0", fg="#64748B")
            self.lan_entry.configure(fg="#94A3B8")
            self.open_web_btn.set_enabled(False, "服务已暂停（开启上方开关即可恢复）")
            if getattr(self, "tray", None):
                self.tray.update_tooltip("LanBridge (已暂停)")
            if hasattr(self, "https_ai_badge"):
                self.https_ai_badge.configure(text=" 已暂停 ", bg="#F1F5F9", fg="#64748B")

    def _stop_http_service_sync(self):
        with self._svc_lock:
            srv = self.server
            self.server = None
            if self.bus is not None:
                try:
                    self.bus.close_all()
                except Exception:
                    pass
            if self.remote_mgr is not None:
                try:
                    self.remote_mgr.sidecar.stop()
                except Exception:
                    pass
            if self.watcher is not None:
                try:
                    self.watcher.stop()
                except Exception:
                    pass
            if srv is not None:
                try:
                    srv.shutdown()
                except Exception:
                    pass
                try:
                    srv.server_close()
                except Exception:
                    pass

    def _start_http_service_sync(self, port: int) -> tuple:
        with self._svc_lock:
            if self.server is not None:
                return True, ""
            if self.flask_app is None:
                return False, "内部应用实例未初始化"
            try:
                self.server = _start_werkzeug_server(self.flask_app, int(port))
            except OSError as e:
                self.server = None
                return False, f"端口 {port} 启动失败（可能已被其他程序占用）：\n{e}"
            if self.watcher is not None:
                cur_s = self.db.get_settings() if self.db else {"watcher_enabled": True}
                if cur_s.get("watcher_enabled", True):
                    try:
                        self.watcher.start()
                    except Exception:
                        pass
            return True, ""

    def toggle_service_running(self):
        if self._svc_transitioning:
            self.service_running_var.set(self.server is not None)
            self.service_switch.sync()
            return

        desired = bool(self.service_running_var.get())
        self._svc_transitioning = True

        def _job():
            err_msg = ""
            if desired:
                ok, err_msg = self._start_http_service_sync(self.port)
                final_state = ok
            else:
                self._stop_http_service_sync()
                final_state = False

            def _finish():
                self._svc_transitioning = False
                self.service_running_var.set(final_state)
                self.service_switch.sync()
                self._refresh_service_ui_state()
                if err_msg and messagebox is not None:
                    messagebox.showwarning("服务启动失败", err_msg)

            self._ui_cb_queue.put(_finish)

        threading.Thread(target=_job, name="LanBridgeServiceToggle", daemon=True).start()

    def reset_default_port(self):
        self.port_var.set("8787")
        self.apply_server_port()

    def apply_server_port(self):
        if self._svc_transitioning:
            return
        raw_str = (self.port_var.get() or "").strip()
        try:
            new_port = int(raw_str)
            if not (1024 <= new_port <= 65535):
                raise ValueError()
        except ValueError:
            if messagebox is not None:
                messagebox.showwarning("端口格式无效", "请输入 1024 ~ 65535 之间的整数端口号。")
            self.port_var.set(str(self.port))
            return

        if new_port == self.port:
            if self.db:
                self.db.set_server_port(new_port)
            self._flash_port_saved("已保存")
            return

        if not _is_tcp_port_free(new_port):
            if messagebox is not None:
                messagebox.showwarning(
                    "端口已被占用",
                    f"端口 {new_port} 当前已被本机其他程序占用，请尝试其他端口号（如 8788、9000）。",
                )
            return

        if self.db:
            self.db.set_server_port(new_port)

        was_running = bool(self.service_running_var.get()) and (self.server is not None)
        if not was_running:
            self._update_urls_for_port(new_port)
            self._flash_port_saved("已生效")
            return

        old_port = self.port
        self._svc_transitioning = True
        self.apply_port_btn.configure(text="切换中...", state="disabled")

        def _rebind_job():
            self._stop_http_service_sync()
            ok, err_msg = self._start_http_service_sync(new_port)
            active_port = new_port
            if not ok:
                # Roll back to previous working port if unexpected bind failure occurred
                if self.db:
                    self.db.set_server_port(old_port)
                rb_ok, _ = self._start_http_service_sync(old_port)
                active_port = old_port
                running_now = rb_ok
            else:
                running_now = True

            def _done():
                self._svc_transitioning = False
                self.apply_port_btn.configure(state="normal")
                self.service_running_var.set(running_now)
                self.service_switch.sync()
                self._update_urls_for_port(active_port)
                if ok:
                    self._flash_port_saved("已生效")
                elif err_msg and messagebox is not None:
                    self.apply_port_btn.configure(text="应用", bg="#EFF6FF", fg="#2563EB")
                    messagebox.showwarning("切换端口失败", err_msg)

            self._ui_cb_queue.put(_done)

        threading.Thread(target=_rebind_job, name="LanBridgePortRebind", daemon=True).start()

    def _flash_port_saved(self, label: str = "已生效"):
        self.apply_port_btn.configure(text=label, bg="#DCFCE7", fg="#15803D")
        self.root.after(
            1600,
            lambda: self.apply_port_btn.configure(text="应用", bg="#EFF6FF", fg="#2563EB"),
        )

    # ==================== Actions ====================

    def copy_lan_url(self):
        try:
            self.root.clipboard_clear()
            self.root.clipboard_append(self.primary_url)
            self.root.update()
            self.copy_btn.configure(text="已复制", bg="#DCFCE7", fg="#15803D")
            self.root.after(
                1600,
                lambda: self.copy_btn.configure(text="复制", bg="#EFF6FF", fg="#2563EB"),
            )
        except Exception:
            pass

    def choose_save_dir(self):
        if filedialog is None:
            return
        current = self.save_dir_var.get() or get_default_save_dir()
        chosen = filedialog.askdirectory(
            parent=self.root,
            initialdir=current if os.path.isdir(current) else os.path.expanduser("~"),
            title="选择上传文件的自动保存目录",
        )
        if not chosen:
            return
        try:
            if self.db:
                saved = self.db.set_save_dir(chosen)
                self.save_dir_var.set(saved)
                if self.bus:
                    self.bus.publish("settings_updated", self.db.get_settings())
        except Exception as e:
            if messagebox is not None:
                messagebox.showerror("更改目录失败", f"无法设置该保存目录：\n{e}")

    def open_save_dir(self):
        target = self.save_dir_var.get() or get_default_save_dir()
        try:
            os.makedirs(target, exist_ok=True)
            if sys.platform == "win32":
                os.startfile(target)
            elif sys.platform == "darwin":
                subprocess.Popen(["open", target])
            else:
                subprocess.Popen(["xdg-open", target])
        except Exception as e:
            if messagebox is not None:
                messagebox.showerror("打开目录失败", f"无法打开该目录：\n{e}")

    def _check_macos_tcc_on_startup(self):
        """
        Ad-hoc signed macOS builds change binary `cdhash` on every update, leaving a stale TCC
        entry that appears enabled in System Settings yet blocks screen capture and suppresses
        new authorization prompts. Detect binary changes automatically, reset the stale TCC record,
        and trigger a clean macOS ScreenCapture consent prompt for the new version.
        """
        if not self._is_mac or not is_frozen() or self._closing:
            return
        try:
            exe_hash = sha256_file(os.path.abspath(sys.executable))
        except Exception:
            exe_hash = "unknown"
        curr_sig = f"{APP_VERSION}:{exe_hash}"
        prev_sig = self.db.get_kv("macos_tcc_build_sig", "") if self.db else ""

        has_screen = macos_has_screen_capture_access()
        has_ax = macos_has_accessibility_access()
        self._mac_screen_ok = has_screen
        self._mac_ax_ok = has_ax

        if curr_sig != prev_sig:
            if self.db:
                try:
                    self.db.set_kv("macos_tcc_build_sig", curr_sig)
                except Exception:
                    pass
            if not has_screen or not has_ax:
                macos_reset_tcc_permissions(
                    reset_screen=(not has_screen),
                    reset_accessibility=(not has_ax),
                )
                self._mac_screen_ok = macos_has_screen_capture_access()
                self._mac_ax_ok = macos_has_accessibility_access()
                self._refresh_remote_ui_state()
                if bool(self.remote_ctrl_var.get()):
                    if not self._mac_screen_ok:
                        self.root.after(250, self._prompt_macos_screen_after_reset)
                    if not self._mac_ax_ok:
                        self.root.after(550, self._prompt_macos_ax_after_reset)
                    return

        self._refresh_remote_ui_state()

    def _prompt_macos_screen_after_reset(self):
        if self._closing or not self._is_mac:
            return
        granted = macos_request_screen_capture_access()
        self._mac_screen_ok = bool(granted or macos_has_screen_capture_access())
        self._refresh_remote_ui_state()

    def _prompt_macos_ax_after_reset(self):
        if self._closing or not self._is_mac:
            return
        granted = macos_request_accessibility_access()
        self._mac_ax_ok = bool(granted or macos_has_accessibility_access())
        self._refresh_remote_ui_state()

    def reauthorize_macos_permissions(self):
        if not self._is_mac:
            return
        has_scr = macos_has_screen_capture_access()
        has_ax = macos_has_accessibility_access()

        # Case 1: Screen Recording missing -> reset stale ScreenCapture & guide user there first
        if not has_scr:
            macos_reset_tcc_permissions(reset_screen=True, reset_accessibility=(not has_ax))
            granted = macos_request_screen_capture_access()
            self._mac_screen_ok = bool(granted or macos_has_screen_capture_access())
            if not has_ax:
                macos_request_accessibility_access()
                self._mac_ax_ok = macos_has_accessibility_access()
            self._refresh_remote_ui_state()
            if not self._mac_screen_ok:
                macos_open_screen_capture_settings()
            return

        # Case 2: Screen Recording OK, Accessibility (`辅助功能`) missing -> reset & open Accessibility!
        if not has_ax:
            macos_reset_tcc_permissions(reset_screen=False, reset_accessibility=True)
            granted_ax = macos_request_accessibility_access()
            self._mac_ax_ok = bool(granted_ax or macos_has_accessibility_access())
            self._refresh_remote_ui_state()
            if not self._mac_ax_ok:
                macos_open_accessibility_settings()
            return

        # Case 3: Both currently granted -> full reset & re-prompt on manual click
        macos_reset_tcc_permissions(reset_screen=True, reset_accessibility=True)
        macos_request_screen_capture_access()
        macos_request_accessibility_access()
        self._mac_screen_ok = macos_has_screen_capture_access()
        self._mac_ax_ok = macos_has_accessibility_access()
        self._refresh_remote_ui_state()
        if not self._mac_screen_ok:
            macos_open_screen_capture_settings()
        elif not self._mac_ax_ok:
            macos_open_accessibility_settings()

    def _refresh_remote_ui_state(self):
        rc_on = bool(self.remote_ctrl_var.get())
        pin = (self.remote_pin_var.get() or "").strip()
        if hasattr(self, "https_ai_badge"):
            badge_set = False
            if self.ai_mgr is not None:
                try:
                    ap = self.ai_mgr.get_active_profile()
                    m_name = str(ap.get("model") or "").strip()
                    b_url = str(ap.get("base_url") or "").strip()
                    has_k = bool(str(ap.get("api_key") or "").strip())
                    subscription = ap.get("protocol") == "openai_codex"
                    if subscription:
                        info = chatgpt_auth.accounts().get(ap.get("codex_account"), {})
                        ready = bool(m_name and info)
                    else:
                        ready = bool(b_url and m_name and (has_k or _is_local_or_lan_url(b_url)))
                    short_m = m_name.split("/")[-1]
                    if short_m.lower().startswith("atomicchat-"):
                        short_m = short_m[11:]
                    if len(short_m) > 20:
                        short_m = short_m[:19] + "…"
                    if len(short_m) > 14:
                        short_m = short_m[:13] + "…"
                    if ready:
                        self.https_ai_badge.configure(
                            text=f" ✓ {short_m} ", bg="#DCFCE7", fg="#15803D"
                        )
                    else:
                        self.https_ai_badge.configure(
                            text=" 待登录 Codex " if subscription else f" 待填密钥 ({short_m or '未配置'}) ", bg="#FEF3C7", fg="#B45309"
                        )
                    badge_set = True
                except Exception:
                    pass
            if not badge_set:
                self.https_ai_badge.configure(text=" 未配置 ", bg="#F1F5F9", fg="#64748B")

        if self._is_mac:
            self._mac_screen_ok = macos_has_screen_capture_access()
            self._mac_ax_ok = macos_has_accessibility_access()

        # 1. Update Main View PIN row
        if rc_on:
            if pin:
                self.main_pin_value_lbl.configure(
                    text=pin, font=(self._mono_font, self._fs(12), "bold"), fg="#0F172A"
                )
            else:
                self.main_pin_value_lbl.configure(
                    text="免密直连", font=(self._ui_font, self._fs(9), "bold"), fg="#0F172A"
                )

            if self._is_mac and not self._mac_screen_ok:
                self.main_pin_status_badge.configure(text=" 待授权录屏 ", bg="#FEF3C7", fg="#B45309")
                self.main_pin_action_btn.configure(
                    text="授权录屏", bg="#EFF6FF", fg="#2563EB", hover_bg="#DBEAFE", hover_fg="#1D4ED8"
                )
            elif self._is_mac and not self._mac_ax_ok:
                self.main_pin_status_badge.configure(text=" 待授权操控 ", bg="#FEF3C7", fg="#B45309")
                self.main_pin_action_btn.configure(
                    text="授权操控", bg="#EFF6FF", fg="#2563EB", hover_bg="#DBEAFE", hover_fg="#1D4ED8"
                )
            else:
                self.main_pin_status_badge.configure(text=" 已开启 ", bg="#DCFCE7", fg="#15803D")
                self.main_pin_action_btn.configure(
                    text="刷新", bg="#F1F5F9", fg="#334155", hover_bg="#EFF6FF", hover_fg="#2563EB"
                )
        else:
            self.main_pin_value_lbl.configure(
                text="未开启", font=(self._ui_font, self._fs(9), "bold"), fg="#94A3B8"
            )
            self.main_pin_status_badge.configure(text=" 已关闭 ", bg="#F1F5F9", fg="#64748B")
            self.main_pin_action_btn.configure(
                text="去设置", bg="#EFF6FF", fg="#2563EB", hover_bg="#DBEAFE", hover_fg="#1D4ED8"
            )

        if self._is_mac and hasattr(self, "mac_perm_badge"):
            if self._mac_screen_ok and self._mac_ax_ok:
                self.mac_perm_badge.configure(text=" 录屏+操控已授权 ", bg="#DCFCE7", fg="#15803D")
                self.mac_perm_btn.configure(
                    text="重置权限", bg="#F1F5F9", fg="#334155", hover_bg="#EFF6FF", hover_fg="#2563EB"
                )
            elif not self._mac_screen_ok:
                self.mac_perm_badge.configure(text=" 缺录屏权限 ", bg="#FEF3C7", fg="#B45309")
                self.mac_perm_btn.configure(
                    text="授权录屏", bg="#EFF6FF", fg="#2563EB", hover_bg="#DBEAFE", hover_fg="#1D4ED8"
                )
            else:
                self.mac_perm_badge.configure(text=" 缺辅助功能(操控) ", bg="#FEF3C7", fg="#B45309")
                self.mac_perm_btn.configure(
                    text="授权操控", bg="#EFF6FF", fg="#2563EB", hover_bg="#DBEAFE", hover_fg="#1D4ED8"
                )

        # 2. Enable/disable PIN inputs in Settings card
        entry_state = "normal" if rc_on else "disabled"
        self.pin_entry.configure(state=entry_state)
        self.rand_pin_btn.configure(state=entry_state)
        self.save_pin_btn.configure(state=entry_state)

        # 3. Clean footer note
        if self._is_win:
            self.foot_note_var.set("Ctrl+1 快捷截图  ·  关闭窗口自动驻留右下角托盘")
        elif self._is_mac:
            self.foot_note_var.set("Control+1 快捷截图  ·  关闭窗口后台继续运行")
        else:
            self.foot_note_var.set("命令行无界面运行可添加 --cli 参数")

    def open_ai_config_dialog(self):
        """
        Native desktop AI Vision / Computer Use model configurator.
        Web & mobile clients use the configured desktop model directly with zero frontend setup.
        """
        if self.ai_mgr is None:
            return
        if self._ai_cfg_win is not None and self._ai_cfg_win.winfo_exists():
            self._ai_cfg_win.lift()
            self._ai_cfg_win.focus_force()
            return

        pub_cfg = self.ai_mgr.get_public_config()
        editing_profiles = []
        for p in pub_cfg.get("profiles") or []:
            editing_profiles.append(
                {
                    "id": str(p.get("id") or f"prof_{uuid.uuid4().hex[:8]}"),
                    "name": str(p.get("name") or ""),
                    "protocol": p.get("protocol") if p.get("protocol") in ("anthropic", "openai_codex") else "openai_chat",
                    "base_url": str(p.get("base_url") or ""),
                    "model": str(p.get("model") or ""),
                    "coord_mode": p.get("coord_mode", "auto"),
                    "codex_account": p.get("codex_account", ""),
                    "has_key": bool(p.get("has_key")),
                    "api_key_masked": str(p.get("api_key_masked") or ""),
                    "dirty_key": "",
                }
            )
        if not editing_profiles:
            editing_profiles.append(
                {
                    "id": "prof_default",
                    "name": "本地模型",
                    "protocol": "openai_chat",
                    "base_url": "http://127.0.0.1:8090/v1",
                    "model": "",
                    "has_key": False,
                    "api_key_masked": "",
                    "dirty_key": "",
                }
            )

        state = {
            "selected_id": str(pub_cfg.get("active_profile_id") or editing_profiles[0]["id"]),
            "busy": False,
            "show_key": False,
        }
        if not any(p["id"] == state["selected_id"] for p in editing_profiles):
            state["selected_id"] = editing_profiles[0]["id"]

        win = tk.Toplevel(self.root)
        win.title("LanBridge · AI 远程操控模型设置")
        win.configure(bg="#F4F6F9")
        win.resizable(False, False)
        win.transient(self.root)
        if self._is_win:
            try:
                win.iconbitmap(ensure_tray_icon_file(ICON_PATH))
            except Exception:
                pass
        self._ai_cfg_win = win

        ui_font = self._ui_font
        mono_font = self._mono_font
        fs = self._fs

        wrap = tk.Frame(win, bg="#F4F6F9", padx=20, pady=18)
        wrap.pack(fill="both", expand=True)

        # Header
        hdr = tk.Frame(wrap, bg="#F4F6F9")
        hdr.pack(fill="x", pady=(0, 12))

        tk.Label(
            hdr,
            text="AI 远程操控模型配置",
            font=(ui_font, fs(12), "bold"),
            bg="#F4F6F9",
            fg="#0F172A",
        ).pack(anchor="w")

        tk.Label(
            hdr,
            text="在此配置一次后，手机 / iPad / 网页端切入「AI」模式即可直接语音或文字操控电脑",
            font=(ui_font, fs(8)),
            bg="#F4F6F9",
            fg="#64748B",
        ).pack(anchor="w", pady=(2, 0))

        # Profile Tabs Row
        tabs_bar = tk.Frame(wrap, bg="#F4F6F9")
        tabs_bar.pack(fill="x", pady=(0, 10))
        tabs_left = tk.Frame(tabs_bar, bg="#F4F6F9")
        tabs_left.pack(side="left", fill="x", expand=True)

        proto_var = tk.StringVar(value="openai_chat")
        base_url_var = tk.StringVar(value="")
        api_key_var = tk.StringVar(value="")
        model_var = tk.StringVar(value="")
        coord_var = tk.StringVar(value="auto")
        key_hint_var = tk.StringVar(value="（本地模型可留空）")
        status_var = tk.StringVar(value="")

        def _short_tab_title(prof: dict) -> str:
            m = (prof.get("model") or "").strip()
            if m:
                m = m.split("/")[-1]
                if m.lower().startswith("atomicchat-"):
                    m = m[11:]
                return (m[:16] + "…") if len(m) > 17 else m
            if prof.get("protocol") == "anthropic":
                return "Anthropic"
            if prof.get("protocol") == "openai_codex":
                return "ChatGPT 订阅"
            return "OpenAI"

        def _cur_prof() -> Optional[dict]:
            return next((p for p in editing_profiles if p["id"] == state["selected_id"]), None)

        def _flush_form_to_profile():
            cur = _cur_prof()
            if not cur:
                return
            cur["protocol"] = proto_var.get()
            cur["base_url"] = base_url_var.get().strip()
            cur["model"] = model_var.get().strip()
            cur["coord_mode"] = coord_var.get()
            cur["name"] = _short_tab_title(cur)
            typed_k = api_key_var.get().strip()
            if typed_k and cur["protocol"] != "openai_codex":
                cur["dirty_key"] = typed_k

        def _profile_key(profile):
            if profile["protocol"] == "openai_codex":
                return ""
            return profile["dirty_key"] or (MASK_SENTINEL if profile["has_key"] else "")

        def _build_candidate_payload() -> Optional[dict]:
            _flush_form_to_profile()
            cur = _cur_prof()
            if not cur:
                return None
            return {
                "id": cur["id"],
                "name": cur["name"],
                "protocol": cur["protocol"],
                "base_url": cur["base_url"],
                "model": cur["model"],
                "api_key": _profile_key(cur),
                "codex_account": cur.get("codex_account", ""),
            }

        # Main Form Card
        card = tk.Frame(
            wrap,
            bg="#FFFFFF",
            highlightbackground="#E2E8F0",
            highlightthickness=1,
            padx=16,
            pady=14,
        )
        card.pack(fill="x", pady=(0, 12))

        # 1. Protocol Segmented Toggle
        tk.Label(
            card,
            text="接口协议",
            font=(ui_font, fs(9), "bold"),
            bg="#FFFFFF",
            fg="#475569",
            anchor="w",
        ).pack(fill="x", pady=(0, 6))

        proto_row = tk.Frame(card, bg="#FFFFFF")
        proto_row.pack(fill="x", pady=(0, 11))

        def _fit_form():
            win.update_idletasks()
            width = max(476 if self._is_mac else 456, win.winfo_reqwidth())
            win.geometry(f"{width}x{win.winfo_reqheight()}")

        def _set_protocol(p_val: str, *, binding=False):
            cur = _cur_prof()
            if not binding and (state["busy"] or proto_var.get() == p_val):
                return
            if not binding:
                _flush_form_to_profile()
                if p_val == "openai_codex":
                    cur["prior"] = (base_url_var.get(), model_var.get())
                    model_var.set(cur.get("chatgpt_model", ""))
                elif proto_var.get() == "openai_codex":
                    cur["chatgpt_model"] = model_var.get()
                    previous_url, previous_model = cur.get("prior", ("https://api.openai.com/v1", ""))
                    base_url_var.set(previous_url)
                    model_var.set(previous_model)
            proto_var.set(p_val)
            for button, protocol in ((btn_openai, "openai_chat"), (btn_anthropic, "anthropic"),
                                     (btn_chatgpt, "openai_codex")):
                selected = protocol == p_val
                button.configure(bg="#2563EB" if selected else "#F1F5F9", fg="#FFFFFF" if selected else "#475569",
                                 hover_bg="#1D4ED8" if selected else "#E2E8F0",
                                 hover_fg="#FFFFFF" if selected else "#0F172A")
            status_var.set("")
            if p_val == "openai_codex":
                base_url_var.set(chatgpt_auth.PROVIDER)
                key_form.pack_forget()
                chatgpt_panel.pack(fill="x", pady=(0, 12))
                _chatgpt_action()
            else:
                chatgpt_panel.pack_forget()
                key_form.pack(fill="x")
                cur_u = base_url_var.get().strip()
                if p_val == "anthropic" and (not cur_u or cur_u == "https://api.openai.com/v1"):
                    base_url_var.set("https://api.anthropic.com/v1")
                elif p_val == "openai_chat" and cur_u == "https://api.anthropic.com/v1":
                    base_url_var.set("https://api.openai.com/v1")
            _flush_form_to_profile()
            _render_tabs()
            _refresh_review_choices()
            _fit_form()

        btn_openai = FlatButton(
            proto_row,
            text="OpenAI 兼容 / 本地",
            font=(ui_font, fs(8), "bold"),
            bg="#2563EB",
            fg="#FFFFFF",
            padx=12,
            pady=6,
            command=lambda: _set_protocol("openai_chat"),
        )
        btn_openai.pack(side="left", fill="x", expand=True, padx=(0, 6))

        btn_anthropic = FlatButton(
            proto_row,
            text="Anthropic",
            font=(ui_font, fs(8), "bold"),
            bg="#F1F5F9",
            fg="#475569",
            padx=12,
            pady=6,
            command=lambda: _set_protocol("anthropic"),
        )
        btn_anthropic.pack(side="left", fill="x", expand=True)

        btn_chatgpt = FlatButton(
            proto_row,
            text="Codex OAuth",
            font=(ui_font, fs(8), "bold"),
            bg="#F1F5F9",
            fg="#475569",
            padx=12,
            pady=6,
            command=lambda: _set_protocol("openai_codex"),
        )
        btn_chatgpt.pack(side="left", fill="x", expand=True, padx=(6, 0))

        credentials = tk.Frame(card, bg="#FFFFFF")
        credentials.pack(fill="x")
        key_form = tk.Frame(credentials, bg="#FFFFFF")
        # 2. Base URL
        url_lbl_row = tk.Frame(key_form, bg="#FFFFFF")
        url_lbl_row.pack(fill="x", pady=(0, 5))
        tk.Label(
            url_lbl_row,
            text="Base URL",
            font=(ui_font, fs(9), "bold"),
            bg="#FFFFFF",
            fg="#475569",
        ).pack(side="left")
        tk.Label(
            url_lbl_row,
            text="例: http://127.0.0.1:8090/v1 或 https://api.openai.com/v1",
            font=(ui_font, fs(8)),
            bg="#FFFFFF",
            fg="#94A3B8",
        ).pack(side="right")

        url_entry = tk.Entry(
            key_form,
            textvariable=base_url_var,
            font=(mono_font, fs(9)),
            bg="#EEF2F7",
            fg="#0F172A",
            insertbackground="#2563EB",
            relief="flat",
            bd=6,
            highlightthickness=0,
        )
        url_entry.pack(fill="x", pady=(0, 11))

        # 3. API Key
        key_lbl_row = tk.Frame(key_form, bg="#FFFFFF")
        key_lbl_row.pack(fill="x", pady=(0, 5))
        tk.Label(
            key_lbl_row,
            text="API Key",
            font=(ui_font, fs(9), "bold"),
            bg="#FFFFFF",
            fg="#475569",
        ).pack(side="left")
        tk.Label(
            key_lbl_row,
            textvariable=key_hint_var,
            font=(ui_font, fs(8)),
            bg="#FFFFFF",
            fg="#94A3B8",
        ).pack(side="left", padx=(6, 0))

        key_row = tk.Frame(key_form, bg="#FFFFFF")
        key_row.pack(fill="x", pady=(0, 11))

        key_entry = tk.Entry(
            key_row,
            textvariable=api_key_var,
            show="•",
            font=(mono_font, fs(9)),
            bg="#EEF2F7",
            fg="#0F172A",
            insertbackground="#2563EB",
            relief="flat",
            bd=6,
            highlightthickness=0,
        )
        key_entry.pack(side="left", fill="x", expand=True, padx=(0, 6))

        def _toggle_key_vis():
            state["show_key"] = not state["show_key"]
            key_entry.configure(show="" if state["show_key"] else "•")
            show_key_btn.configure(text="隐藏" if state["show_key"] else "显示")

        show_key_btn = FlatButton(
            key_row,
            text="显示",
            font=(ui_font, fs(8), "bold"),
            bg="#F1F5F9",
            fg="#475569",
            padx=10,
            pady=6,
            command=_toggle_key_vis,
        )
        show_key_btn.pack(side="right")

        chatgpt_panel = tk.Frame(credentials, bg="#F1F5F9", padx=10, pady=9)
        account_row = tk.Frame(chatgpt_panel, bg="#F1F5F9")
        account_row.pack(fill="x")
        account_btn = tk.Menubutton(account_row, bg="#F1F5F9", fg="#0F172A", anchor="w",
                                    font=(ui_font, fs(9), "bold"), cursor="hand2", relief="flat")
        account_btn.pack(side="left", fill="x", expand=True)
        account_menu = tk.Menu(account_btn, tearoff=False, font=(ui_font, fs(9)))
        account_btn.configure(menu=account_menu)
        chat_status = tk.Label(chatgpt_panel, bg="#F1F5F9", fg="#475569", anchor="w",
                               font=(ui_font, fs(8)), wraplength=355, justify="left")
        chat_status.pack(fill="x", pady=(5, 0))
        closed = threading.Event()
        cancel_login = threading.Event()
        win.bind("<Destroy>", lambda event: closed.set() if event.widget is win else None, add="+")

        def _chatgpt_action(action="load", selected=None):
            if state["busy"]:
                return
            cur = _cur_prof()
            ref = cur.get("codex_account", "") if selected is None else selected
            state["busy"] = True
            cancel_login.clear()
            login = action == "login"
            account_btn.configure(state="disabled", text="ChatGPT")
            login_btn.set_enabled(login, "取消登录" if login else "请稍候")
            chat_status.configure(text="请在浏览器登录并选择个人或 Team / Business 工作区…" if login else "正在检查账号…", fg="#475569")
            status_var.set("")

            def _worker():
                error, choices, catalog, current = "", {}, {}, ref
                try:
                    if login:
                        current = chatgpt_auth.login(ref, lambda: closed.is_set() or cancel_login.is_set())
                    elif action == "logout":
                        if not chatgpt_auth.logout(ref):
                            error = "已退出本机，无法确认远端撤销，请检查 ChatGPT 安全设置"
                        current = ""
                    choices = chatgpt_auth.accounts()
                    if not current and action == "load" and len(choices) == 1:
                        current = next(iter(choices))
                    if current in choices:
                        catalog = chatgpt_auth.models(current)
                        choices = chatgpt_auth.accounts()
                except Exception as exc:
                    error = ("已取消登录" if cancel_login.is_set() else
                             str(exc) if isinstance(exc, (RuntimeError, ConnectionError, TimeoutError))
                             else "无法连接 Codex，请重试")
                    if not choices:
                        current = cur.get("codex_account", "")
                        try:
                            choices = chatgpt_auth.accounts()
                            if not current and len(choices) == 1:
                                current = next(iter(choices))
                        except Exception:
                            pass

                def _done():
                    state["busy"] = False
                    if closed.is_set() or not win.winfo_exists():
                        return
                    previous = cur.get("codex_account", "")
                    cur["codex_account"] = current
                    info = choices.get(current, {})
                    connected = cur["plan_enabled"] = bool(info)
                    account_menu.delete(0, "end")
                    for key, entry in choices.items():
                        account_menu.add_command(label=entry["label"], command=lambda k=key: _chatgpt_action("select", k))
                    if choices:
                        account_menu.add_separator()
                    account_menu.add_command(label="添加账号或工作区", command=lambda: _chatgpt_action("login", ""))
                    if connected:
                        account_menu.add_command(label="退出此账号", command=lambda: _chatgpt_action("logout"))
                    label = info.get("label", "选择账号" if choices else "ChatGPT")
                    if len(label) > 28:
                        label = label[:17] + "…" + label[-9:]
                    account_btn.configure(text=label + " ▾", state="normal")
                    login_btn.set_enabled(True, "重新登录" if connected else "登录 ChatGPT")
                    if connected:
                        hint = f"已登录 · {info['plan']}  ·  请测试所选模型" if catalog else "未找到可用的视觉模型"
                    else:
                        hint = "浏览器授权直连，支持个人和 Team / Business 工作区"
                    chat_status.configure(text=error or hint, fg="#B45309" if error or (connected and not catalog)
                                          else "#15803D" if connected else "#475569")
                    if catalog and model_var.get() not in catalog:
                        model_var.set(next(iter(catalog)))
                    elif current != previous and not catalog:
                        model_var.set("")
                    _flush_form_to_profile()
                    _render_tabs()
                    _refresh_review_choices()
                    if action in ("login", "logout"):
                        self._refresh_remote_ui_state()
                    _fit_form()

                self._ui_cb_queue.put(_done)

            threading.Thread(target=_worker, name="LanBridge-ChatGPT", daemon=True).start()

        login_btn = FlatButton(account_row, text="登录 ChatGPT", font=(ui_font, fs(8), "bold"),
                               bg="#111827", fg="#FFFFFF", padx=9, pady=6,
                               command=lambda: cancel_login.set() if state["busy"] else _chatgpt_action("login"))
        login_btn.pack(side="right")

        # 4. Model ID + Fetch Models Dropdown
        tk.Label(
            card,
            text="模型名称 (Model)",
            font=(ui_font, fs(9), "bold"),
            bg="#FFFFFF",
            fg="#475569",
            anchor="w",
        ).pack(fill="x", pady=(0, 5))

        model_row = tk.Frame(card, bg="#FFFFFF")
        model_row.pack(fill="x", pady=(0, 12))

        model_entry = tk.Entry(
            model_row,
            textvariable=model_var,
            font=(mono_font, fs(9)),
            bg="#EEF2F7",
            fg="#0F172A",
            insertbackground="#2563EB",
            relief="flat",
            bd=6,
            highlightthickness=0,
        )
        model_entry.pack(side="left", fill="x", expand=True, padx=(0, 6))
        model_entry.bind("<KeyRelease>", lambda _e: (_flush_form_to_profile(), _render_tabs()))

        def _on_fetch_models():
            if state["busy"]:
                return
            cand = _build_candidate_payload()
            if not cand or not cand.get("base_url"):
                status_lbl.configure(fg="#DC2626")
                status_var.set("请先填写 Base URL")
                return
            state["busy"] = True
            fetch_btn.set_enabled(False, "获取中...")
            status_lbl.configure(fg="#64748B")
            status_var.set("正在拉取接口模型列表...")

            def _worker():
                try:
                    display = {}
                    if cand["protocol"] == "openai_codex":
                        display = chatgpt_auth.models(cand["codex_account"])
                        models = list(display)
                    else:
                        models = self.ai_mgr.list_provider_models(cand)

                    def _ok():
                        state["busy"] = False
                        if not win.winfo_exists():
                            return
                        fetch_btn.set_enabled(True, "获取列表")
                        if not models:
                            status_lbl.configure(fg="#B45309")
                            status_var.set("接口未返回模型列表，请手动输入模型名")
                            return
                        if len(models) == 1 or not model_var.get().strip():
                            model_var.set(models[0])
                            _flush_form_to_profile()
                            _render_tabs()
                        status_lbl.configure(fg="#15803D")
                        status_var.set(f"✓ 已获取 {len(models)} 个模型" + ("" if len(models) == 1 else "，请在弹出菜单选择"))
                        if len(models) > 1:
                            menu = tk.Menu(win, tearoff=0, font=(mono_font, fs(9)))
                            for mid in models[:40]:
                                menu.add_command(
                                    label=display.get(mid, mid),
                                    command=lambda m=mid: (
                                        model_var.set(m),
                                        _flush_form_to_profile(),
                                        _render_tabs(),
                                    ),
                                )
                            bx = fetch_btn.winfo_rootx()
                            by = fetch_btn.winfo_rooty() + fetch_btn.winfo_height() + 2
                            try:
                                menu.tk_popup(bx, by)
                            finally:
                                menu.grab_release()

                    self._ui_cb_queue.put(_ok)
                except Exception as exc:
                    msg = str(exc)

                    def _err():
                        state["busy"] = False
                        if not win.winfo_exists():
                            return
                        fetch_btn.set_enabled(True, "获取列表")
                        status_lbl.configure(fg="#DC2626")
                        status_var.set(msg[:56])

                    self._ui_cb_queue.put(_err)

            threading.Thread(target=_worker, name="LanBridgeFetchModels", daemon=True).start()

        fetch_btn = FlatButton(
            model_row,
            text="获取列表",
            font=(ui_font, fs(8), "bold"),
            bg="#EFF6FF",
            fg="#2563EB",
            hover_bg="#DBEAFE",
            hover_fg="#1D4ED8",
            padx=11,
            pady=6,
            command=_on_fetch_models,
        )
        fetch_btn.pack(side="right")

        coord_row = tk.Frame(card, bg="#FFFFFF")
        coord_row.pack(fill="x", pady=(0, 10))
        coord_hint = tk.StringVar()
        coord_labels = {"auto": "自动校准", "norm_1000": "手动 · 0–1000",
                        "pixel": "手动 · 截图像素", "norm_1": "手动 · 0–1"}

        def _show_coord_hint(*_):
            coord_hint.set("截图定位  ·  " + coord_labels.get(coord_var.get(), "自动校准"))

        coord_var.trace_add("write", _show_coord_hint)
        _show_coord_hint()
        tk.Label(coord_row, textvariable=coord_hint, font=(ui_font, fs(9)),
                 bg="#FFFFFF", fg="#475569").pack(side="left")
        advanced = tk.Menubutton(coord_row, text="高级设置 ▾", font=(ui_font, fs(9), "bold"),
                                 bg="#F1F5F9", fg="#1D4ED8", activebackground="#DBEAFE",
                                 padx=9, pady=4, cursor="hand2", relief="flat")
        advanced.pack(side="right")
        coord_menu = tk.Menu(advanced, tearoff=False, font=(ui_font, fs(9)))
        advanced.configure(menu=coord_menu)
        coord_menu.add_command(label="截图坐标单位", state="disabled")
        for value, label in coord_labels.items():
            coord_menu.add_radiobutton(label=label, value=value, variable=coord_var)
        coord_menu.add_separator()
        coord_menu.add_command(label="自动校准会向主模型发送一张测试图", state="disabled")

        # 5. Test Connection & Delete Profile Row
        act_row = tk.Frame(card, bg="#FFFFFF")
        act_row.pack(fill="x")

        def _on_test_conn():
            if state["busy"]:
                return
            cand = _build_candidate_payload()
            if not cand or not cand.get("base_url") or not cand.get("model"):
                status_lbl.configure(fg="#DC2626")
                status_var.set("请使用 Codex 登录并选择模型" if proto_var.get() == "openai_codex" else "请先填写 Base URL 和模型名称")
                return
            state["busy"] = True
            test_btn.set_enabled(False, "测试中...")
            status_lbl.configure(fg="#64748B")
            status_var.set("正在测试模型连通性...")

            def _worker():
                try:
                    res = self.ai_mgr.test_profile_connection(cand)

                    def _ok():
                        state["busy"] = False
                        if not win.winfo_exists():
                            return
                        test_btn.set_enabled(True, "测试连接")
                        status_lbl.configure(fg="#15803D")
                        status_var.set(f"✓ 连接成功 ({res.get('latency_ms', 0)} ms)")

                    self._ui_cb_queue.put(_ok)
                except Exception as exc:
                    msg = str(exc)

                    def _err():
                        state["busy"] = False
                        if not win.winfo_exists():
                            return
                        test_btn.set_enabled(True, "测试连接")
                        status_lbl.configure(fg="#DC2626")
                        status_var.set(msg[:52])

                    self._ui_cb_queue.put(_err)

            threading.Thread(target=_worker, name="LanBridgeTestModel", daemon=True).start()

        test_btn = FlatButton(
            act_row,
            text="测试连接",
            font=(ui_font, fs(8), "bold"),
            bg="#F1F5F9",
            fg="#334155",
            hover_bg="#EFF6FF",
            hover_fg="#2563EB",
            padx=11,
            pady=5,
            command=_on_test_conn,
        )
        test_btn.pack(side="left")

        status_lbl = tk.Label(
            act_row,
            textvariable=status_var,
            font=(ui_font, fs(8), "bold"),
            bg="#FFFFFF",
            fg="#64748B",
            anchor="w",
        )
        status_lbl.pack(side="left", fill="x", expand=True, padx=(8, 6))

        def _on_delete_prof():
            if len(editing_profiles) <= 1 or state["busy"]:
                return
            editing_profiles[:] = [p for p in editing_profiles if p["id"] != state["selected_id"]]
            state["selected_id"] = editing_profiles[0]["id"]
            _bind_selected_to_form()

        del_btn = FlatButton(
            act_row,
            text="删除",
            font=(ui_font, fs(8), "bold"),
            bg="#FEF2F2",
            fg="#DC2626",
            hover_bg="#FEE2E2",
            hover_fg="#B91C1C",
            padx=10,
            pady=5,
            command=_on_delete_prof,
        )
        del_btn.pack(side="right")

        def _render_tabs():
            for child in tabs_left.winfo_children():
                child.destroy()
            for p in editing_profiles[:5]:
                is_sel = p["id"] == state["selected_id"]
                b = FlatButton(
                    tabs_left,
                    text=_short_tab_title(p),
                    font=(mono_font, fs(8), "bold"),
                    bg="#DBEAFE" if is_sel else "#E4EAF2",
                    fg="#1D4ED8" if is_sel else "#334155",
                    hover_bg="#BFDBFE" if is_sel else "#DCE3EE",
                    hover_fg="#1E40AF" if is_sel else "#0F172A",
                    padx=10,
                    pady=4,
                    command=lambda pid=p["id"]: _switch_tab(pid),
                )
                b.pack(side="left", padx=(0, 6))

        def _switch_tab(pid: str):
            if state["busy"] or pid == state["selected_id"]:
                return
            _flush_form_to_profile()
            state["selected_id"] = pid
            _bind_selected_to_form()

        def _add_new_tab():
            if state["busy"] or len(editing_profiles) >= 5:
                return
            _flush_form_to_profile()
            new_id = f"prof_{uuid.uuid4().hex[:7]}"
            editing_profiles.append(
                {
                    "id": new_id,
                    "name": "OpenAI",
                    "protocol": "openai_chat",
                    "base_url": "https://api.openai.com/v1",
                    "model": "",
                    "has_key": False,
                    "api_key_masked": "",
                    "dirty_key": "",
                }
            )
            state["selected_id"] = new_id
            _bind_selected_to_form()
            url_entry.focus_set()

        add_tab_btn = FlatButton(
            tabs_bar,
            text="+ 新增配置",
            font=(ui_font, fs(8), "bold"),
            bg="#E8EDF5",
            fg="#334155",
            hover_bg="#DBEAFE",
            hover_fg="#2563EB",
            padx=10,
            pady=4,
            command=_add_new_tab,
        )
        add_tab_btn.pack(side="right")

        from tkinter import ttk
        review_box = tk.Frame(wrap, bg="#F4F6F9")
        review_box.pack(fill="x", pady=(0, 8))
        tk.Label(review_box, text="辅助模型", font=(ui_font, fs(9)), bg="#F4F6F9", fg="#334155").pack(side="left")
        review_select = ttk.Combobox(review_box, state="readonly", width=19)
        review_select.pack(side="left", padx=8)
        tk.Label(review_box, text="启用后向其发送局部截图", bg="#F4F6F9",
                 fg="#475569", font=(ui_font, fs(8))).pack(side="left")
        state["review_id"] = pub_cfg.get("review_profile_id", "")
        decision_box = tk.Frame(wrap, bg="#F4F6F9")
        decision_box.pack(fill="x", pady=(0, 8))
        tk.Label(decision_box, text="独立决策", font=(ui_font, fs(9)), bg="#F4F6F9", fg="#334155").pack(side="left")
        decision_select = ttk.Combobox(decision_box, state="readonly", width=19)
        decision_select.pack(side="left", padx=8)
        tk.Label(decision_box, text="模型复核会另发整屏和目标", bg="#F4F6F9",
                 fg="#475569", font=(ui_font, fs(8))).pack(side="left")
        state["decision_id"] = pub_cfg.get("decision_profile_id", "auto")

        def _refresh_review_choices():
            choices = {"": "仅使用主模型"}
            for i, p in enumerate(editing_profiles, 1):
                if p["id"] != state["selected_id"] and p["model"] and p["base_url"]:
                    choices[p["id"]] = f'{i}. {p["model"]}'
            state["review_ids"] = list(choices)
            review_select.configure(values=list(choices.values()))
            review_select.current(state["review_ids"].index(state["review_id"]) if state["review_id"] in choices else 0)
            judges = {"auto": "跟随主模型", "local": "仅本地规则"}
            judges.update({p["id"]: f'{i}. {p["model"]}' for i, p in enumerate(editing_profiles, 1)
                           if p["model"] and p["base_url"] and p["protocol"] != "ui_tars"})
            state["decision_ids"] = list(judges)
            decision_select.configure(values=list(judges.values()))
            choice = state["decision_id"]
            decision_select.current(state["decision_ids"].index(choice) if choice in judges else 1)

        def _select_review(_event):
            state["review_id"] = state["review_ids"][review_select.current()]

        review_select.bind("<<ComboboxSelected>>", _select_review)

        def _select_decision(_event):
            state["decision_id"] = state["decision_ids"][decision_select.current()]

        decision_select.bind("<<ComboboxSelected>>", _select_decision)

        def _bind_selected_to_form():
            cur = _cur_prof()
            if not cur:
                return
            base_url_var.set(cur.get("base_url") or "")
            model_var.set(cur.get("model") or "")
            coord_var.set(cur.get("coord_mode") or "auto")
            api_key_var.set(cur.get("dirty_key") or "")
            if cur.get("has_key") and not cur.get("dirty_key"):
                key_hint_var.set(f"（已保存 {cur.get('api_key_masked')} · 留空保持不变）")
            else:
                key_hint_var.set("（本地模型可留空）")
            status_var.set("")
            _set_protocol(cur.get("protocol") or "openai_chat", binding=True)
            if len(editing_profiles) <= 1:
                if del_btn.winfo_ismapped():
                    del_btn.pack_forget()
            else:
                if not del_btn.winfo_ismapped():
                    del_btn.pack(side="right")
            _render_tabs()
            _refresh_review_choices()

        # Footer Save / Cancel Buttons
        footer = tk.Frame(wrap, bg="#F4F6F9")
        footer.pack(fill="x")

        def _on_save():
            if state["busy"]:
                return
            _flush_form_to_profile()
            cur = _cur_prof()
            if cur and not cur.get("base_url"):
                status_lbl.configure(fg="#DC2626")
                status_var.set("请先填写 Base URL")
                return

            if cur and cur["protocol"] == "openai_codex" and (not cur["model"] or not cur.get("codex_account")
                    or not cur.get("plan_enabled")):
                status_lbl.configure(fg="#DC2626")
                status_var.set("请使用 Codex 登录并选择模型")
                return
            out_profiles = []
            for p in editing_profiles:
                out_profiles.append(
                    {
                        "id": p["id"],
                        "name": p["name"],
                        "protocol": p["protocol"],
                        "base_url": p["base_url"],
                        "model": p["model"],
                        "coord_mode": p.get("coord_mode", "auto"),
                        "api_key": _profile_key(p),
                        "codex_account": p.get("codex_account", ""),
                    }
                )

            review_id = state["review_ids"][review_select.current()]
            decision_id = state["decision_ids"][decision_select.current()]
            state["busy"] = True
            save_btn.set_enabled(False, "保存中...")

            def _worker():
                try:
                    self.ai_mgr.update_config(
                        {
                            "active_profile_id": state["selected_id"],
                            "review_profile_id": review_id,
                            "decision_profile_id": decision_id,
                            "profiles": out_profiles,
                        }
                    )

                    def _done():
                        state["busy"] = False
                        self._refresh_remote_ui_state()
                        if win.winfo_exists():
                            win.destroy()

                    self._ui_cb_queue.put(_done)
                except Exception as exc:
                    msg = str(exc)

                    def _err():
                        state["busy"] = False
                        if not win.winfo_exists():
                            return
                        save_btn.set_enabled(True, "保存并启用")
                        status_lbl.configure(fg="#DC2626")
                        status_var.set(msg[:52])

                    self._ui_cb_queue.put(_err)

            threading.Thread(target=_worker, name="LanBridgeSaveAiCfg", daemon=True).start()

        save_btn = SolidPrimaryButton(
            footer,
            text="保存并启用",
            font=(ui_font, fs(9), "bold"),
            padx=20,
            pady=8,
            command=_on_save,
        )
        save_btn.pack(side="right")

        FlatButton(
            footer,
            text="取消",
            font=(ui_font, fs(9), "bold"),
            bg="#E4EAF2",
            fg="#334155",
            hover_bg="#DCE3EE",
            hover_fg="#0F172A",
            padx=16,
            pady=8,
            command=win.destroy,
        ).pack(side="right", padx=(0, 8))

        _bind_selected_to_form()
        win.bind("<Escape>", lambda _e: win.destroy() if not state["busy"] else None)
        win.update_idletasks()
        sh = int(self.root.winfo_screenheight() or 900)
        w = max(476 if self._is_mac else 456, win.winfo_reqwidth())
        req_h = min(int(win.winfo_reqheight()), max(420, sh - 68))
        rx = max(16, self.root.winfo_x() + (self.WIN_WIDTH - w) // 2)
        ry = max(24, min(self.root.winfo_y() - 18, max(24, sh - req_h - 44)))
        win.geometry(f"{w}x{req_h}+{rx}+{ry}")

    def _on_main_pin_action(self):
        if not bool(self.remote_ctrl_var.get()):
            self._show_view("settings")
            return
        if self._is_mac and (not macos_has_screen_capture_access() or not macos_has_accessibility_access()):
            self.reauthorize_macos_permissions()
            return
        self.randomize_remote_pin()
        self.main_pin_action_btn.configure(text="已刷新", bg="#DCFCE7", fg="#15803D")
        self.root.after(1200, self._refresh_remote_ui_state)

    def toggle_remote_control(self):
        enabled = bool(self.remote_ctrl_var.get())
        if self.db:
            settings = self.db.set_setting("remote_control_enabled", enabled)
            if self.bus:
                self.bus.publish("settings_updated", settings)
        if not enabled and self.remote_mgr is not None:
            try:
                self.remote_mgr.sidecar.stop()
            except Exception:
                pass
        self._refresh_remote_ui_state()
        self._refresh_tailscale_ui()

    def randomize_remote_pin(self):
        self.remote_pin_var.set(f"{secrets.randbelow(9000) + 1000}")
        self.save_remote_pin()

    def save_remote_pin(self):
        if not self.db:
            return
        prev_pin = self.db.get_remote_pin()
        saved = self.db.set_remote_pin(self.remote_pin_var.get())
        self.remote_pin_var.set(saved)
        if saved != prev_pin and self.remote_mgr is not None:
            try:
                self.remote_mgr.sidecar.stop()
            except Exception:
                pass
        self._refresh_remote_ui_state()
        self._refresh_tailscale_ui()
        if self.bus:
            self.bus.publish("settings_updated", self.db.get_settings())
        self.save_pin_btn.configure(text="已保存", bg="#DCFCE7", fg="#15803D")
        self.root.after(
            1500,
            lambda: self.save_pin_btn.configure(text="保存", bg="#EFF6FF", fg="#2563EB"),
        )

    def toggle_watcher(self):
        if self.db:
            settings = self.db.set_setting("watcher_enabled", bool(self.watcher_var.get()))
            if self.bus:
                self.bus.publish("settings_updated", settings)

    def set_capture_backend(self, mode: str):
        norm = (mode or "auto").strip().lower()
        if norm not in ("auto", "wgc", "dxgi"):
            norm = "auto"
        if self.remote_mgr is not None:
            norm = self.remote_mgr.apply_capture_backend(norm)
        elif self.db is not None:
            norm = self.db.set_capture_backend(norm)
        for key, btn in getattr(self, "_cap_backend_btns", {}).items():
            active = key == norm
            btn.configure(
                bg="#2563EB" if active else "#F1F5F9",
                fg="#FFFFFF" if active else "#475569",
                hover_bg="#1D4ED8" if active else "#E2E8F0",
                hover_fg="#FFFFFF" if active else "#0F172A",
            )
        if self.db is not None and self.bus is not None:
            try:
                self.bus.publish("settings_updated", self.db.get_settings())
            except Exception:
                pass

    def toggle_auto_sync(self):
        if self.db:
            settings = self.db.set_setting("auto_sync_to_windows", bool(self.auto_sync_var.get()))
            if self.bus:
                self.bus.publish("settings_updated", settings)

    def toggle_screenshot_hotkey(self):
        enabled = bool(self.screenshot_hk_var.get())
        if self.db:
            self.db.set_setting("screenshot_hotkey_enabled", enabled)
        if enabled:
            ok = self.hotkey_mgr.start()
            if not ok and messagebox is not None:
                self.screenshot_hk_var.set(False)
                if self._is_mac:
                    detail = (
                        "Control+1 全局快捷键注册失败，可能已被系统「调度中心 → 切换到桌面 1」或其他软件占用。"
                        "请在「系统设置 → 键盘 → 键盘快捷键 → 调度中心」关闭冲突项（或授予辅助功能权限）后重试。"
                    )
                    if getattr(self.hotkey_mgr, "last_error", ""):
                        detail += f"\n\n详情：{self.hotkey_mgr.last_error}"
                    messagebox.showwarning("快捷键不可用", detail)
                else:
                    messagebox.showwarning(
                        "快捷键被占用",
                        "Ctrl+1 全局快捷键当前已被其他软件占用，请先关闭冲突热键后重试。",
                    )
        else:
            self.hotkey_mgr.stop()

    def schedule_screenshot(self):
        if not self._closing:
            self._ui_cb_queue.put(self._open_screenshot_overlay)

    def _open_screenshot_overlay(self):
        if self._closing or self._active_screenshot is not None:
            return
        if self._is_mac and not macos_has_screen_capture_access():
            self._mac_screen_ok = False
            self._refresh_remote_ui_state()
            if messagebox is not None:
                go = messagebox.askyesno(
                    "需要屏幕录制权限",
                    "当前版本尚未获得 macOS「屏幕与系统音频录制」权限。\n"
                    "未授权时系统只会截到桌面壁纸，无法截取其他应用窗口。\n\n"
                    "是否立即重置旧记录并打开系统授权？",
                    parent=self.root,
                )
                if go:
                    self.reauthorize_macos_permissions()
            return
        self._mac_shot_ctx = None
        if self._is_mac:
            # Suppress macOS ReopenApplication fired when activating a borderless-only app.
            self._mac_suppress_reopen_until = time.monotonic() + 3.0
            self._mac_shot_ctx = {"was_active": macos_app_is_active(), "hid_root": False}
        try:
            self._active_screenshot = ScreenshotOverlay(
                parent=self.root,
                on_complete=self._on_screenshot_captured,
                on_close=self._on_screenshot_closed,
                on_ocr_text=self._on_ocr_text_synced,
                icon_path=ICON_PATH,
                on_before_show=self._mac_tuck_main_window if self._is_mac else None,
            )
        except Exception as e:
            self._active_screenshot = None
            self._mac_shot_ctx = None
            self._mac_suppress_reopen_until = 0.0
            if messagebox is not None:
                messagebox.showerror("截图启动失败", f"无法打开截图窗口：\n{e}")

    def _mac_tuck_main_window(self):
        """Withdraw the main window before macOS app activation so it never flashes up during a screenshot."""
        ctx = getattr(self, "_mac_shot_ctx", None)
        if not ctx or ctx.get("was_active"):
            return
        try:
            if self.root.state() != "withdrawn":
                self.root.withdraw()
                ctx["hid_root"] = True
        except Exception:
            pass

    def _on_screenshot_closed(self):
        self._active_screenshot = None
        if self._is_mac:
            self._mac_suppress_reopen_until = time.monotonic() + 0.8
        if self._is_mac and getattr(self, "_mac_shot_ctx", None):
            self.root.after(120, self._finish_mac_screenshot_session)

    def _finish_mac_screenshot_session(self):
        ctx = getattr(self, "_mac_shot_ctx", None)
        self._mac_shot_ctx = None
        if not ctx or self._closing or self._active_screenshot is not None:
            return
        follow_up_open = False
        try:
            for w in self.root.winfo_children():
                if isinstance(w, tk.Toplevel) and w.winfo_exists() and w.winfo_ismapped():
                    follow_up_open = True  # e.g. OCR result dialog
                    break
        except Exception:
            pass
        if follow_up_open:
            if ctx.get("hid_root"):
                try:
                    self.root.deiconify()
                    self.root.lower()
                except Exception:
                    pass
            return
        if not ctx.get("was_active"):
            # Cmd+H: return focus to the app the user was in. Main window comes back on next unhide.
            self._mac_restore_root_on_show = bool(ctx.get("hid_root"))
            macos_hide_app()

    def _mac_on_app_show(self, *_args):
        if self._mac_reopen_suppressed():
            return
        if getattr(self, "_mac_restore_root_on_show", False):
            self._mac_restore_root_on_show = False
            try:
                self.root.deiconify()
            except Exception:
                pass

    def _on_ocr_text_synced(self, text: str) -> bool:
        cleaned = (text or "").strip()
        if not cleaned:
            return False
        wrote_clip = False
        try:
            if self.watcher:
                wrote_clip = bool(self.watcher.write_text(cleaned))
        except Exception:
            wrote_clip = False

        if self.db:
            try:
                h = self.db.hash_text(cleaned)
                item = self.db.add_clipboard_item(
                    content_type="text",
                    content=cleaned,
                    content_hash=h,
                    source="windows",
                    source_label="Windows OCR",
                )
                if self.bus:
                    self.bus.publish("clipboard_added", item)
            except Exception:
                pass
        return wrote_clip

    def _on_screenshot_captured(self, img):
        if not self.db:
            return
        try:
            buf = io.BytesIO()
            img.save(buf, format="PNG", optimize=True)
            png_bytes = buf.getvalue()
            h = self.db.hash_bytes(png_bytes)
            filename = f"clip_{int(time.time())}_{uuid.uuid4().hex[:8]}.png"
            full_path = os.path.join(self.db.clip_img_dir, filename)
            with open(full_path, "wb") as f:
                f.write(png_bytes)
            w, ht = img.size

            if self.watcher:
                self.watcher.write_image_file(full_path)

            is_long = ht > int(w * 1.8) and ht > 1000
            caption = f"长截图 {w}×{ht}" if is_long else f"标注截图 {w}×{ht}"
            os_name = "macOS" if self._is_mac else ("Windows" if self._is_win else "Linux")
            src_lbl = f"{os_name} 长截图" if is_long else f"{os_name} 截图"

            item = self.db.add_clipboard_item(
                content_type="image",
                content=caption,
                content_hash=h,
                source="windows",
                source_label=src_lbl,
                image_filename=filename,
                image_width=w,
                image_height=ht,
            )
            if self.bus:
                self.bus.publish("clipboard_added", item)
        except Exception:
            pass

    def toggle_autostart(self):
        desired = bool(self.autostart_var.get())
        ok = set_autostart(desired)
        if not ok:
            self.autostart_var.set(not desired)
            if messagebox is not None:
                messagebox.showerror("设置失败", "写入开机自启配置失败，请检查权限后重试。")

    def open_browser(self):
        if not bool(self.service_running_var.get()) or self.server is None:
            return
        webbrowser.open(self.local_url)

    def hide_to_tray(self):
        self.root.withdraw()
        if not self._shown_tray_hint and self.tray:
            self._shown_tray_hint = True
            self.tray.show_balloon(
                "LanBridge 仍在后台运行",
                "剪贴板同步与文件服务继续工作。右键右下角托盘图标可「打开」或「退出」。",
            )

    def schedule_show(self):
        if not self._closing and not self._mac_reopen_suppressed():
            self._mac_restore_root_on_show = False
            self._ui_cb_queue.put(self._bring_to_front)

    def schedule_exit(self):
        if not self._closing:
            self._ui_cb_queue.put(self.quit_app)

    def restart_as_admin(self):
        if self._closing or self._svc_transitioning or windows_admin():
            return
        if self.ai_mgr and self.ai_mgr.get_status()["state"] in ("thinking", "acting", "aiming", "waiting_confirm", "paused"):
            messagebox.showinfo("任务正在运行", "请先停止 AI 任务或等任务完成。", parent=self.root)
            return
        if not messagebox.askyesno(
                "以管理员身份重启",
                "远控会暂时断开。重启后，已授权的设备和 AI 能操作更多管理员窗口。\n"
                "请只允许可信设备连接。退出后正常打开可恢复普通权限。\n\n是否继续？",
                parent=self.root):
            return
        try:
            if request_admin_restart(self.port):
                self.quit_app()
                return
        except OSError as exc:
            messagebox.showerror("启动失败", str(exc), parent=self.root)
            return
        messagebox.showinfo("未获得管理员权限", "当前服务保持运行。", parent=self.root)

    def quit_app(self):
        if self._closing:
            return
        self._closing = True
        try:
            if self.hotkey_mgr:
                self.hotkey_mgr.stop()
        except Exception:
            pass
        try:
            if self.tray:
                self.tray.stop()
        except Exception:
            pass
        try:
            self._stop_http_service_sync()
        except Exception:
            pass
        try:
            self.root.destroy()
        except Exception:
            pass

    def run(self):
        self.root.mainloop()


def run_cli_mode(port: int, lan_urls: list, server, watcher, remote_mgr=None):
    """Headless / CLI runner for Linux servers, Docker, and systemd services."""
    backend = getattr(watcher, "backend_name", "none")
    print("\n" + "=" * 62)
    print("  LanBridge 局域网剪贴板 & 大文件断点续传服务已启动 (CLI 模式)")
    print("=" * 62)
    print(f"  本机访问地址 :  http://127.0.0.1:{port}")
    for u in lan_urls[:4]:
        print(f"  局域网访问   :  {u['url']}   ({u['adapter']})")
    hp_cli = getattr(server, "https_port", None)
    if hp_cli:
        for u in lan_urls[:2]:
            print(f"  HTTPS语音智控:  https://{u['ip']}:{hp_cli}   (支持 iOS/外网麦克风语音操控)")
    ts_cli = get_tailscale_info(port)
    if ts_cli.get("state") == "running" and ts_cli.get("url"):
        print(f"  外网P2P直连  :  {ts_cli['url']}   (Tailscale)")
    print("-" * 62)
    if backend in ("win32", "nspasteboard", "pbpaste", "wayland", "xclip", "xsel"):
        print(f"  剪贴板监听   :  已开启 ({backend})")
    else:
        print("  剪贴板监听   :  无桌面环境（纯网页剪贴板同步 + 文件传输模式）")
    print("  按 Ctrl+C 停止服务")
    print("=" * 62 + "\n", flush=True)

    stop_event = threading.Event()

    def _handle_sig(_sig, _frame):
        stop_event.set()

    signal.signal(signal.SIGINT, _handle_sig)
    if hasattr(signal, "SIGTERM"):
        signal.signal(signal.SIGTERM, _handle_sig)

    try:
        while not stop_event.is_set():
            stop_event.wait(0.5)
    finally:
        if watcher:
            watcher.stop()
        if remote_mgr is not None:
            try:
                remote_mgr.sidecar.stop()
            except Exception:
                pass
        server.shutdown()


def main():
    parser = argparse.ArgumentParser(description="LanBridge - 局域网剪贴板与大文件断点续传")
    parser.add_argument("--silent", action="store_true", help="静默启动到托盘（Windows/macOS）")
    parser.add_argument("--cli", action="store_true", help="以纯命令行/后台服务模式启动（不弹窗）")
    parser.add_argument("--port", type=int, default=None, help="监听端口（未指定时读取设置中的保存端口，默认 8787）")
    parser.add_argument("--self-test-updater", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--wait-for-instance", type=int, help=argparse.SUPPRESS)
    args, _ = parser.parse_known_args()

    if args.self_test_updater:
        from updater import _get_ssl_context, _make_opener

        ctx = _get_ssl_context()
        ca_stats = ctx.cert_store_stats()
        opener = _make_opener(use_system_proxy=True)
        req = urllib.request.Request(
            "https://data.jsdelivr.com/v1/package/gh/wangchangkui/lanbridge",
            headers={"User-Agent": "LanBridge-SelfTest"},
        )
        with opener.open(req, timeout=8.0) as resp:
            urllib_ok = resp.status == 200 and len(resp.read(512)) > 10
        res = check_for_updates("v1.0.0")
        res["ssl_ca_stats"] = ca_stats
        res["urllib_native_tls_ok"] = urllib_ok
        mac_sck_ok = True
        mac_rtc_ok = True
        if sys.platform == "darwin":
            sck_lib = load_macos_sck_dylib()
            mac_sck_ok = bool(
                sck_lib is not None
                and int(sck_lib.lb_sck_available()) == 1
                and hasattr(sck_lib, "lb_h264_start")
            )
            rtc_dylib_path = RustRtcSidecar.find_macos_rtc_dylib()
            if rtc_dylib_path:
                try:
                    rtc_cdll = ctypes.CDLL(rtc_dylib_path)
                    mac_rtc_ok = hasattr(rtc_cdll, "lb_rtc_start_macos_inproc")
                except Exception as exc:
                    mac_rtc_ok = False
                    res["macos_rtc_dylib_err"] = str(exc)
            else:
                mac_rtc_ok = False
            res["macos_sck_dylib_ok"] = mac_sck_ok
            res["macos_rtc_dylib_ok"] = mac_rtc_ok
        payload = "UPDATER_SELF_TEST: " + json.dumps(res, ensure_ascii=True)
        if sys.stdout is not None:
            print(payload, flush=True)
        for stream in (sys.stdout, sys.stderr):
            if stream is not None:
                try:
                    stream.flush()
                except Exception:
                    pass
        ok_all = bool(
            urllib_ok
            and mac_sck_ok
            and mac_rtc_ok
            and ca_stats.get("x509_ca", 0) >= 10
            and res.get("ok")
            and res.get("has_update")
        )
        # check_for_updates() races multiple mirrors in ThreadPoolExecutor threads;
        # use os._exit() so atexit does not block waiting on losing mirror threads.
        os._exit(0 if ok_all else 1)

    logging.getLogger("werkzeug").setLevel(logging.ERROR)
    cleanup_stale_updates()

    if args.port is not None:
        preferred_port = int(args.port)
    elif os.environ.get("LANBRIDGE_PORT", "").strip():
        preferred_port = int(os.environ["LANBRIDGE_PORT"].strip())
    else:
        try:
            preferred_port = Database(get_data_dir()).get_server_port(DEFAULT_PORT)
        except Exception:
            preferred_port = DEFAULT_PORT

    if sys.platform == "win32" and args.wait_for_instance and windows_admin():
        wait_for_instance(args.wait_for_instance)
    if not args.cli and try_wake_existing_instance(preferred_port):
        return

    port = find_available_port(preferred_port)
    flask_app = create_app(port=port, start_watcher=True)
    watcher = flask_app.extensions.get("watcher")
    db = flask_app.extensions.get("db")
    bus = flask_app.extensions.get("bus")
    remote_mgr = flask_app.extensions.get("remote_mgr")
    ai_mgr = flask_app.extensions.get("ai_mgr")

    ui_holder = {"ui": None}

    @flask_app.route("/api/launcher/show", methods=["POST"])
    def api_launcher_show():
        ui = ui_holder.get("ui")
        if ui:
            ui.schedule_show()
        return jsonify({"ok": True})

    server = _start_werkzeug_server(flask_app, port)

    addrs = get_lan_addresses()
    lan_urls = [
        {"ip": a["ip"], "adapter": a["adapter"], "url": f"http://{a['ip']}:{port}"}
        for a in addrs
    ]

    use_gui = (not args.cli) and (tk is not None) and _has_gui_display()
    if not use_gui:
        run_cli_mode(port=port, lan_urls=lan_urls, server=server, watcher=watcher, remote_mgr=remote_mgr)
        return

    ui = LanBridgeLauncherApp(
        port=port,
        lan_urls=lan_urls,
        server=server,
        watcher=watcher,
        flask_app=flask_app,
        db=db,
        bus=bus,
        remote_mgr=remote_mgr,
        ai_mgr=ai_mgr,
        start_silent=args.silent,
    )
    ui_holder["ui"] = ui
    ui.run()


if __name__ == "__main__":
    try:
        main()
    except Exception:
        err_text = traceback.format_exc()
        try:
            with open(os.path.join(get_app_dir(), "launcher_error.log"), "w", encoding="utf-8") as f:
                f.write(err_text)
        except Exception:
            pass
        is_headless = ("--cli" in sys.argv) or ("--self-test-updater" in sys.argv)
        if not is_headless and tk is not None and messagebox is not None and _has_gui_display():
            try:
                root = tk.Tk()
                root.withdraw()
                messagebox.showerror("LanBridge 启动失败", f"启动时发生错误：\n\n{err_text[:600]}")
                root.destroy()
            except Exception:
                pass
        else:
            if sys.stderr is not None:
                sys.stderr.write(err_text)
                sys.stderr.flush()
            os._exit(1)
