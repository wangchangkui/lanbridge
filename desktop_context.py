"""Short-lived desktop observations for one agent decision. No window titles leave this module."""
from __future__ import annotations

import os
import ctypes
import re
import shutil
import subprocess
import sys
import time
from dataclasses import dataclass, field
from functools import lru_cache
from typing import Optional


_ALIASES = {
    "微信": "wechat", "weixin": "wechat", "微信电脑版": "wechat", "wechatapp": "wechat",
    "记事本": "notepad", "资源管理器": "explorer", "文件资源管理器": "explorer",
    "google chrome": "chrome", "谷歌浏览器": "chrome", "edge": "msedge",
    "microsoft edge": "msedge", "火狐": "firefox", "计算器": "calculatorapp",
    "calc": "calculatorapp", "终端": "windowsterminal", "wt": "windowsterminal",
    "企业微信": "wxwork", "飞书": "feishu", "钉钉": "dingtalk",
    "word": "winword", "设置": "systemsettings", "visual studio code": "code", "vscode": "code",
}


def app_key(value: str) -> str:
    name = re.split(r"[\\/]", value.strip().strip('"'))[-1].casefold()
    name = re.sub(r"\.(exe|app|lnk)$", "", name)
    return _ALIASES.get(name, name)


@dataclass(frozen=True)
class Window:
    handle: int
    pid: int
    app: str
    minimized: bool = False
    hidden: bool = False
    main: bool = False
    rect: Optional[tuple] = None
    product: str = ""
    higher_integrity: bool = False
    activatable: bool = True

    @property
    def host_app(self):
        # Embedded Chromium often has a generic executable and a product-specific
        # FileDescription, e.g. "<application> WebHelper".
        if self.key in ("browser", "webhelper", "cefhelper", "renderer", "helper"):
            match = re.fullmatch(r"(.+?)\s+(?:web\s*helper|cef\s*helper|renderer|helper)(?:\s*\(.*\))?",
                                 self.product, re.I)
            if match:
                return match.group(1)
        return ""

    @property
    def key(self):
        return app_key(self.app)

    @property
    def identity(self):
        return self.handle, self.pid

    def mentioned(self, goal):
        names = {self.key, self.app.casefold(), self.product.casefold(), self.host_app.casefold()}
        names.update(alias for alias, key in _ALIASES.items() if key == self.key)
        for name in names:
            if not name:
                continue
            if name.isascii():
                if re.search(r"(?<![a-z0-9])" + re.escape(name) + r"(?![a-z0-9])", goal.casefold()):
                    return True
            elif name in goal and not any(alias != name and name in alias and alias in goal
                                          and _ALIASES[alias] != self.key for alias in _ALIASES):
                return True
        return False

    def matches(self, key):
        return bool(key and key in (self.key, app_key(self.product), app_key(self.host_app)))

    def on_monitor(self, mon):
        if not self.rect or self.minimized or self.hidden:
            return True
        l, t, r, b = self.rect
        return (l < mon["x"] + mon["w"] and r > mon["x"]
                and t < mon["y"] + mon["h"] and b > mon["y"])


@dataclass
class Desktop:
    front: Optional[Window] = None
    background: list = field(default_factory=list)
    focus: str = ""
    controls: list = field(default_factory=list)

    @property
    def native(self):
        if self.front and self.front.host_app:
            return True
        return bool(self.front and self.front.key and self.front.key not in (
            "chrome", "msedge", "chromium", "firefox", "brave", "opera", "vivaldi",
            "safari", "arc", "browser", "google chrome canary", "microsoft-edge", "google-chrome",
            "chrome-headless-shell", "chromium-browser",
        ))

    def matches(self, name):
        key = app_key(name)
        if not key:
            return []
        if self.front and self.front.matches(key):
            return [self.front]
        matches = [w for w in self.background if w.matches(key)]
        visible = [w for w in matches if not w.hidden]
        return visible or matches

    def single_target(self, goal):
        if self.front and self.front.mentioned(goal):
            return None
        candidates = [w for w in self.background if not w.hidden and w.mentioned(goal)]
        return candidates[0] if len(candidates) == 1 else None

    def describe(self, mon):
        data = {"前台": (self.front.app if self.front else "") or "未知",
                "焦点": self.focus or "未知", "可定位控件": self.controls}
        if self.front and self.front.product:
            data["应用名称"] = self.front.product
        if self.front and self.front.higher_integrity:
            data["权限"] = "前台窗口权限高于 LanBridge，无法可靠发送键鼠输入"
        if self.front and not self.front.on_monitor(mon):
            data["提示"] = "前台窗口不在本次截图中，勿按该窗口注入坐标或文字"
        data["后台"] = [
            {"window_id": str(i), "app": w.app, **({"名称": w.product} if w.product else {}),
             "状态": "隐藏/托盘" if w.hidden else "最小化" if w.minimized else "已打开"}
            for i, w in enumerate(self.background, 1)
        ]
        return data

    def resolve(self, window_id):
        # IDs are local to the snapshot supplied to the model, never OS handles.
        return next((w for i, w in enumerate(self.background, 1) if str(i) == str(window_id)), None)


