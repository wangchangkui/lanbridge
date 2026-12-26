"""Deterministic WeChat messaging: search contact -> open chat -> paste -> Enter, verified by OCR.

Vision models are unreliable on WeChat 4.x (Qt, almost no accessibility tree). The keyboard
route is stable across versions: Ctrl/Cmd+F focuses the global search, Enter opens the
highlighted contact and Enter sends in the default configuration.
"""
from __future__ import annotations

import ctypes
import os
import re
import subprocess
import sys
import time
from dataclasses import dataclass
from typing import Callable, List, Optional, Tuple

from screen_marks import Mark, detect_marks, find_mark

# Result sections in the WeChat global-search dropdown that open a real chat.
_CHAT_SECTIONS = ("联系人", "群聊", "功能", "最常使用", "最近使用", "好友", "Contacts", "Group Chats", "Top Hits")
_OTHER_SECTIONS = ("搜索网络结果", "搜一搜", "聊天记录", "公众号", "小程序", "文件", "收藏", "网络结果",
                   "Search Online", "Chat History")


def _norm(text: str) -> str:
    return re.sub(r"[\s\(\)（）\[\]【】]", "", text or "").casefold()


def similar(a: str, b: str) -> float:
    """OCR-tolerant similarity (Windows OCR often swaps one CJK glyph)."""
    from difflib import SequenceMatcher
    na, nb = _norm(a), _norm(b)
    if not na or not nb:
        return 0.0
    if na == nb:
        return 1.0
    return SequenceMatcher(None, na, nb).ratio()


def pick_search_result(marks: List[Mark], name: str, below: float) -> Optional[Mark]:
    """Choose the contact / group entry, never a "搜索网络结果" suggestion."""
    items = sorted((m for m in marks if m.box[1] > below), key=lambda m: (m.box[1], m.box[0]))
    section = ""
    loose = []
    for m in items:
        header = next((h for h in _CHAT_SECTIONS + _OTHER_SECTIONS if similar(m.text, h) >= 0.8), None)
        if header:
            section = header
            continue
        if similar(m.text, name) < 0.6:
            continue
        if section in _CHAT_SECTIONS:
            return m
        if section not in _OTHER_SECTIONS:
            loose.append(m)
    # Headers unreadable: chat entries are indented by their avatar, web suggestions by a small icon.
    if len(loose) >= 2:
        lefts = sorted(m.box[0] for m in loose)
        best = max(loose, key=lambda m: m.box[0])
        if best.box[0] - lefts[0] >= 8:
            return best
        return None
    return loose[0] if loose and similar(loose[0].text, name) >= 0.85 else None

_QUOTES = "\"'“”‘’「」『』《》"
_SEP = r"[，,：:\s]*"
_NAME = r"\s*(?P<to>[^，,：:\s\"“”「」]{1,24}?)\s*"
_NAME_GREEDY = r"\s*(?P<to>[^，,：:\s\"“”「」]{1,24})"
_SEND = r"(?:发(?:送)?(?:一?(?:条|句|个))?(?:微信)?(?:消息|信息|微信)?|说|讲|回复)"
_BODY = _SEP + r"(?:(?:说|内容(?:是|为)?|消息(?:是|为)?)" + _SEP + r")?(?P<msg>.+)"

_PATTERNS = [
    re.compile(r"(?:用|在|打开|通过)?\s*(?:微信|wechat)(?:上|里|中)?" + _SEP + r"(?:给|向|跟|和|对)" + _NAME + _SEND + _BODY,
               re.I | re.S),
    re.compile(r"(?:给|向|跟|和|对)" + _NAME + r"发(?:送)?(?:一?(?:条|句|个))?(?:微信)(?:消息|信息)?" + _BODY, re.I | re.S),
    re.compile(r"(?:给|向|跟|和|对)" + _NAME + r"(?:在|用)?(?:微信|wechat)(?:上|里)?" + _SEND + _BODY, re.I | re.S),
    re.compile(r"发(?:送)?(?:一?条)?(?:微信|wechat)(?:消息|信息)?(?:给|到)" + _NAME_GREEDY + r"[，,：:\s]+"
               + r"(?:(?:说|内容(?:是|为)?|消息(?:是|为)?)" + _SEP + r")?(?P<msg>.+)", re.I | re.S),
]


