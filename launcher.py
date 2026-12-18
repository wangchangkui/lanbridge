import argparse
import ctypes
import io
import json
import logging
import os
import plistlib
import signal
import subprocess
import sys
import threading
import time
import traceback
import urllib.request
import uuid
import webbrowser
from typing import Optional

# Ensure project directory is on sys.path regardless of working directory
BASE_DIR = os.path.dirname(os.path.abspath(__file__))
if BASE_DIR not in sys.path:
    sys.path.insert(0, BASE_DIR)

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
from werkzeug.serving import make_server

from app import create_app, find_available_port
from net_utils import get_lan_addresses
from paths import get_app_dir, get_default_save_dir, get_resource_dir, is_frozen
from screenshot_tool import GlobalHotkeyManager, ScreenshotOverlay
from tray import WindowsSystemTray, ensure_tray_icon_file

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
    # Bypass system HTTP proxy (e.g. Clash / sing-box) when talking to 127.0.0.1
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
                        f"本机访问地址：\nhttp://127.0.0.1:{port}\n\n"
                        f"是否立即在浏览器中打开？",
                    )
                    root.destroy()
                    if open_now:
                        webbrowser.open(f"http://127.0.0.1:{port}")
                else:
                    print(f"LanBridge 已在运行: {url} (本机 http://127.0.0.1:{port})")
                return True
    except Exception:
        pass
    return False


def _has_gui_display() -> bool:
    if sys.platform in ("win32", "darwin"):
        return True
    return bool(os.environ.get("DISPLAY") or os.environ.get("WAYLAND_DISPLAY"))