@lru_cache(maxsize=128)
def _product_name(path):
    """Windows product metadata can identify apps whose executable has an unrelated name."""
    import win32api

    if path.startswith("\\\\"):
        return ""
    try:
        lang, code = win32api.GetFileVersionInfo(path, r"\VarFileInfo\Translation")[0]
        prefix = f"\\StringFileInfo\\{lang:04x}{code:04x}\\"
        name = str(win32api.GetFileVersionInfo(path, prefix + "FileDescription") or "").strip()
        return name if len(name) <= 60 and app_key(name) != app_key(path) else ""
    except Exception:
        return ""


def _integrity_level(process):
    import win32con
    import win32security

    token = win32security.OpenProcessToken(process, win32con.TOKEN_QUERY)
    try:
        sid = win32security.GetTokenInformation(token, win32security.TokenIntegrityLevel)[0]
        return sid.GetSubAuthority(sid.GetSubAuthorityCount() - 1)
    finally:
        token.Close()


@lru_cache(maxsize=1)
def windows_integrity():
    if sys.platform == "win32":
        import win32api
        return _integrity_level(win32api.GetCurrentProcess())
    return 0


def windows_admin():
    try:
        return sys.platform == "win32" and windows_integrity() >= 0x3000
    except Exception:
        return False


def _windows_process(pid):
    """Query just the image name and token level. No process memory access."""
    import win32api

    proc = win32api.OpenProcess(0x1000, False, pid)  # PROCESS_QUERY_LIMITED_INFORMATION
    try:
        buf = ctypes.create_unicode_buffer(32768)
        size = ctypes.c_ulong(len(buf))
        ok = ctypes.windll.kernel32.QueryFullProcessImageNameW(
            ctypes.c_void_p(int(proc)), 0, buf, ctypes.byref(size))
        path = buf.value if ok else ""
        try:
            higher = _integrity_level(proc) > windows_integrity()
        except Exception:
            # Token information may be unavailable even for a readable image.
            higher = False
        return os.path.basename(path), _product_name(path) if path else "", higher
    finally:
        proc.Close()


def _windows_desktop():
    import win32con
    import win32gui as gui
    import win32process

    foreground = gui.GetForegroundWindow()
    result = Desktop()
    processes = {}

    def visit(hwnd, _):
        try:
            front = hwnd == foreground
            visible = bool(gui.IsWindowVisible(hwnd))
            title = gui.GetWindowText(hwnd).strip()
            rect = gui.GetWindowRect(hwnd)
            if not front and visible and not gui.IsIconic(hwnd) and (rect[2] <= rect[0] or rect[3] <= rect[1]):
                return
            # Some embedded app windows get their title only after the first render.
            style = gui.GetWindowLong(hwnd, win32con.GWL_EXSTYLE)
            if not front and ((not visible and not title) or gui.GetWindow(hwnd, win32con.GW_OWNER)
                              or style & win32con.WS_EX_TOOLWINDOW):
                return
            pid = win32process.GetWindowThreadProcessId(hwnd)[1]
            if pid not in processes:
                try:
                    processes[pid] = _windows_process(pid)
                except Exception:
                    processes[pid] = "", "", False
            app, product, higher = processes[pid]
            # A Chromium shell can have a hidden launcher and a separate, visible WebHelper.
            # Compare the title locally. Do not retain it in the desktop snapshot.
            host = Window(hwnd, pid, app, product=product).host_app
            if not front and not title and not host:
                return
            main = bool(title and (title.casefold() == product.casefold() or
                                   app_key(title) in (app_key(app), app_key(host))))
            if not front and (not app or (not visible and not main)):
                return
            activatable = bool(gui.IsWindowEnabled(hwnd)) and not (style & 0x08000000)  # WS_EX_NOACTIVATE
            w = Window(hwnd, pid, app, bool(gui.IsIconic(hwnd)), not visible, main, rect, product, higher,
                       activatable)
            if front:
                result.front = w
            else:
                result.background.append(w)
        except Exception:
            # A window may close during enumeration.
            return

    gui.EnumWindows(visit, None)
    return result