@dataclass
class WeChatRequest:
    to: str
    message: str


def parse_wechat_send(instruction: str) -> Optional[WeChatRequest]:
    text = (instruction or "").strip()
    if not re.search(r"微信|wechat|weixin", text, re.I):
        return None
    for pattern in _PATTERNS:
        m = pattern.search(text)
        if not m:
            continue
        to = m.group("to").strip(_QUOTES + " ")
        msg = m.group("msg").strip().strip(_QUOTES).strip()
        msg = re.sub(r"[。.]\s*$", "", msg) if len(msg) > 1 else msg
        # Indirect speech: "问他明天几点开会" -> "明天几点开会？", "告诉她我晚点到" -> "我晚点到".
        indirect = re.match(r"^(问(?:一下|问)?|告诉|通知|提醒|跟|对|让)(?:他|她|它|TA|ta|对方)(?:说)?[，,：:\s]*(.+)$", msg)
        if indirect and indirect.group(2):
            msg = indirect.group(2).strip()
            if indirect.group(1).startswith("问") and not re.search(r"[?？吗呢]$", msg):
                msg += "？"
        if to in ("我", "他", "她", "它", "TA", "ta") or not msg or len(to) > 24:
            continue
        return WeChatRequest(to, msg)
    return None


# ---------------------------------------------------------------- window helpers (Windows)

def _proc_image_path(pid: int) -> str:
    import win32api

    proc = win32api.OpenProcess(0x1000, False, int(pid))  # PROCESS_QUERY_LIMITED_INFORMATION
    try:
        buf = ctypes.create_unicode_buffer(32768)
        size = ctypes.c_ulong(len(buf))
        ok = ctypes.windll.kernel32.QueryFullProcessImageNameW(
            ctypes.c_void_p(int(proc)), 0, buf, ctypes.byref(size)
        )
        return buf.value if ok else ""
    finally:
        proc.Close()


def _wechat_windows():
    import win32gui
    import win32process

    found = []
    proc_names = {}

    def visit(hwnd, _):
        try:
            pid = win32process.GetWindowThreadProcessId(hwnd)[1]
            if pid not in proc_names:
                try:
                    proc_names[pid] = os.path.basename(_proc_image_path(pid)).lower()
                except Exception:
                    proc_names[pid] = ""
            if proc_names[pid] not in ("weixin.exe", "wechat.exe"):
                return
            if win32gui.GetWindow(hwnd, 4):  # GW_OWNER
                return
            title = win32gui.GetWindowText(hwnd)
            l, t, r, b = win32gui.GetWindowRect(hwnd)
            found.append((hwnd, title, (l, t, r, b), bool(win32gui.IsWindowVisible(hwnd)),
                          bool(win32gui.IsIconic(hwnd)), pid))
        except Exception:
            return

    win32gui.EnumWindows(visit, None)
    main = [w for w in found if w[1] in ("微信", "Weixin", "WeChat")]
    return main or [w for w in found if w[3] and (w[2][2] - w[2][0]) > 500]


def _exe_path():
    try:
        import win32process
        for pid in win32process.EnumProcesses():
            if not pid:
                continue
            try:
                path = _proc_image_path(pid)
            except Exception:
                continue
            if os.path.basename(path).lower() in ("weixin.exe", "wechat.exe") and os.path.isfile(path):
                return path
    except Exception:
        pass
    return ""


