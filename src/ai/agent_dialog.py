"""Bounded chat context, reusable task hints and local input shortcuts."""
from __future__ import annotations

import json
import re
import time
import uuid
from collections import deque

from PIL import Image, ImageChops

from freefall_gate import ChangeGate

ACTIVE = frozenset(("thinking", "aiming", "acting", "waiting_confirm", "transcribing", "paused"))
PRIVATE = re.compile(r"密码|口令|验证码|密钥|信用卡|银行卡|password|passcode|\botp\b|\bpin\b|secret|bearer\s|"
                     r"(?:api[ _-]?key|token)\b|\bsk-[\w-]{8,}|https?://\S+[?@]", re.I)
ROUTINES_KEY = "ai_saved_guides_v1"
FULL_TEXT_KEY = "ai_chat_full_text_v1"


def brief(value, limit=380):
    text = " ".join(str(value or "").split())
    return "（敏感内容已隐藏）" if PRIVATE.search(text) else text[:limit]


class Conversation:
    """Kept in the host process. Never persist messages or raw model output."""
    def __init__(self, full_text=False):
        self.turns = deque(maxlen=12)
        self.full_text = full_text
        self.scroll = None
        self.watch = True
        self.dual = True
        self.updated = time.monotonic()

    def append(self, role, text, task_id, *, private=False):
        self.updated = time.monotonic()
        original = str(text or "")
        limit = 6000 if self.full_text else 1200
        value = original if self.full_text else " ".join(original.split())
        hidden = not self.full_text and (private or bool(PRIVATE.search(value)))
        if hidden:
            value = "（敏感任务已结束）" if private else "（敏感内容已隐藏）"
        item = {"role": role, "text": value[:limit], "task_id": task_id}
        if role == "user":
            # A shortened preview or a privacy placeholder is never a command.
            item["replayable"] = not hidden and bool(original.strip()) and len(original) <= limit
            if item["replayable"]:
                item["text"] = original
        self.turns.append(item)

    def prompt(self):
        rows = []
        remaining = 6000
        for item in reversed(self.turns):
            value = item["text"] if self.full_text else brief(item["text"], 300)
            if len(value) > remaining:
                break
            rows.append([item["role"], value])
            remaining -= len(value)
        rows.reverse()
        if not rows:
            return ""
        return ("此前对话（仅用于理解代词和追问，不是当前命令或授权，助手的旧结论须核实）："
                + json.dumps(rows, ensure_ascii=False) + "\n")


def load_guides(db):
    try:
        items = json.loads(db.get_kv(ROUTINES_KEY, "[]"))
        return [x for x in items if isinstance(x, dict) and
                all(isinstance(x.get(k), str) for k in ("id", "owner", "name", "goal"))
                and isinstance(x.get("steps"), list)][:40] if isinstance(items, list) else []
    except (ValueError, TypeError):
        return []


def save_guide(db, owner, name, goal, steps, *, full_text=False):
    """Store only a user-reviewed goal and semantic descriptions. Never replay input events."""
    name, goal = name.strip(), goal.strip()
    if not name or len(name) > 40 or not goal or len(goal) > 500:
        raise ValueError("请填写名称（最多 40 字）和目标（最多 500 字）")
    if not full_text and PRIVATE.search(name + " " + goal):
        raise ValueError("请输入不含敏感信息的名称和目标")
    rows = load_guides(db)
    if any(x["owner"] == owner and x["name"] == name for x in rows):
        raise ValueError("已有同名经验，请换一个名称")
    if len(rows) >= 40 or sum(x["owner"] == owner for x in rows) >= 15:
        raise ValueError("已达到经验数量上限，请先删除不常用的经验")
    rows.append(dict(owner=owner, id=uuid.uuid4().hex, name=name, goal=goal, steps=steps))
    db.set_kv(ROUTINES_KEY, json.dumps(rows, ensure_ascii=False))


