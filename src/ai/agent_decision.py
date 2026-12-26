"""Freefall planning queue and read-only decision protocol for LanBridge."""
import asyncio
import json
import time
from contextlib import contextmanager

from lb_freefall.decide import base as questions
from lb_freefall.decide.local import LocalDecider
from lb_freefall.decide.structured import StructuredDecider
from lb_freefall.tasks import TaskStore
from lb_freefall.types import Frame


class PlanQueue:
    """Task stores stay on the executor thread. A draft never replaces committed work."""

    def __init__(self):
        self.tasks = TaskStore()
        self.draft = None

    def preview(self, titles):
        if not titles:
            return
        if not self.draft:
            self.draft = TaskStore()
        for title in titles[len(self.draft.list()):]:
            self.draft.add(title)

    def discard(self):
        if self.draft:
            self.draft.close()
            self.draft = None

    def sync(self, workflow):
        if [t.title for t in self.tasks.list()] != workflow.plan:
            self.tasks.close()
            if self.draft and [t.title for t in self.draft.list()] == workflow.plan:
                self.tasks, self.draft = self.draft, None
            else:
                self.tasks = TaskStore()
                for title in workflow.plan:
                    self.tasks.add(title)
        self.discard()
        for task, evidence in zip(self.tasks.list(), workflow.verified):
            if task.status != "done":
                self.tasks.note_for(task.id, evidence)
                self.tasks.done(task.id)
        pending = self.tasks.list("queued")
        if pending and self.tasks.active() is None:
            self.tasks.activate(pending[0].id)

    def current(self):
        task = self.tasks.active()
        return task.title if task else ""

    def close(self):
        self.discard()
        self.tasks.close()


@contextmanager
def plan_queue(workflow):
    queue = PlanQueue()
    try:
        queue.sync(workflow)
        yield queue
    finally:
        queue.close()


ROUTES = {
    "answer": "核对已有证据，资料齐全时直接回答，禁止猜测操作成功",
    "controls": "检查本轮唯一控件和所在分组，避免反复检索相同内容",
    "visual": "从整屏重新定位目标和遮挡，目标明确时提供目标框并复核",
    "window": "核对前台、其他窗口和对话框，复用已有窗口",
    "clarify": "当前缺少关键信息，说明具体缺口，禁止盲目尝试",
}


class ReadOnlyProvider:
    """No input/command channel. Forward only the decider's two messages and image."""
    name = "lanbridge"

    def __init__(self, request):
        self.request = request

    async def stream(self, messages, *, images, **kwargs):
        system, user = messages
        yield self.request(system.content, user.content, images[0].jpeg)


def independent_decision(request, kind, context, jpeg, size):
    question = {
        "complete": questions.step_done(),
        "stale": questions.needs_replan(),
        "route": questions.Question(
            "route", "choice", "Repeated lookups have no new evidence. Choose a different feasible "
            "strategy. answer only if enough evidence, controls for a unique accessible element, "
            "visual for screenshot localization, window for focus/dialogs, clarify for missing facts.",
            list(ROUTES)),
    }[kind]
    judge = StructuredDecider(ReadOnlyProvider(request))
    frame = Frame(jpeg, *size, time.monotonic())
    answer, = asyncio.run(judge.decide([question], text=json.dumps(context, ensure_ascii=False), images=[frame]))
    return ROUTES[answer.choice] if kind == "route" else answer.probability


def high_risk(action, payload, control):
    # Never include typed text, private notes or the entire page in a button label.
    target = (control or {}).get("target") or payload.get("target") or payload.get("aim") or ""
    label = str(target)[:192]
    if not label:
        return False
    answer, = asyncio.run(LocalDecider().decide([questions.risk()], text=f"{action} {label}"))
    return answer.score >= 4