def _mac_desktop():
    from AppKit import NSWorkspace

    workspace = NSWorkspace.sharedWorkspace()
    foreground = workspace.frontmostApplication().processIdentifier()
    result = Desktop()
    for app in workspace.runningApplications():
        if app.activationPolicy() != 0:
            continue
        pid = int(app.processIdentifier())
        w = Window(pid, pid, str(app.localizedName() or ""), minimized=bool(app.isHidden()))
        if pid == foreground:
            result.front = w
        else:
            result.background.append(w)
    return result


def _xdotool(*args):
    return subprocess.check_output(["xdotool", *args], timeout=0.4, stderr=subprocess.DEVNULL,
                                   text=True).strip()


def _linux_desktop():
    if not shutil.which("xdotool"):
        return Desktop()
    handle = int(_xdotool("getactivewindow"))
    def window(h):
        pid = int(_xdotool("getwindowpid", str(h)))
        return Window(h, pid, os.path.basename(os.readlink(f"/proc/{pid}/exe")))

    result = Desktop(window(handle))
    deadline = time.monotonic() + 0.18
    try:
        for raw in _xdotool("search", "--onlyvisible", "--name", ".+").splitlines()[:24]:
            if time.monotonic() >= deadline:
                break
            if int(raw) != handle:
                try:
                    result.background.append(window(int(raw)))
                except (OSError, ValueError, subprocess.SubprocessError):
                    continue
    except (ValueError, subprocess.SubprocessError):
        pass
    return result


def read_desktop():
    try:
        return (_windows_desktop() if sys.platform == "win32" else
                _mac_desktop() if sys.platform == "darwin" else _linux_desktop())
    except Exception:
        return Desktop()


def observe_desktop(executor, instruction, mon, local=False, keyword="", offset=0):
    desktop = read_desktop()
    # Keep background document names, chat titles and unrelated app lists private.
    visible_keys = {w.key for w in desktop.background if not w.hidden}
    if desktop.front:
        visible_keys.add(desktop.front.key)
    desktop.background = [w for w in desktop.background if not w.hidden or w.key not in visible_keys]
    desktop.background.sort(key=lambda w: (not w.mentioned(instruction), w.hidden, not w.main))
    if not local and not re.search(r"后台|运行中|哪些(窗口|应用|软件)|running apps", instruction, re.I):
        desktop.background = [w for w in desktop.background if w.mentioned(instruction)]
    desktop.background = desktop.background[:16]
    if desktop.front and desktop.front.on_monitor(mon):
        desktop.focus, desktop.controls = executor.observe_controls(
            allow_dom=not desktop.native, keyword=keyword, offset=offset, mon=mon)
    elif desktop.front is None and sys.platform.startswith("linux"):
        # xdotool may be unavailable. Playwright still checks the focused document.
        desktop.focus, desktop.controls = executor.observe_controls(keyword=keyword, offset=offset)
    return desktop


def foreground_matches(window):
    if not window:
        return True  # No native window provider available.
    try:
        if sys.platform == "win32":
            import win32gui
            import win32process
            handle = win32gui.GetForegroundWindow()
            return handle == window.handle and win32process.GetWindowThreadProcessId(handle)[1] == window.pid
        if sys.platform == "darwin":
            from AppKit import NSWorkspace
            return NSWorkspace.sharedWorkspace().frontmostApplication().processIdentifier() == window.pid
        return int(_xdotool("getactivewindow")) == window.handle
    except Exception:
        return False


def focus_window(window):
    """Restore only an enumerated, still-owned window. Never launch a process."""
    if window.hidden or not window.activatable:
        return False
    try:
        if sys.platform == "win32":
            import win32con
            import win32gui
            import win32process
            h = window.handle
            if (not win32gui.IsWindowVisible(h) or not win32gui.IsWindowEnabled(h)
                    or win32process.GetWindowThreadProcessId(h)[1] != window.pid):
                return False
            if win32gui.IsIconic(h):
                ctypes.windll.user32.ShowWindowAsync(ctypes.c_void_p(h), win32con.SW_RESTORE)
            if not foreground_matches(window):
                try:
                    win32gui.SetForegroundWindow(h)
                except win32gui.error:
                    # A queued restore can complete after a rejected activation request.
                    pass
        elif sys.platform == "darwin":
            from AppKit import NSRunningApplication, NSApplicationActivateIgnoringOtherApps
            app = NSRunningApplication.runningApplicationWithProcessIdentifier_(window.pid)
            if not app or app.localizedName() != window.app:
                return False
            app.activateWithOptions_(NSApplicationActivateIgnoringOtherApps)
        else:
            if int(_xdotool("getwindowpid", str(window.handle))) != window.pid:
                return False
            _xdotool("windowactivate", str(window.handle))
        for _ in range(6):
            if foreground_matches(window):
                return True
            time.sleep(0.04)
    except Exception:
        return False
    return False
