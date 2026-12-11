import argparse
import ctypes
import json
import logging
import os
import sys
import threading
import traceback
import urllib.request
import webbrowser
import winreg
import tkinter as tk
from tkinter import messagebox

# Ensure project directory is on sys.path regardless of working directory
BASE_DIR = os.path.dirname(os.path.abspath(__file__))
if BASE_DIR not in sys.path:
    sys.path.insert(0, BASE_DIR)

# Enable crisp high-DPI rendering on Windows
try:
    ctypes.windll.shcore.SetProcessDpiAwareness(1)
except Exception:
    try:
        ctypes.windll.user32.SetProcessDPIAware()
    except Exception:
        pass

from flask import jsonify
from werkzeug.serving import make_server

from app import create_app, find_available_port
from net_utils import get_lan_addresses
from paths import get_app_dir, get_resource_dir, is_frozen
from tray import WindowsSystemTray, ensure_tray_icon_file

DEFAULT_PORT = int(os.environ.get("LANBRIDGE_PORT", "8787"))
ICON_PATH = os.path.join(get_resource_dir(), "static", "lanbridge.ico")
RUN_REG_PATH = r"Software\Microsoft\Windows\CurrentVersion\Run"
RUN_REG_NAME = "LanBridge"


def _get_pythonw_exe() -> str:
    exe = sys.executable
    if exe.lower().endswith("python.exe"):
        candidate = exe[:-10] + "pythonw.exe"
        if os.path.isfile(candidate):
            return candidate
    return exe


def get_autostart_command() -> str:
    if is_frozen():
        return f'"{os.path.abspath(sys.executable)}" --silent'
    return f'"{_get_pythonw_exe()}" "{os.path.abspath(__file__)}" --silent'


def is_autostart_enabled() -> bool:
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, RUN_REG_PATH, 0, winreg.KEY_READ) as key:
            val, _ = winreg.QueryValueEx(key, RUN_REG_NAME)
            return bool(val)
    except FileNotFoundError:
        return False
    except Exception:
        return False