class LanBridgeLauncherApp:
    def __init__(self, port: int, lan_urls: list, server, watcher, db=None, bus=None, start_silent: bool = False):
        self.port = port
        self.lan_urls = lan_urls
        self.primary_url = lan_urls[0]["url"] if lan_urls else f"http://127.0.0.1:{port}"
        self.local_url = f"http://127.0.0.1:{port}"
        self.server = server
        self.watcher = watcher
        self.db = db
        self.bus = bus
        self._closing = False
        self._shown_tray_hint = start_silent
        self._is_win = sys.platform == "win32"
        self._is_mac = sys.platform == "darwin"
        self._active_screenshot: Optional[ScreenshotOverlay] = None
        self.hotkey_mgr = GlobalHotkeyManager(on_trigger=self.schedule_screenshot)

        ico = ensure_tray_icon_file(ICON_PATH)

        self.root = tk.Tk()
        self.root.title("LanBridge · 局域网剪贴板与传文件")
        self.root.configure(bg="#F4F6F9")
        self.root.resizable(False, False)
        if self._is_win:
            try:
                self.root.iconbitmap(ico)
            except Exception:
                pass

        self._build_ui()
        self._center_window(540, 610)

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
            # Start Ctrl+1 global screenshot hotkey if enabled in settings
            cur_s = self.db.get_settings() if self.db else {"screenshot_hotkey_enabled": True}
            if cur_s.get("screenshot_hotkey_enabled", True):
                self.hotkey_mgr.start()
        elif self._is_mac:
            self.tray = None
            # macOS standard behavior: closing window hides it while keeping app alive in Dock;
            # clicking Dock icon reopens window, and Dock -> Quit (or Cmd+Q) stops server cleanly.
            self.root.protocol("WM_DELETE_WINDOW", self.hide_to_tray)
            try:
                self.root.createcommand("::tk::mac::ReopenApplication", self.schedule_show)
                self.root.createcommand("::tk::mac::Quit", self.schedule_exit)
            except Exception:
                pass
        else:
            self.tray = None
            self.root.protocol("WM_DELETE_WINDOW", self.quit_app)

    def _center_window(self, w: int, h: int):
        self.root.update_idletasks()
        req_w = max(w, self.root.winfo_reqwidth() + 20)
        req_h = max(h, self.root.winfo_reqheight() + 20)
        sw = self.root.winfo_screenwidth()
        sh = self.root.winfo_screenheight()
        x = max(0, (sw - req_w) // 2)
        y = max(0, (sh - req_h) // 2 - 30)
        self.root.geometry(f"{req_w}x{req_h}+{x}+{y}")

    def _bring_to_front(self):
        self.root.deiconify()
        try:
            self.root.state("normal")
        except Exception:
            pass
        self.root.lift()
        if self._is_win:
            self.root.attributes("-topmost", True)
            self.root.focus_force()
            self.root.after(350, lambda: self.root.attributes("-topmost", False))

    def _build_ui(self):
        if self._is_win:
            ui_font, mono_font, os_label, copy_key, paste_key = (
                "Microsoft YaHei UI", "Consolas", "Windows", "Ctrl+C", "Ctrl+V"
            )
        elif self._is_mac:
            ui_font, mono_font, os_label, copy_key, paste_key = (
                "PingFang SC", "Menlo", "Mac", "Cmd+C", "Cmd+V"
            )
        else:
            ui_font, mono_font, os_label, copy_key, paste_key = (
                "Sans", "Monospace", "Linux", "Ctrl+C", "Ctrl+V"
            )

        font_title = (ui_font, 15, "bold")
        font_body = (ui_font, 10)
        font_label = (ui_font, 9, "bold")
        font_mono = (mono_font, 12, "bold")
        font_small = (ui_font, 9)

        container = tk.Frame(self.root, bg="#F4F6F9", padx=22, pady=18)
        container.pack(fill="both", expand=True)

        header = tk.Frame(container, bg="#F4F6F9")
        header.pack(fill="x", pady=(0, 6))

        tk.Label(header, text="LanBridge", font=font_title, bg="#F4F6F9", fg="#0F172A").pack(side="left")

        tk.Label(
            header,
            text="  ● 后台运行中  ",
            font=(ui_font, 9, "bold"),
            bg="#ECFDF5",
            fg="#059669",
            pady=3,
        ).pack(side="right")

        tk.Label(
            container,
            text=f"{os_label} {copy_key} 剪贴板监听已开启（保留近 100 条），支持大文件断点续传。",
            font=font_small,
            bg="#F4F6F9",
            fg="#475569",
            anchor="w",
        ).pack(fill="x", pady=(0, 14))

        # Primary LAN URL Card
        lan_card = tk.Frame(
            container,
            bg="#FFFFFF",
            highlightbackground="#CBD5E1",
            highlightthickness=1,
            padx=16,
            pady=14,
        )
        lan_card.pack(fill="x", pady=(0, 12))

        tk.Label(
            lan_card,
            text="Mac / 手机浏览器访问地址（同一局域网下打开）",
            font=font_label,
            bg="#FFFFFF",
            fg="#2563EB",
            anchor="w",
        ).pack(fill="x", pady=(0, 8))

        lan_row = tk.Frame(lan_card, bg="#FFFFFF")
        lan_row.pack(fill="x")

        self.lan_entry = tk.Entry(
            lan_row,
            font=font_mono,
            bg="#EDF1F7",
            fg="#0F172A",
            relief="flat",
            bd=6,
            readonlybackground="#EDF1F7",
        )
        self.lan_entry.insert(0, self.primary_url)
        self.lan_entry.configure(state="readonly")
        self.lan_entry.pack(side="left", fill="x", expand=True, padx=(0, 8))

        self.copy_btn = tk.Button(
            lan_row,
            text="复制地址",
            font=(ui_font, 9, "bold"),
            bg="#EFF6FF",
            fg="#2563EB",
            activebackground="#DBEAFE",
            activeforeground="#1D4ED8",
            relief="flat",
            padx=12,
            pady=6,
            cursor="hand2",
            command=self.copy_lan_url,
        )
        self.copy_btn.pack(side="right")

        if self.lan_urls:
            adapter_name = self.lan_urls[0].get("adapter", "")
            if adapter_name:
                tk.Label(
                    lan_card,
                    text=f"网卡：{adapter_name}",
                    font=(ui_font, 8),
                    bg="#FFFFFF",
                    fg="#64748B",
                    anchor="w",
                ).pack(fill="x", pady=(6, 0))

        # Localhost Card
        local_card = tk.Frame(
            container,
            bg="#FFFFFF",
            highlightbackground="#E2E8F0",
            highlightthickness=1,
            padx=16,
            pady=12,
        )
        local_card.pack(fill="x", pady=(0, 14))

        local_row = tk.Frame(local_card, bg="#FFFFFF")
        local_row.pack(fill="x")

        tk.Label(local_row, text="本机地址：", font=font_body, bg="#FFFFFF", fg="#475569").pack(side="left")
        tk.Label(local_row, text=self.local_url, font=(mono_font, 11, "bold"), bg="#FFFFFF", fg="#0F172A").pack(
            side="left"
        )

        # Auto-Save Directory Card
        current_save_dir = self.db.get_save_dir() if self.db else get_default_save_dir()
        save_card = tk.Frame(
            container,
            bg="#FFFFFF",
            highlightbackground="#E2E8F0",
            highlightthickness=1,
            padx=16,
            pady=12,
        )
        save_card.pack(fill="x", pady=(0, 12))

        tk.Label(
            save_card,
            text="文件接收保存目录（网页上传后自动存入此文件夹，无需二次下载）",
            font=font_label,
            bg="#FFFFFF",
            fg="#0F172A",
            anchor="w",
        ).pack(fill="x", pady=(0, 8))

        save_row = tk.Frame(save_card, bg="#FFFFFF")
        save_row.pack(fill="x")

        self.save_dir_var = tk.StringVar(value=current_save_dir)
        self.save_dir_entry = tk.Entry(
            save_row,
            textvariable=self.save_dir_var,
            font=(mono_font, 10),
            bg="#EDF1F7",
            fg="#0F172A",
            relief="flat",
            bd=6,
            readonlybackground="#EDF1F7",
        )
        self.save_dir_entry.configure(state="readonly")
        self.save_dir_entry.pack(side="left", fill="x", expand=True, padx=(0, 6))

        tk.Button(
            save_row,
            text="更改目录",
            font=(ui_font, 9, "bold"),
            bg="#EFF6FF",
            fg="#2563EB",
            activebackground="#DBEAFE",
            activeforeground="#1D4ED8",
            relief="flat",
            padx=10,
            pady=5,
            cursor="hand2",
            command=self.choose_save_dir,
        ).pack(side="left", padx=(0, 6))

        tk.Button(
            save_row,
            text="打开目录",
            font=(ui_font, 9),
            bg="#F8FAFC",
            fg="#0F172A",
            activebackground="#E2E8F0",
            relief="solid",
            bd=1,
            padx=10,
            pady=4,
            cursor="hand2",
            command=self.open_save_dir,
        ).pack(side="right")

        # Sync & Startup Settings Card
        current_settings = (
            self.db.get_settings()
            if self.db
            else {"watcher_enabled": True, "auto_sync_to_windows": True}
        )
        settings_card = tk.Frame(
            container,
            bg="#FFFFFF",
            highlightbackground="#E2E8F0",
            highlightthickness=1,
            padx=16,
            pady=12,
        )
        settings_card.pack(fill="x", pady=(0, 12))

        tk.Label(
            settings_card,
            text=f"{os_label} 同步与启动设置",
            font=font_label,
            bg="#FFFFFF",
            fg="#0F172A",
            anchor="w",
        ).pack(fill="x", pady=(0, 6))

        self.watcher_var = tk.BooleanVar(value=bool(current_settings.get("watcher_enabled", True)))
        tk.Checkbutton(
            settings_card,
            text=f"监听 {os_label} {copy_key}（复制文字或截图自动同步到网页）",
            variable=self.watcher_var,
            command=self.toggle_watcher,
            font=(ui_font, 9),
            bg="#FFFFFF",
            fg="#0F172A",
            activebackground="#FFFFFF",
            selectcolor="#FFFFFF",
            cursor="hand2",
            anchor="w",
        ).pack(fill="x", pady=2)

        self.auto_sync_var = tk.BooleanVar(value=bool(current_settings.get("auto_sync_to_windows", True)))
        tk.Checkbutton(
            settings_card,
            text=f"自动写入 {os_label} 剪贴板（其他设备发送内容直接 {paste_key} 粘贴）",
            variable=self.auto_sync_var,
            command=self.toggle_auto_sync,
            font=(ui_font, 9),
            bg="#FFFFFF",
            fg="#0F172A",
            activebackground="#FFFFFF",
            selectcolor="#FFFFFF",
            cursor="hand2",
            anchor="w",
        ).pack(fill="x", pady=2)

        if self._is_win:
            self.screenshot_hk_var = tk.BooleanVar(
                value=bool(current_settings.get("screenshot_hotkey_enabled", True))
            )
            tk.Checkbutton(
                settings_card,
                text="启用 Ctrl+1 快捷截图与标注（支持窗口吸附、箭头、序号、马赛克并自动同步）",
                variable=self.screenshot_hk_var,
                command=self.toggle_screenshot_hotkey,
                font=(ui_font, 9),
                bg="#FFFFFF",
                fg="#0F172A",
                activebackground="#FFFFFF",
                selectcolor="#FFFFFF",
                cursor="hand2",
                anchor="w",
            ).pack(fill="x", pady=2)

        self.autostart_var = tk.BooleanVar(value=is_autostart_enabled())
        tk.Checkbutton(
            settings_card,
            text="开机自动静默启动（Windows 托盘 / macOS LaunchAgent / Linux XDG）",
            variable=self.autostart_var,
            command=self.toggle_autostart,
            font=(ui_font, 9),
            bg="#FFFFFF",
            fg="#0F172A",
            activebackground="#FFFFFF",
            selectcolor="#FFFFFF",
            cursor="hand2",
            anchor="w",
        ).pack(fill="x", pady=2)

        if self._is_win:
            tip_text = "关闭此窗口会自动隐藏到右下角托盘继续运行；右键托盘图标可「打开」或「退出」。"
        elif self._is_mac:
            tip_text = "关闭此窗口会在后台继续运行；点击程序坞（Dock）图标可重新唤出，右键图标选退出可关闭。"
        else:
            tip_text = "提示：点击「最小化」可在后台持续运行；命令行运行可加 --cli 参数。"
        tk.Label(
            container,
            text=tip_text,
            font=(ui_font, 9),
            bg="#F4F6F9",
            fg="#64748B",
            anchor="w",
        ).pack(fill="x", pady=(0, 12))

        btn_row = tk.Frame(container, bg="#F4F6F9")
        btn_row.pack(fill="x")

        tk.Button(
            btn_row,
            text="在浏览器打开",
            font=(ui_font, 10, "bold"),
            bg="#2563EB",
            fg="#FFFFFF",
            activebackground="#1D4ED8",
            activeforeground="#FFFFFF",
            relief="flat",
            padx=16,
            pady=8,
            cursor="hand2",
            command=self.open_browser,
        ).pack(side="left", padx=(0, 10))

        if self._is_win:
            tk.Button(
                btn_row,
                text="立即截图 (Ctrl+1)",
                font=(ui_font, 10, "bold"),
                bg="#EFF6FF",
                fg="#2563EB",
                activebackground="#DBEAFE",
                activeforeground="#1D4ED8",
                relief="flat",
                padx=14,
                pady=8,
                cursor="hand2",
                command=self.trigger_screenshot_from_panel,
            ).pack(side="left", padx=(0, 10))
            tk.Button(
                btn_row,
                text="隐藏到右下角托盘",
                font=(ui_font, 10),
                bg="#FFFFFF",
                fg="#0F172A",
                activebackground="#E2E8F0",
                relief="solid",
                bd=1,
                padx=14,
                pady=7,
                cursor="hand2",
                command=self.hide_to_tray,
            ).pack(side="left")
        elif self._is_mac:
            tk.Button(
                btn_row,
                text="隐藏到后台",
                font=(ui_font, 10),
                bg="#FFFFFF",
                fg="#0F172A",
                activebackground="#E2E8F0",
                relief="solid",
                bd=1,
                padx=14,
                pady=7,
                cursor="hand2",
                command=self.hide_to_tray,
            ).pack(side="left", padx=(0, 8))
            tk.Button(
                btn_row,
                text="退出服务",
                font=(ui_font, 10),
                bg="#FEF2F2",
                fg="#DC2626",
                activebackground="#FEE2E2",
                relief="flat",
                padx=12,
                pady=8,
                cursor="hand2",
                command=self.quit_app,
            ).pack(side="right")
        else:
            tk.Button(
                btn_row,
                text="最小化",
                font=(ui_font, 10),
                bg="#FFFFFF",
                fg="#0F172A",
                activebackground="#E2E8F0",
                relief="solid",
                bd=1,
                padx=14,
                pady=7,
                cursor="hand2",
                command=self.root.iconify,
            ).pack(side="left")

    def copy_lan_url(self):
        try:
            self.root.clipboard_clear()
            self.root.clipboard_append(self.primary_url)
            self.root.update()
            self.copy_btn.configure(text="已复制 ✓", bg="#ECFDF5", fg="#059669")
            self.root.after(
                1800,
                lambda: self.copy_btn.configure(text="复制地址", bg="#EFF6FF", fg="#2563EB"),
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

    def toggle_watcher(self):
        if self.db:
            settings = self.db.set_setting("watcher_enabled", bool(self.watcher_var.get()))
            if self.bus:
                self.bus.publish("settings_updated", settings)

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
                messagebox.showwarning(
                    "快捷键被占用",
                    "Ctrl+1 全局快捷键当前已被其他软件（如其他截图工具）占用，请先关闭冲突热键后重新勾选。",
                )
        else:
            self.hotkey_mgr.stop()

    def schedule_screenshot(self):
        if not self._closing:
            try:
                self.root.after(0, self._open_screenshot_overlay)
            except Exception:
                pass

    def trigger_screenshot_from_panel(self):
        """Hide control panel briefly before grabbing screen so the panel itself isn't in the way."""
        if self._active_screenshot is not None:
            return
        was_visible = bool(self.root.winfo_viewable())
        if was_visible:
            self.root.withdraw()
            self.root.update_idletasks()
            self.root.after(180, self._open_screenshot_overlay)
        else:
            self._open_screenshot_overlay()

    def _open_screenshot_overlay(self):
        if self._closing or self._active_screenshot is not None:
            return
        try:
            self._active_screenshot = ScreenshotOverlay(
                parent=self.root,
                on_complete=self._on_screenshot_captured,
                on_close=self._on_screenshot_closed,
            )
        except Exception as e:
            self._active_screenshot = None
            if messagebox is not None:
                messagebox.showerror("截图启动失败", f"无法打开截图窗口：\n{e}")

    def _on_screenshot_closed(self):
        self._active_screenshot = None

    def _on_screenshot_captured(self, img):
        """Save annotated screenshot to DB, push to Web clients via SSE, and copy to Windows clipboard."""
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

            # Write to system clipboard first (watcher marks hash as ignored to prevent echo duplicate)
            if self.watcher:
                self.watcher.write_image_file(full_path)

            item = self.db.add_clipboard_item(
                content_type="image",
                content=f"标注截图 {w}×{ht}",
                content_hash=h,
                source="windows",
                source_label="Windows 截图",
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
        if not self._closing:
            try:
                self.root.after(0, self._bring_to_front)
            except Exception:
                pass

    def schedule_exit(self):
        if not self._closing:
            try:
                self.root.after(0, self.quit_app)
            except Exception:
                pass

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
            if self.watcher:
                self.watcher.stop()
        except Exception:
            pass
        try:
            if self.server:
                threading.Thread(target=self.server.shutdown, daemon=True).start()
        except Exception:
            pass
        try:
            self.root.destroy()
        except Exception:
            pass

    def run(self):
        self.root.mainloop()


def run_cli_mode(port: int, lan_urls: list, server, watcher):
    """Headless / CLI runner for Linux servers, Docker, and systemd services."""
    backend = getattr(watcher, "backend_name", "none")
    print("\n" + "=" * 62)
    print("  LanBridge 局域网剪贴板 & 大文件断点续传服务已启动 (CLI 模式)")
    print("=" * 62)
    print(f"  本机访问地址 :  http://127.0.0.1:{port}")
    for u in lan_urls[:4]:
        print(f"  局域网访问   :  {u['url']}   ({u['adapter']})")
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
        server.shutdown()


def main():
    parser = argparse.ArgumentParser(description="LanBridge - 局域网剪贴板与大文件断点续传")
    parser.add_argument("--silent", action="store_true", help="静默启动到托盘（Windows）")
    parser.add_argument("--cli", action="store_true", help="以纯命令行/后台服务模式启动（不弹窗）")
    parser.add_argument("--port", type=int, default=DEFAULT_PORT, help="监听端口（默认 8787）")
    args, _ = parser.parse_known_args()

    logging.getLogger("werkzeug").setLevel(logging.ERROR)

    if not args.cli and try_wake_existing_instance(args.port):
        return

    port = find_available_port(args.port)
    flask_app = create_app(port=port, start_watcher=True)
    watcher = flask_app.extensions.get("watcher")
    db = flask_app.extensions.get("db")
    bus = flask_app.extensions.get("bus")

    ui_holder = {"ui": None}

    @flask_app.route("/api/launcher/show", methods=["POST"])
    def api_launcher_show():
        ui = ui_holder.get("ui")
        if ui:
            ui.schedule_show()
        return jsonify({"ok": True})

    server = make_server("0.0.0.0", port, flask_app, threaded=True)
    srv_thread = threading.Thread(target=server.serve_forever, name="LanBridgeHTTP", daemon=True)
    srv_thread.start()

    addrs = get_lan_addresses()
    lan_urls = [
        {"ip": a["ip"], "adapter": a["adapter"], "url": f"http://{a['ip']}:{port}"}
        for a in addrs
    ]

    use_gui = (not args.cli) and (tk is not None) and _has_gui_display()
    if not use_gui:
        run_cli_mode(port=port, lan_urls=lan_urls, server=server, watcher=watcher)
        return

    ui = LanBridgeLauncherApp(
        port=port,
        lan_urls=lan_urls,
        server=server,
        watcher=watcher,
        db=db,
        bus=bus,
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
        if tk is not None and messagebox is not None and _has_gui_display():
            try:
                root = tk.Tk()
                root.withdraw()
                messagebox.showerror("LanBridge 启动失败", f"启动时发生错误：\n\n{err_text[:600]}")
                root.destroy()
            except Exception:
                pass
        else:
            sys.stderr.write(err_text)
            sys.exit(1)