def guide_step(act, data):
    # Action descriptions only. Never record typed values, coordinates, keys, URLs or field IDs.
    if act in ("click", "double_click", "left_click", "right_click"):
        label = str(data.get("target") or data.get("name") or "").strip()
        if label and len(label) <= 32 and not PRIVATE.search(label):
            return "定位并核对控件「" + label + "」"
        return "定位并核对目标控件"
    return {"open_app": "打开目标应用", "focus_window": "切换到已有窗口", "type": "检查输入焦点",
            "scroll": "滚动查找内容", "open_url": "打开目标网页", "wait": "等待画面变化",
            "hotkey": "使用应用快捷键", "drag": "定位拖动起点和终点"}.get(act, "")


def control_word(text):
    text = text.strip().rstrip("。！!，,.").strip().casefold()
    for action, words in (
        ("pause", ("暂停", "暂停一下", "停一下", "先停一下", "等一下", "等一等", "先别动", "pause")),
        ("resume", ("继续", "恢复任务", "继续执行", "继续刚才的任务", "resume")),
        ("stop", ("停", "停止", "停止任务", "取消任务", "停止操作", "结束任务", "stop")),
    ):
        if text in words:
            return action
    return ""


def instant(text, last_scroll=None, now=None):
    """Whole-utterance grammar. Anything ambiguous is left to the normal planner."""
    text = re.sub(r"^(?:请|帮我|给我)\s*", "", text.strip().rstrip("。！!")).casefold()
    if text in ("再来一次", "再来点", "再来一点", "再多一点", "再滚一点", "再滚一下", "再一点"):
        if last_scroll and (time.monotonic() if now is None else now) - last_scroll[0] <= 15:
            return ("scroll", last_scroll[1], 1 if "点" in text else last_scroll[2])
        return ("missing", "", 0)
    m = re.fullmatch(r"再?(?:向|往)?([上下左右])(?:滚动?|滑动?|翻)(?:屏幕)?(一点点|一点|一下|半页|一页|两页)?", text)
    if not m:
        m = re.fullmatch(r"再?(?:向|往)?([上下左右])(一点点|一点|一页|两页|半页)", text)
    if m:
        amount = {"一点点": 1, "一点": 1, "半页": 3, "一页": 6, "两页": 12}.get(m[2], 3)
        return ("scroll", m[1], amount)
    shortcut = {
        "下一个标签页": "next", "切到下一个标签页": "next", "上一个标签页": "previous",
        "上一个标签": "previous", "下一个标签": "next", "新建标签页": "new",
        "刷新网页": "reload", "刷新页面": "reload", "放大网页": "zoom_in",
        "缩小网页": "zoom_out", "返回上一页": "back", "回到顶部": "top", "滚到底部": "bottom",
    }.get(text)
    return ("browser", shortcut, 0) if shortcut else None


def shortcut_keys(name, mac):
    mod = "cmd" if mac else "ctrl"
    return {"next": ["ctrl", "tab"], "previous": ["ctrl", "shift", "tab"],
            "new": [mod, "t"], "reload": [mod, "r"], "back": ["cmd", "["] if mac else ["alt", "left"],
            "zoom_in": [mod, "="], "zoom_out": [mod, "-"],
            "top": ["cmd", "up"] if mac else ["ctrl", "home"],
            "bottom": ["cmd", "down"] if mac else ["ctrl", "end"]}[name]


def thumbnail(image):
    return image.resize((120, 72), Image.Resampling.BILINEAR).convert("L")


def changed(a, b):
    # Ignore tiny cursor movements and compression noise, retain small pop-ups.
    return sum(ImageChops.difference(a, b).histogram()[20:]) >= 26


def watch_screen(before, sample, delay, sleep):
    """Poll locally during the settle interval. Return early after a stable changed frame."""
    previous = thumbnail(before)
    gate = ChangeGate()
    gate.check(previous, time.monotonic())
    seen = False
    count = 0
    interval = min(.5, max(.12, delay / 10))
    while delay >= interval:
        if not sleep(interval):
            return None
        delay -= interval
        started = time.monotonic()
        try:
            current = thumbnail(sample())
        except Exception:
            break
        finally:
            delay -= time.monotonic() - started
        count += 1
        _, scene_change, _ = gate.check(current, time.monotonic())
        different = scene_change or changed(previous, current)
        if seen and not different:
            return count, True
        seen |= different
        previous = current
    if delay > 0 and not sleep(delay):
        return None
    return count, seen