def set_autostart(enabled: bool) -> bool:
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

    # Fallback check if an older/CLI instance is running on the port
    try:
        with opener.open(f"http://127.0.0.1:{port}/api/info", timeout=0.6) as resp:
            if resp.status == 200:
                info = json.loads(resp.read().decode("utf-8"))
                url = info.get("primary_url", f"http://127.0.0.1:{port}")
                root = tk.Tk()
                root.withdraw()
                open_now = messagebox.askyesno(
                    "LanBridge 已在运行",
                    f"LanBridge 服务已在运行！\n\n"
                    f"Mac / 手机访问地址：\n{url}\n\n"
                    f"本机访问地址：\nhttp://127.0.0.1:{port}\n\n"
                    f"是否立即在浏览器中打开？",
                )
                root.destroy()
                if open_now:
                    webbrowser.open(f"http://127.0.0.1:{port}")
                return True
    except Exception:
        pass
    return False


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

        ico = ensure_tray_icon_file(ICON_PATH)

        self.root = tk.Tk()
        self.root.title("LanBridge · 局域网剪贴板与传文件")
        self.root.configure(bg="#F4F6F9")
        self.root.resizable(False, False)
        try:
            self.root.iconbitmap(ico)
        except Exception:
            pass

        self._build_ui()
        self._center_window(530, 520)

        if start_silent:
            self.root.withdraw()
        else:
            # Bring window cleanly to front on launch
            self._bring_to_front()

        # Closing window hides to system tray instead of killing the server!
        self.root.protocol("WM_DELETE_WINDOW", self.hide_to_tray)

        # Start native Windows system tray icon (Open / Exit)
        self.tray = WindowsSystemTray(
            ico_path=ico,
            tooltip=f"LanBridge ({self.primary_url})",
            on_open=self.schedule_show,
            on_exit=self.schedule_exit,
        )
        self.tray.start()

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
        self.root.state("normal")
        self.root.lift()
        self.root.attributes("-topmost", True)
        self.root.focus_force()
        self.root.after(350, lambda: self.root.attributes("-topmost", False))

    def _build_ui(self):
        font_title = ("Microsoft YaHei UI", 15, "bold")
        font_body = ("Microsoft YaHei UI", 10)
        font_label = ("Microsoft YaHei UI", 9, "bold")
        font_mono = ("Consolas", 12, "bold")
        font_small = ("Microsoft YaHei UI", 9)

        container = tk.Frame(self.root, bg="#F4F6F9", padx=22, pady=18)
        container.pack(fill="both", expand=True)

        # Header row
        header = tk.Frame(container, bg="#F4F6F9")
        header.pack(fill="x", pady=(0, 6))

        tk.Label(
            header, text="LanBridge", font=font_title, bg="#F4F6F9", fg="#0F172A"
        ).pack(side="left")

        tk.Label(
            header,
            text="  ● 后台运行中  ",
            font=("Microsoft YaHei UI", 9, "bold"),
            bg="#ECFDF5",
            fg="#059669",
            pady=3,
        ).pack(side="right")

        tk.Label(
            container,
            text="Windows Ctrl+C 剪贴板监听已开启（保留近 100 条），支持大文件断点续传。",
            font=font_small,
            bg="#F4F6F9",
            fg="#475569",
            anchor="w",
        ).pack(fill="x", pady=(0, 14))

        # Primary LAN URL Card (for Mac / Phone)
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
            font=("Microsoft YaHei UI", 9, "bold"),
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
                    font=("Microsoft YaHei UI", 8),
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

        tk.Label(
            local_row,
            text="本机地址：",
            font=font_body,
            bg="#FFFFFF",
            fg="#475569",
        ).pack(side="left")

        tk.Label(
            local_row,
            text=self.local_url,
            font=("Consolas", 11, "bold"),
            bg="#FFFFFF",
            fg="#0F172A",
        ).pack(side="left")

        # Windows Sync & Startup Settings Card
        current_settings = self.db.get_settings() if self.db else {
            "watcher_enabled": True,
            "auto_sync_to_windows": True,
        }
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
            text="Windows 同步与启动设置",
            font=font_label,
            bg="#FFFFFF",
            fg="#0F172A",
            anchor="w",
        ).pack(fill="x", pady=(0, 6))

        self.watcher_var = tk.BooleanVar(value=bool(current_settings.get("watcher_enabled", True)))
        tk.Checkbutton(
            settings_card,
            text="监听 Windows Ctrl+C（复制文字或截图自动同步到网页）",
            variable=self.watcher_var,
            command=self.toggle_watcher,
            font=("Microsoft YaHei UI", 9),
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
            text="自动写入 Windows 剪贴板（Mac/网页发送内容直接 Ctrl+V 粘贴）",
            variable=self.auto_sync_var,
            command=self.toggle_auto_sync,
            font=("Microsoft YaHei UI", 9),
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
            text="开机自动静默启动（直接驻留右下角托盘，不弹窗打扰）",
            variable=self.autostart_var,
            command=self.toggle_autostart,
            font=("Microsoft YaHei UI", 9),
            bg="#FFFFFF",
            fg="#0F172A",
            activebackground="#FFFFFF",
            selectcolor="#FFFFFF",
            cursor="hand2",
            anchor="w",
        ).pack(fill="x", pady=2)

        # Tray Tip
        tk.Label(
            container,
            text="关闭此窗口会自动隐藏到右下角托盘继续运行；右键托盘图标可「打开」或「退出」。",
            font=("Microsoft YaHei UI", 9),
            bg="#F4F6F9",
            fg="#64748B",
            anchor="w",
        ).pack(fill="x", pady=(0, 12))

        # Action Buttons
        btn_row = tk.Frame(container, bg="#F4F6F9")
        btn_row.pack(fill="x")

        tk.Button(
            btn_row,
            text="在浏览器打开",
            font=("Microsoft YaHei UI", 10, "bold"),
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

        tk.Button(
            btn_row,
            text="隐藏到右下角托盘",
            font=("Microsoft YaHei UI", 10),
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

    def toggle_autostart(self):
        desired = bool(self.autostart_var.get())
        ok = set_autostart(desired)
        if not ok:
            self.autostart_var.set(not desired)
            messagebox.showerror("设置失败", "写入开机自启配置失败，请检查权限后重试。")

    def open_browser(self):
        webbrowser.open(self.local_url)

    def hide_to_tray(self):
        self.root.withdraw()
        if not self._shown_tray_hint:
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


def main():
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("--silent", action="store_true")
    parser.add_argument("--port", type=int, default=DEFAULT_PORT)
    args, _ = parser.parse_known_args()

    logging.getLogger("werkzeug").setLevel(logging.ERROR)

    # If already running in tray, wake up its window (unless silent boot)
    if try_wake_existing_instance(args.port):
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
        try:
            root = tk.Tk()
            root.withdraw()
            messagebox.showerror("LanBridge 启动失败", f"启动时发生错误：\n\n{err_text[:600]}")
            root.destroy()
        except Exception:
            pass
