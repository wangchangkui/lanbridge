import os
import sys
import threading
from typing import Callable, Optional

from PIL import Image, ImageDraw

if sys.platform == "win32":
    import win32api
    import win32con
    import win32gui

    WM_TRAYICON = win32con.WM_USER + 20
else:
    win32api = None
    win32con = None
    win32gui = None
    WM_TRAYICON = 0x0414

MENU_OPEN = 1001
MENU_EXIT = 1002


def ensure_tray_icon_file(ico_path: str) -> str:
    """Generate a crisp multi-resolution LanBridge .ico file if missing."""
    if os.path.isfile(ico_path):
        return ico_path

    size = 128
    img = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    draw = ImageDraw.Draw(img)

    # Dark rounded square background (#0F172A)
    draw.rounded_rectangle([8, 8, size - 8, size - 8], radius=28, fill=(15, 23, 42, 255))

    # Crisp dual-link motif: Signal Blue (#3B82F6) + Pure White (#FFFFFF)
    draw.rounded_rectangle([26, 46, 78, 82], radius=18, outline=(59, 130, 246, 255), width=11)
    draw.rounded_rectangle([50, 46, 102, 82], radius=18, outline=(255, 255, 255, 255), width=11)

    os.makedirs(os.path.dirname(ico_path), exist_ok=True)
    img.save(ico_path, format="ICO", sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64)])
    return ico_path


class WindowsSystemTray:
    """Native Windows notification-area (system tray) icon with right-click Open / Exit menu."""

    def __init__(
        self,
        ico_path: str,
        tooltip: str,
        on_open: Callable[[], None],
        on_exit: Callable[[], None],
    ):
        self.ico_path = ensure_tray_icon_file(ico_path)
        self.tooltip = tooltip[:120]
        self.on_open = on_open
        self.on_exit = on_exit

        self._hwnd: Optional[int] = None
        self._hicon = None
        self._thread: Optional[threading.Thread] = None
        self._ready = threading.Event()
        self._taskbar_created_msg = (
            win32gui.RegisterWindowMessage("TaskbarCreated") if win32gui is not None else 0
        )

    def start(self):
        if sys.platform != "win32" or win32gui is None:
            return
        if self._thread and self._thread.is_alive():
            return
        self._ready.clear()
        self._thread = threading.Thread(target=self._run, name="LanBridgeTray", daemon=True)
        self._thread.start()
        self._ready.wait(timeout=3.0)

    def update_tooltip(self, tooltip: str):
        self.tooltip = tooltip
        if not self._hwnd or not self._hicon or win32gui is None:
            return
        try:
            flags = win32gui.NIF_ICON | win32gui.NIF_TIP
            win32gui.Shell_NotifyIcon(
                win32gui.NIM_MODIFY,
                (self._hwnd, 0, flags, WM_TRAYICON, self._hicon, self.tooltip[:120]),
            )
        except Exception:
            pass

    def show_balloon(self, title: str, message: str):
        if not self._hwnd or not self._hicon:
            return
        try:
            flags = win32gui.NIF_INFO | win32gui.NIF_ICON | win32gui.NIF_TIP
            win32gui.Shell_NotifyIcon(
                win32gui.NIM_MODIFY,
                (
                    self._hwnd,
                    0,
                    flags,
                    WM_TRAYICON,
                    self._hicon,
                    self.tooltip,
                    message[:250],
                    2500,
                    title[:60],
                    win32gui.NIIF_INFO,
                ),
            )
        except Exception:
            pass

    def stop(self):
        hwnd = self._hwnd
        if hwnd:
            try:
                win32gui.PostMessage(hwnd, win32con.WM_CLOSE, 0, 0)
            except Exception:
                pass

    def _add_icon(self):
        if not self._hwnd:
            return
        try:
            self._hicon = win32gui.LoadImage(
                0,
                self.ico_path,
                win32con.IMAGE_ICON,
                0,
                0,
                win32con.LR_LOADFROMFILE | win32con.LR_DEFAULTSIZE,
            )
        except Exception:
            self._hicon = win32gui.LoadIcon(0, win32con.IDI_APPLICATION)

        flags = win32gui.NIF_ICON | win32gui.NIF_MESSAGE | win32gui.NIF_TIP
        nid = (self._hwnd, 0, flags, WM_TRAYICON, self._hicon, self.tooltip)
        try:
            win32gui.Shell_NotifyIcon(win32gui.NIM_ADD, nid)
        except Exception:
            try:
                win32gui.Shell_NotifyIcon(win32gui.NIM_MODIFY, nid)
            except Exception:
                pass

    def _remove_icon(self):
        if self._hwnd:
            try:
                win32gui.Shell_NotifyIcon(win32gui.NIM_DELETE, (self._hwnd, 0))
            except Exception:
                pass

    def _show_context_menu(self):
        menu = win32gui.CreatePopupMenu()
        win32gui.AppendMenu(menu, win32con.MF_STRING, MENU_OPEN, "打开")
        win32gui.AppendMenu(menu, win32con.MF_SEPARATOR, 0, "")
        win32gui.AppendMenu(menu, win32con.MF_STRING, MENU_EXIT, "退出")

        pos = win32gui.GetCursorPos()
        try:
            win32gui.SetForegroundWindow(self._hwnd)
        except Exception:
            pass

        cmd = win32gui.TrackPopupMenu(
            menu,
            win32con.TPM_LEFTALIGN | win32con.TPM_BOTTOMALIGN | win32con.TPM_RETURNCMD,
            pos[0],
            pos[1],
            0,
            self._hwnd,
            None,
        )
        win32gui.PostMessage(self._hwnd, win32con.WM_NULL, 0, 0)
        win32gui.DestroyMenu(menu)

        if cmd == MENU_OPEN:
            self.on_open()
        elif cmd == MENU_EXIT:
            self.on_exit()

    def _wnd_proc(self, hwnd, msg, wparam, lparam):
        if msg == self._taskbar_created_msg:
            self._add_icon()
            return 0
        if msg == WM_TRAYICON:
            if lparam in (win32con.WM_LBUTTONUP, win32con.WM_LBUTTONDBLCLK):
                self.on_open()
            elif lparam == win32con.WM_RBUTTONUP:
                self._show_context_menu()
            return 0
        if msg == win32con.WM_CLOSE:
            self._remove_icon()
            win32gui.DestroyWindow(hwnd)
            return 0
        if msg == win32con.WM_DESTROY:
            self._remove_icon()
            self._hwnd = None
            win32gui.PostQuitMessage(0)
            return 0
        return win32gui.DefWindowProc(hwnd, msg, wparam, lparam)

    def _run(self):
        hinst = win32api.GetModuleHandle(None)
        class_name = f"LanBridgeTrayClass_{os.getpid()}"

        wc = win32gui.WNDCLASS()
        wc.hInstance = hinst
        wc.lpszClassName = class_name
        wc.lpfnWndProc = self._wnd_proc

        try:
            win32gui.RegisterClass(wc)
        except Exception:
            pass

        self._hwnd = win32gui.CreateWindow(
            class_name,
            "LanBridgeTray",
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            hinst,
            None,
        )
        self._add_icon()
        self._ready.set()
        win32gui.PumpMessages()