def _force_foreground(hwnd):
    import win32con
    import win32gui

    user32 = ctypes.windll.user32
    if win32gui.IsIconic(hwnd) or not win32gui.IsWindowVisible(hwnd):
        user32.ShowWindow(ctypes.c_void_p(hwnd), win32con.SW_RESTORE)
    # A synthetic Alt tap lifts the foreground lock for this process.
    user32.keybd_event(0x12, 0, 0, 0)
    user32.keybd_event(0x12, 0, 2, 0)
    try:
        win32gui.SetForegroundWindow(hwnd)
    except Exception:
        pass
    fg = win32gui.GetForegroundWindow()
    if fg == hwnd:
        return True
    try:
        import win32process
        return win32process.GetWindowThreadProcessId(fg)[1] == win32process.GetWindowThreadProcessId(hwnd)[1]
    except Exception:
        return False


class WeChatSender:
    def __init__(self, injector, monitors: Callable[[], list], capture: Callable, sleep: Callable[[float], bool],
                 log: Callable[[str], None]):
        self.injector = injector
        self.monitors = monitors
        self.capture = capture
        self.sleep = sleep
        self.log = log
        self.mac = sys.platform == "darwin"
        self.debug_dir = os.environ.get("LANBRIDGE_WECHAT_DEBUG", "")

    # ---- environment
    def _activate(self):
        """Return the WeChat window rect in global pixels (None on macOS = whole monitor)."""
        if self.mac:
            subprocess.call(["open", "-a", "WeChat"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=5)
            self.sleep(1.2)
            return None
        wins = _wechat_windows()
        if not wins or not any(w[3] and not w[4] for w in wins):
            path = _exe_path()
            if not path:
                from windows_apps import resolve_app
                entry = resolve_app("微信")
                if not entry:
                    raise RuntimeError("没有找到已安装的微信，请先打开并登录微信")
                entry.launch()
            else:
                # Starting the running executable again asks WeChat to show its main window.
                subprocess.Popen([path], cwd=os.path.dirname(path))
            for _ in range(30):
                if not self.sleep(0.3):
                    return None
                wins = _wechat_windows()
                if any(w[3] for w in wins):
                    break
        visible = [w for w in wins if w[3]]
        if not visible:
            raise RuntimeError("微信窗口未出现，可能尚未登录，请在电脑上确认微信已登录")
        hwnd = max(visible, key=lambda w: (w[2][2] - w[2][0]) * (w[2][3] - w[2][1]))[0]
        ok = False
        for _ in range(3):
            ok = _force_foreground(hwnd)
            if ok:
                break
            self.sleep(0.25)
        if not ok:
            raise RuntimeError("无法把微信切到前台（如果微信以管理员身份运行，请以管理员身份重启 LanBridge）")
        self.sleep(0.35)
        import win32gui
        return win32gui.GetWindowRect(hwnd)

    def _monitor_for(self, rect):
        mons = self.monitors()
        if not rect:
            return mons[0]
        cx, cy = (rect[0] + rect[2]) / 2, (rect[1] + rect[3]) / 2
        for m in mons:
            if m["x"] <= cx < m["x"] + m["w"] and m["y"] <= cy < m["y"] + m["h"]:
                return m
        return mons[0]

    def _read(self, mon, rect) -> Tuple[List[Mark], Tuple[int, int, int, int], float]:
        """OCR the WeChat window. Returns window-local marks, the crop box and the capture scale."""
        shot = self.capture(mon, max_width=mon["w"])
        sx = shot.width / float(mon["w"])
        if rect:
            l = max(0, int((rect[0] - mon["x"]) * sx))
            t = max(0, int((rect[1] - mon["y"]) * sx))
            r = min(shot.width, int((rect[2] - mon["x"]) * sx))
            b = min(shot.height, int((rect[3] - mon["y"]) * sx))
        else:
            l, t, r, b = 0, 0, shot.width, shot.height
        crop = shot.crop((l, t, r, b))
        if self.debug_dir:
            crop.save(os.path.join(self.debug_dir, f"wechat_{int(time.time() * 1000)}.png"))
        return detect_marks(crop, limit=260, upscale=2.0), (l, t, r, b), sx

    def _click_local(self, mon, box, sx, x, y):
        nx = (box[0] + x) / (mon["w"] * sx)
        ny = (box[1] + y) / (mon["h"] * sx)
        self.injector.inject_mouse(mon, {"a": "move", "x": nx, "y": ny, "b": "left"})
        self.sleep(0.08)
        self.injector.inject_mouse(mon, {"a": "click", "x": nx, "y": ny, "b": "left"})

    def _key(self, *keys):
        mod = "cmd" if self.mac else "ctrl"
        self.injector.inject_combo([mod if k == "mod" else k for k in keys])

    def _paste(self, text):
        self.injector.inject_text(text, via_clipboard_paste=True)

    # ---- flow
    def send(self, to: str, message: str) -> Tuple[bool, str]:
        rect = self._activate()
        mon = self._monitor_for(rect)
        self.log("微信已在前台，正在搜索联系人")

        self._key("mod", "f")
        self.sleep(0.45)
        self._key("mod", "a")
        self._paste(to)
        if not self.sleep(1.4):
            return False, "已停止"

        marks, box, sx = self._read(mon, rect)
        width, height = box[2] - box[0], box[3] - box[1]
        # The typed query itself is the topmost text matching the name (inside the search box).
        typed = sorted((m for m in marks if m.box[1] < height * 0.12 and similar(m.text, to) >= 0.6),
                       key=lambda m: m.box[1])
        query = typed[0] if typed else None
        top_limit = (query.box[3] if query else height * 0.06) + 2
        # Click the contact / group entry. Enter would open the highlighted web-search suggestion.
        target = pick_search_result([m for m in marks if m.center[0] < width * 0.5], to, top_limit)
        if not target:
            self._key("escape")
            return False, f"微信搜索里没有找到联系人或群聊「{to}」，未发送任何内容"
        self._click_local(mon, box, sx, *target.center)
        self.log(f"在搜索结果中点击「{target.text}」")
        if not self.sleep(1.0):
            return False, "已停止"

        marks, box, sx = self._read(mon, rect)
        width, height = box[2] - box[0], box[3] - box[1]

        def in_search_box(m):
            return bool(query) and not (m.box[0] > query.box[2] or m.box[2] < query.box[0])

        title = [m for m in marks if m.box[1] < height * 0.1 and not in_search_box(m)
                 and (similar(m.text, to) >= 0.6 or _norm(to) in _norm(m.text))]
        if not title:
            self._key("escape")
            return False, f"打开的会话标题不是「{to}」，为避免发错人未发送任何内容"
        self.log(f"已打开与「{to}」的会话")

        # Focus the input box: a fixed-height strip at the bottom of the chat pane.
        send_btn = find_mark(marks, "发送")
        input_y = (send_btn.box[1] - 30 * sx) if send_btn and send_btn.box[1] > height * 0.7 \
            else height - max(60 * sx, height * 0.06)
        self._click_local(mon, box, sx, max(title[0].box[0] + 40 * sx, width * 0.55), input_y)
        self.sleep(0.25)
        self._paste(message)
        self.sleep(0.25)
        self._key("enter")
        if not self.sleep(1.0):
            return False, "已停止"

        marks, box, sx = self._read(mon, rect)
        probe = re.sub(r"\s+", "", message)[:12]
        lower = [m for m in marks if m.center[0] > width * 0.28]
        sent = any(probe[: max(2, min(6, len(probe)))].casefold() in re.sub(r"\s+", "", m.text).casefold()
                   for m in lower) if probe else True
        if sent:
            return True, f"已在微信发送给「{to}」：{message[:60]}"
        return True, f"已向「{to}」发送消息（未能从画面文字识别确认，请在手机端画面核对）"
