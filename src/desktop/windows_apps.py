"""Resolve an explicitly named Windows app locally, without typing into Search."""
from __future__ import annotations

import ntpath
import os
import re
import sys
from dataclasses import dataclass

from desktop_context import app_key


@dataclass(frozen=True)
class LaunchRequest:
    app: str
    destination: str = ""


@dataclass(frozen=True)
class AppEntry:
    name: str
    exe: str
    shortcut: str = ""
    arguments: str = ""

    def matches(self, window):
        return bool(window and
                    (window.matches(app_key(self.name)) or window.matches(app_key(self.exe))))

    def candidates(self, desktop):
        """Select a unique primary window, never a hidden launcher or a disabled splash."""
        windows = [w for w in [desktop.front, *desktop.background] if self.matches(w)]
        visible = [w for w in windows if not w.hidden and w.activatable and
                   (w.minimized or not w.rect or (w.rect[2] > w.rect[0] and w.rect[3] > w.rect[1]))]
        primary = [w for w in visible if w.main]
        return primary or visible

    def launch(self):
        # Preserve working directory, packaged shortcut flags and arguments.
        os.startfile(self.shortcut or self.exe)


def parse_launch(instruction):
    """Only fast-path an affirmative, explicit launch. Other goals go to the planner."""
    text = instruction.strip().rstrip("。！!")
    if re.search(r"不要|不用|别|禁止|如何|怎么|是否|如果|不想|不能|取消|[?？]|https?://", text, re.I):
        return None
    prefix = re.match(
        r"^(?:请|帮我|给我|麻烦|你|先|\s)*(?:打开|启动|运行|操作|通过|使用|用|在|open\s+|launch\s+|start\s+)"
        r"\s*(?:一下)?\s*(?:电脑)?(?:桌面(?:上)?的?)?\s*", text, re.I)
    if not prefix:
        return None
    parts = re.split(r"\s*(?:[，,。；;]\s*)?(?:然后|之后|并且|并|再|里|中)?\s*(?:帮我|给我)?"
                     r"(?:启动|运行|打开|\band\s+(?:open|launch|start)\s+)\s*",
                     text[prefix.end():], maxsplit=1, flags=re.I)
    if len(parts) == 1 and not re.search(r"打开|启动|运行|open|launch|start", prefix.group(), re.I):
        return None
    names = [p.strip(" \t“”\"《》") for p in parts]
    if any(not re.fullmatch(r"[\w .+()（）·-]{1,60}", n)
           or re.search(r"然后|之后|回复|发送|删除|下载|安装|并且|再打开|启动|运行|打开|查看|搜索", n) for n in names):
        return None
    return LaunchRequest(*names)


def _stem(name):
    name = re.sub(r"\.lnk$", "", name, flags=re.I)
    name = re.sub(r"\s*[-–—]\s*(?:快捷方式|shortcut)$", "", name, flags=re.I)
    return re.sub(r"\.exe$", "", name.strip(), flags=re.I).casefold()


def _local_exe(path):
    return bool(re.match(r"^[a-zA-Z]:[\\/]", path) and path.lower().endswith(".exe")
                and os.path.isfile(path))


def _shortcut_files():
    from win32com.shell import shell, shellcon

    for folder, recursive in ((shellcon.CSIDL_DESKTOPDIRECTORY, False),
                              (shellcon.CSIDL_COMMON_DESKTOPDIRECTORY, False),
                              (shellcon.CSIDL_PROGRAMS, True), (shellcon.CSIDL_COMMON_PROGRAMS, True)):
        try:
            base = shell.SHGetFolderPath(0, folder, 0, 0)
        except Exception:
            continue
        if not base or base.startswith("\\\\"):
            continue
        for root, dirs, files in os.walk(base):
            if not recursive:
                dirs.clear()
            elif hasattr(os.path, "isjunction"):
                dirs[:] = [d for d in dirs if not os.path.isjunction(os.path.join(root, d))]
            for file in files:
                if file.casefold().endswith(".lnk"):
                    yield os.path.join(root, file)


def _registered_paths(name):
    import winreg

    key = "Software\\Microsoft\\Windows\\CurrentVersion\\App Paths\\" + name + ".exe"
    for hive in (winreg.HKEY_CURRENT_USER, winreg.HKEY_LOCAL_MACHINE):
        for view in (winreg.KEY_WOW64_64KEY, winreg.KEY_WOW64_32KEY):
            try:
                with winreg.OpenKey(hive, key, 0, winreg.KEY_READ | view) as item:
                    for field in ("", "ExeFile"):
                        try:
                            path, kind = winreg.QueryValueEx(item, field)
                            if kind in (winreg.REG_SZ, winreg.REG_EXPAND_SZ):
                                yield os.path.expandvars(path.rstrip("\0").strip().strip('"'))
                        except OSError:
                            pass
            except OSError:
                pass


def _candidates(name):
    import pythoncom
    from win32com.shell import shell

    pythoncom.CoInitialize()
    try:
        for link in _shortcut_files():
            if _stem(ntpath.basename(link)) != name:
                continue
            try:
                shortcut = pythoncom.CoCreateInstance(shell.CLSID_ShellLink, None,
                                                      pythoncom.CLSCTX_INPROC_SERVER, shell.IID_IShellLink)
                shortcut.QueryInterface(pythoncom.IID_IPersistFile).Load(link)
                path = shortcut.GetPath(0)[0]
                if _local_exe(path):
                    yield AppEntry(name, path, link, shortcut.GetArguments() or "")
            except (OSError, pythoncom.com_error):
                continue
    finally:
        pythoncom.CoUninitialize()
    for path in _registered_paths(name):
        if _local_exe(path):
            yield AppEntry(name, path)


def resolve_app(requested):
    """No substring match: a product edition containing a launcher name isn't that launcher."""
    if sys.platform != "win32" or not re.fullmatch(r"[\w .+()（）·-]{1,80}", requested):
        return None
    key = _stem(requested)
    if not key or key in (".", ".."):
        return None
    options = {}
    for candidate in _candidates(key):
        identity = (ntpath.normcase(ntpath.normpath(candidate.exe)), candidate.arguments)
        options.setdefault(identity, candidate)
    if len(options) > 1:
        raise ValueError(f"有多个同名的「{requested}」入口，启动目标不同，请指定具体应用")
    return next(iter(options.values()), None)


def destination_visible(destination, window, launcher):
    """Only accept a distinct foreground app. Keep its potentially private title local."""
    if not window or window.minimized or window.hidden or launcher.matches(window):
        return False
    key = app_key(destination)
    if window.matches(key):
        return True
    names = [window.product, window.host_app]
    if sys.platform == "win32":
        try:
            import win32gui
            import win32process
            if win32process.GetWindowThreadProcessId(window.handle)[1] == window.pid:
                names.append(win32gui.GetWindowText(window.handle))
        except Exception:
            pass
    # Localized short names can be prefixes of a longer product title.
    return bool(len(key) >= 2 and any(s.strip().casefold().startswith(key) for s in names))
