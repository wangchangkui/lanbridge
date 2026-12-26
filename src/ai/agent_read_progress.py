"""Bound repeated read-only requests by results, independently from input retries."""
from __future__ import annotations

import time
from collections import Counter

from control_tree import norm
from freefall_gate import ChangeGate


class ReadProgress:
    """One observation chain. Keep identities of evidence, never screenshots or model replies."""

    def __init__(self):
        self.gate = ChangeGate()
        self.last_window = None
        self.last_size = None
        self.seen = set()
        self.reset()

    def reset(self):
        self.seen.clear()
        self.stalled = 0
        self.feedback = self.reason = self.hint = ""
        self.pending = None
        self.allow_refresh = True
        self.last_query = None
        self.strategy = ""

    def observe(self, desktop, image):
        # A heartbeat is a fresh sample, not evidence of progress. Let a visual
        # change buy one fresh look, not unlimited retries on animated pages.
        window = desktop.front and desktop.front.identity
        if window != self.last_window or image.size != self.last_size:
            pending, strategy = self.pending, self.strategy
            self.reset()
            self.pending, self.strategy = pending, strategy
            self.last_window, self.last_size = window, image.size
        _, changed, _ = self.gate.check(image, time.monotonic())
        if changed and self.stalled and self.allow_refresh:
            self.allow_refresh = False
            self.stalled -= 1
        if self.pending is None:
            return ""
        self.pending = None
        # Ignore rotating snapshot IDs, control order and coordinate jitter.
        counts = Counter(tuple(norm(c.get(k)) for k in
                               ("role", "target", "scope", "automation_id")) +
                         (str(c.get("checked")), bool(c.get("disabled"))) for c in desktop.controls)
        keys = {("control", item, i) for item, count in counts.items() for i in range(count)}
        count = len(desktop.controls)
        self.hint = ("核对名称、所属行和状态，只有匹配才用本轮 ref。"
                     if count else "这次筛选为空。可见目标用 aim 和 bbox_2d 定位，目标不可见时先核对窗口或滚动查找。")
        if count == 1:
            self.hint += "筛选时仅一项，编号以最新快照为准。"
        return self._record(keys, f"{self.strategy or '查控件'}返回 {count} 项", "没有新控件")

    def search(self, payload):
        keyword = str(payload.get("keyword") or "")[:72].strip()
        role = norm(payload.get("role"))
        if role not in ("checkbox", "radio", "button", "textbox", "link", "menuitem", "tab"):
            role = ""
        offset = payload.get("offset")
        offset = min(12000, max(0, offset)) if type(offset) is int else 0
        # Name first when both are provided. On an empty result try a role
        # lookup once, including controls without an accessible name.
        query = norm(keyword), role, offset
        repeating = self.last_query == query
        self.last_query = query
        self.strategy = "查控件"
        if repeating and self.stalled >= 2 and (keyword or role or offset):
            # Refresh the default page so a failed narrow filter cannot hide other routes.
            self.strategy = "已取消重复筛选，当前控件列表"
            keyword, offset = "", 0
        elif role and (not keyword or (repeating and self.stalled) or
                       (role == "checkbox" and keyword in ("全选", "全选框"))):
            keyword = role
            self.strategy = "按控件类型查找"
        self.pending = (keyword, offset)
        return self.pending

    def inspect(self, reading):
        value = norm(reading)
        if value in ("未确认", "无法确认", "看不清", "不确定", "unknown", "无法识别"):
            value = ""
        self.hint = "参考已有读数，改用控件查找或换到尚未查看的区域。"
        return self._record({("reading", value)} if value else set(), "局部阅读", "没有新读数")

    def recall(self, selected):
        self.hint = "已查回的步骤在本次任务记录中。根据最新画面核实，禁止重放历史动作。"
        return self._record({("step", n) for n in selected}, "历史查询", "没有新记录")

    def _record(self, keys, label, reason):
        new = keys - self.seen
        self.seen.update(keys)
        if new:
            self.stalled = 0
            self.allow_refresh = True
            self.reason = ""
            self.feedback = f"{label} · 新增 {len(new)} 项资料"
        else:
            self.stalled += 1
            self.reason = reason
            self.feedback = f"{label} · {reason}（连续 {self.stalled} 次）"
        return self.feedback

    def prompt(self):
        if not self.feedback:
            return ""
        text = "上次只读结果：" + self.feedback + "。" + self.hint
        if self.stalled >= 2:
            text += ("连续查询没有新证据，请换方法。禁止重复相同查询。重新核对整屏和已知结果，"
                     "资料已够则直接回答；需操作则用可核实的新方法，目标不明时说明具体缺口，勿猜测或强行点击。")
        return text + "\n"

    @property
    def pause_reason(self):
        if self.stalled < 5:
            return ""
        return f"连续查询没有新证据（{self.reason}），已暂停。请补充目标位置、切换到目标窗口或调整画面后继续"
