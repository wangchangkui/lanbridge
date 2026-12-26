"""Natural-language AI scheduled task parser and background Cron runner for LanBridge."""
from __future__ import annotations

import collections
import datetime
import json
import re
import threading
import time
import urllib.parse
import uuid
from typing import Any, Callable, Deque, Dict, List, Optional, Tuple

import chatgpt_auth
from ai_agent import _chat_text, _is_local_or_lan_url, _open_http_request, _vision_response
from cron_utils import describe_cron_zh, next_run_after, validate_cron

_ACTIVE_AGENT_STATES = {"transcribing", "thinking", "aiming", "acting", "waiting_confirm", "paused"}

_CREATE_SYSTEM_PROMPT = """你是 LanBridge 的定时任务规划助手。
用户会用自然语言描述一个需要电脑 AI 定时自动执行的任务。
请你将其解析并**只输出一个合法 JSON 对象**（不要输出 Markdown 代码块、解释或多余文字），字段如下：
{
  "title": "简短中文标题（6到18字，概括动作和对象）",
  "instruction": "交给电脑 AI 代理执行的清晰、完整中文指令（保留具体群名、应用名、网页或总结要求）",
  "cron": "标准 5 段 Cron 表达式：分 时 日 月 周（0=周日, 1=周一...6=周六）",
  "schedule_text": "简短中文周期描述，例如：每 30 分钟、每天 09:00、工作日 18:30"
}

规则：
1. 只能使用标准 5 段 Cron（不要带秒、不要带年份）。
2. "每30分钟" -> "*/30 * * * *"；"每1小时" / "每小时" -> "0 * * * *"；"每2小时" -> "0 */2 * * *"；"每天9点半" -> "30 9 * * *"；"工作日早上9点" -> "0 9 * * 1-5"。
3. 标题要简洁直观，不要包含“帮我”“定时任务”等冗余词。
4. instruction 必须完整明确，例如把“看看V2交流群聊了什么”整理为“打开微信，进入「V2交流群」，查看最近聊天记录并总结重点内容”。
5. 如果用户没有说明具体执行频率，默认按每天 09:00（"0 9 * * *"）。
6. 如果用户的描述完全不合理或与任务无关，请输出 {"error": "简短中文原因"}。"""

_MODIFY_SYSTEM_PROMPT = """你是 LanBridge 的定时任务修改助手。
你会收到一个现有定时任务的 JSON（包含 title、instruction、cron、schedule_text）以及用户的自然语言修改要求。
请按用户要求更新任务，并**只输出一个合法 JSON 对象**（不要输出 Markdown 代码块、解释或多余文字），字段如下：
{
  "title": "更新后的简短中文标题（如主题或对象变化则同步更新，否则保持原标题）",
  "instruction": "更新后的清晰中文执行指令（保留未要求修改的细节）",
  "cron": "更新后的标准 5 段 Cron 表达式（分 时 日 月 周）",
  "schedule_text": "简短中文周期描述",
  "change_summary": "一句话说明本次修改了什么，例如：已将频率从每 30 分钟调整为每 1 小时，或已将目标群改为产品交流群"
}

规则：
1. 仅使用标准 5 段 Cron。例如"调整至1小时一次" -> "0 * * * *"；"改成每天晚上9点" -> "0 21 * * *"；"工作日早上8点半" -> "30 8 * * 1-5"。
2. **只改时间时**：完整保留原 instruction 与原 title。
3. **只改内容时**（如改群名、改关注重点、补充输出要求）：完整保留原 cron 与原 schedule_text；如任务对象变了，同步更新 title。
4. **同时改时间和内容时**：更新全部涉及的字段，并在 change_summary 中一并说明。
5. 若用户要求无法理解或不是有效时间/任务修改，输出 {"error": "简短中文原因"}。"""


def _extract_json_object(raw_text: str) -> Dict[str, Any]:
    s = (raw_text or "").strip()
    if not s:
        raise ValueError("AI 未返回任何内容")
    # Strip optional <think>...</think> blocks from local reasoning models.
    s = re.sub(r"<think>[\s\S]*?</think>", "", s, flags=re.IGNORECASE).strip()
    # Strip markdown code fences if present.
    fence = re.search(r"```(?:json)?\s*([\s\S]*?)```", s, flags=re.IGNORECASE)
    if fence:
        s = fence.group(1).strip()
    try:
        obj = json.loads(s)
        if isinstance(obj, dict):
            return obj
    except json.JSONDecodeError:
        pass
    start = s.find("{")
    end = s.rfind("}")
    if start != -1 and end > start:
        obj = json.loads(s[start : end + 1])
        if isinstance(obj, dict):
            return obj
    raise ValueError("AI 返回的内容不是合法 JSON，请重试")


def _local_time_context() -> str:
    now = datetime.datetime.now().astimezone()
    weekdays = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"]
    return f"当前电脑本地时间：{now.strftime('%Y-%m-%d %H:%M')}（{weekdays[now.weekday()]}，时区 {now.tzname() or 'Local'}）"


def _call_text_model(prof: Dict[str, Any], sys_prompt: str, user_prompt: str, timeout: float = 45.0) -> str:
    import urllib.request

    proto = str(prof.get("protocol") or "openai_chat").lower()
    base_url = str(prof.get("base_url") or "").strip().rstrip("/")
    api_key = str(prof.get("api_key") or "").strip()
    model = str(prof.get("model") or "").strip()

    if proto == "openai_codex":
        account = chatgpt_auth.accounts().get(prof.get("codex_account"))
        if not account:
            raise ValueError(chatgpt_auth.LOGIN_REQUIRED)
        return chatgpt_auth.request(
            dict(prof, _read_timeout=timeout),
            sys_prompt,
            user_prompt,
            jpeg=None,
        )

    if not base_url or not model:
        raise ValueError("请先在电脑端 LanBridge「设置 → AI 远程操控模型」中配置模型")
    if not _is_local_or_lan_url(base_url) and not api_key:
        raise ValueError(f"模型「{prof.get('name') or model}」尚未填写 API Key，请在电脑端设置中补充")

    if proto == "gemini":
        url = f"{base_url}/models/{urllib.parse.quote(model)}:generateContent?key={urllib.parse.quote(api_key)}"
        body = {
            "system_instruction": {"parts": [{"text": sys_prompt}]},
            "contents": [{"role": "user", "parts": [{"text": user_prompt}]}],
            "generationConfig": {
                "temperature": 0.1,
                "maxOutputTokens": 1024,
                "responseMimeType": "application/json",
            },
        }
        headers = {"Content-Type": "application/json", "User-Agent": "LanBridge-Scheduler/1.0"}
        req = urllib.request.Request(url, data=json.dumps(body).encode("utf-8"), headers=headers, method="POST")
        raw = _open_http_request(req, timeout=timeout)
        resp = _vision_response(raw)
        candidate = (resp.get("candidates") or [{}])[0]
        parts = (candidate.get("content") or {}).get("parts") or []
        return "\n".join(str(p["text"]) for p in parts if p.get("text") and not p.get("thought")).strip()

    if proto == "anthropic":
        url = f"{base_url}/messages"
        headers = {
            "Content-Type": "application/json",
            "anthropic-version": "2023-06-01",
            "User-Agent": "LanBridge-Scheduler/1.0",
        }
        if api_key:
            headers["x-api-key"] = api_key
        body = {
            "model": model,
            "max_tokens": 1024,
            "temperature": 0.1,
            "system": sys_prompt,
            "messages": [{"role": "user", "content": user_prompt}],
        }
        req = urllib.request.Request(url, data=json.dumps(body).encode("utf-8"), headers=headers, method="POST")
        raw = _open_http_request(req, timeout=timeout)
        resp = _vision_response(raw)
        blocks = resp.get("content") or []
        return "\n".join(str(b.get("text") or "") for b in blocks if b.get("type") == "text").strip()

    # OpenAI Chat Completions compatible (including local Ollama / vLLM / Strata / DeepSeek)
    url = f"{base_url}/chat/completions"
    headers = {"Content-Type": "application/json", "User-Agent": "LanBridge-Scheduler/1.0"}
    if api_key:
        headers["Authorization"] = f"Bearer {api_key}"
    body: Dict[str, Any] = {
        "model": model,
        "temperature": 0.1,
        "max_tokens": 1024,
        "messages": [
            {"role": "system", "content": sys_prompt},
            {"role": "user", "content": user_prompt},
        ],
    }
    if _is_local_or_lan_url(base_url):
        body["chat_template_kwargs"] = {"enable_thinking": False}
    host = urllib.parse.urlsplit(url).hostname
    if host == "api.deepseek.com":
        body["response_format"] = {"type": "json_object"}
        body["thinking"] = {"type": "disabled"}
    req = urllib.request.Request(url, data=json.dumps(body).encode("utf-8"), headers=headers, method="POST")
    raw = _open_http_request(req, timeout=timeout)
    return _chat_text(raw)


def _normalize_parsed_task(obj: Dict[str, Any], *, fallback_title: str = "", fallback_instruction: str = "") -> Dict[str, str]:
    if obj.get("error"):
        raise ValueError(str(obj["error"]).strip()[:200])
    cron_raw = str(obj.get("cron") or obj.get("cron_expr") or "").strip()
    cron_expr = validate_cron(cron_raw)
    # Prefer our canonical Chinese description when we understand the expression,
    # otherwise fall back to the AI's short text.
    canonical_desc = describe_cron_zh(cron_expr)
    ai_desc = str(obj.get("schedule_text") or "").strip()[:60]
    schedule_text = ai_desc if (canonical_desc.startswith("Cron ") and ai_desc) else canonical_desc

    title = str(obj.get("title") or fallback_title).strip()[:40]
    instruction = str(obj.get("instruction") or fallback_instruction).strip()[:2000]
    if not title:
        title = instruction[:18] + ("…" if len(instruction) > 18 else "")
    if not instruction:
        raise ValueError("AI 未生成有效的执行指令，请补充描述后重试")
    change_summary = str(obj.get("change_summary") or "").strip()[:160]
    return {
        "title": title,
        "instruction": instruction,
        "cron_expr": cron_expr,
        "schedule_text": schedule_text,
        "change_summary": change_summary,
    }


class AiTaskScheduler:
    """Manages natural-language scheduled AI tasks and executes due tasks on the host PC."""

    def __init__(
        self,
        db,
        ai_mgr,
        bus=None,
        *,
        text_llm_fn: Optional[Callable[[Dict[str, Any], str, str], str]] = None,
        clock_fn: Optional[Callable[[], float]] = None,
    ):
        self.db = db
        self.ai_mgr = ai_mgr
        self.bus = bus
        self._text_llm_fn = text_llm_fn or _call_text_model
        self._clock = clock_fn or time.time
        self._lock = threading.RLock()
        self._stop_evt = threading.Event()
        self._thread: Optional[threading.Thread] = None
        self._pending_queue: Deque[Tuple[str, str]] = collections.deque()  # (schedule_id, trigger)
        self._queued_ids = set()
        self._active_schedule_id: str = ""
        self._active_task_id: str = ""
        self._active_run_id: Optional[int] = None

    # ---------------- Lifecycle ----------------

    def start(self) -> None:
        with self._lock:
            if self._thread is not None and self._thread.is_alive():
                return
            self._reconcile_next_runs()
            self._stop_evt.clear()
            self._thread = threading.Thread(
                target=self._loop,
                name="LanBridge-AiScheduler",
                daemon=True,
            )
            self._thread.start()

    def stop(self) -> None:
        self._stop_evt.set()
        t = self._thread
        if t is not None and t.is_alive():
            t.join(timeout=2.0)

    def _reconcile_next_runs(self) -> None:
        """Ensure enabled schedules always have a future next_run_at (avoid burst replays after downtime)."""
        now = self._clock()
        for item in self.db.list_ai_schedules():
            if item.get("last_status") == "running":
                self.db.update_ai_schedule(item["id"], last_status="stopped", last_error="服务重启，上次定时任务未完成")
            if not item.get("enabled"):
                continue
            nxt = item.get("next_run_at")
            if nxt is None or nxt <= now:
                try:
                    computed = next_run_after(item["cron_expr"], now)
                    self.db.update_ai_schedule(item["id"], next_run_at=computed)
                except ValueError:
                    self.db.update_ai_schedule(item["id"], enabled=False, next_run_at=None, last_error="Cron 表达式无效，已暂停")

    def _broadcast(self) -> None:
        if self.bus is not None:
            try:
                self.bus.publish("ai_schedules_updated", {"ts": self._clock()})
            except Exception:
                pass

    # ---------------- Public Query Helpers ----------------

    def list_tasks(self) -> List[Dict[str, Any]]:
        rows = self.db.list_ai_schedules()
        with self._lock:
            active_id = self._active_schedule_id
            queued = set(self._queued_ids)
        for r in rows:
            r["is_running"] = r["id"] == active_id
            r["is_queued"] = r["id"] in queued and r["id"] != active_id
        return rows

    def get_runs(self, schedule_id: str, limit: int = 10) -> List[Dict[str, Any]]:
        return self.db.list_ai_schedule_runs(schedule_id, limit=limit)

    # ---------------- Natural-Language Create & Modify ----------------

    def create_from_nl(self, prompt: str, monitor_id: int = 0) -> Dict[str, Any]:
        clean = (prompt or "").strip()
        if not clean:
            raise ValueError("请先输入你的定时任务需求")
        if len(clean) > 2000:
            raise ValueError("请将任务描述控制在 2000 字以内")

        prof = self.ai_mgr.get_active_profile()
        user_msg = f"{_local_time_context()}\n\n用户需求：{clean}"
        raw = self._text_llm_fn(prof, _CREATE_SYSTEM_PROMPT, user_msg)
        parsed = _normalize_parsed_task(_extract_json_object(raw))
        now = self._clock()
        nxt = next_run_after(parsed["cron_expr"], now)
        schedule_id = f"sch_{uuid.uuid4().hex[:10]}"
        item = self.db.create_ai_schedule(
            schedule_id=schedule_id,
            title=parsed["title"],
            instruction=parsed["instruction"],
            raw_prompt=clean,
            cron_expr=parsed["cron_expr"],
            schedule_text=parsed["schedule_text"],
            next_run_at=nxt,
            enabled=True,
            monitor_id=int(monitor_id or 0),
        )
        self._broadcast()
        return item

    def modify_from_nl(self, schedule_id: str, change_request: str) -> Tuple[Dict[str, Any], str]:
        existing = self.db.get_ai_schedule(schedule_id)
        if not existing:
            raise KeyError("定时任务不存在")
        clean = (change_request or "").strip()
        if not clean:
            raise ValueError("请输入想调整的时间或任务内容")
        if len(clean) > 1000:
            raise ValueError("修改说明请控制在 1000 字以内")

        prof = self.ai_mgr.get_active_profile()
        current_json = json.dumps(
            {
                "title": existing["title"],
                "instruction": existing["instruction"],
                "cron": existing["cron_expr"],
                "schedule_text": existing["schedule_text"],
            },
            ensure_ascii=False,
        )
        user_msg = (
            f"{_local_time_context()}\n\n"
            f"当前任务：\n{current_json}\n\n"
            f"用户的修改要求：{clean}"
        )
        raw = self._text_llm_fn(prof, _MODIFY_SYSTEM_PROMPT, user_msg)
        parsed = _normalize_parsed_task(
            _extract_json_object(raw),
            fallback_title=existing["title"],
            fallback_instruction=existing["instruction"],
        )
        now = self._clock()
        nxt = next_run_after(parsed["cron_expr"], now) if existing["enabled"] else None
        updated = self.db.update_ai_schedule(
            schedule_id,
            title=parsed["title"],
            instruction=parsed["instruction"],
            cron_expr=parsed["cron_expr"],
            schedule_text=parsed["schedule_text"],
            next_run_at=nxt,
        )
        summary = parsed["change_summary"] or f"已调整为「{parsed['schedule_text']}」"
        self._broadcast()
        return updated, summary

    def update_manual(
        self,
        schedule_id: str,
        *,
        title: str,
        instruction: str,
        cron_expr: str,
    ) -> Dict[str, Any]:
        existing = self.db.get_ai_schedule(schedule_id)
        if not existing:
            raise KeyError("定时任务不存在")
        clean_title = (title or "").strip()[:40]
        clean_inst = (instruction or "").strip()[:2000]
        if not clean_title:
            raise ValueError("请输入任务标题")
        if not clean_inst:
            raise ValueError("请输入任务执行内容")
        norm_cron = validate_cron(cron_expr)
        schedule_text = describe_cron_zh(norm_cron)
        now = self._clock()
        nxt = next_run_after(norm_cron, now) if existing["enabled"] else None
        updated = self.db.update_ai_schedule(
            schedule_id,
            title=clean_title,
            instruction=clean_inst,
            cron_expr=norm_cron,
            schedule_text=schedule_text,
            next_run_at=nxt,
        )
        self._broadcast()
        return updated

    def set_enabled(self, schedule_id: str, enabled: bool) -> Dict[str, Any]:
        existing = self.db.get_ai_schedule(schedule_id)
        if not existing:
            raise KeyError("定时任务不存在")
        now = self._clock()
        nxt = next_run_after(existing["cron_expr"], now) if enabled else None
        updated = self.db.update_ai_schedule(schedule_id, enabled=bool(enabled), next_run_at=nxt)
        self._broadcast()
        return updated

    def delete_task(self, schedule_id: str) -> bool:
        with self._lock:
            if schedule_id in self._queued_ids:
                self._queued_ids.discard(schedule_id)
                self._pending_queue = collections.deque(
                    (sid, trg) for (sid, trg) in self._pending_queue if sid != schedule_id
                )
        ok = self.db.delete_ai_schedule(schedule_id)
        if ok:
            self._broadcast()
        return ok

    def run_now(self, schedule_id: str) -> Dict[str, Any]:
        item = self.db.get_ai_schedule(schedule_id)
        if not item:
            raise KeyError("定时任务不存在")
        with self._lock:
            if self._active_schedule_id == schedule_id:
                raise RuntimeError("该定时任务正在执行中")
            if schedule_id not in self._queued_ids:
                self._pending_queue.appendleft((schedule_id, "manual"))
                self._queued_ids.add(schedule_id)
        self._broadcast()
        return item

    # ---------------- Scheduler Loop & Execution ----------------

    def _is_agent_busy(self) -> bool:
        try:
            snap = self.ai_mgr.get_status()
            return str(snap.get("state") or "idle") in _ACTIVE_AGENT_STATES
        except Exception:
            return False

    def _enqueue_due_tasks(self) -> None:
        now = self._clock()
        for item in self.db.list_ai_schedules():
            if not item.get("enabled"):
                continue
            nxt = item.get("next_run_at")
            if nxt is None or nxt > now:
                continue
            sid = item["id"]
            # Always advance next_run_at immediately so a long task never double-triggers.
            try:
                following = next_run_after(item["cron_expr"], now)
                self.db.update_ai_schedule(sid, next_run_at=following)
            except ValueError:
                self.db.update_ai_schedule(sid, enabled=False, next_run_at=None, last_error="Cron 表达式无效")
                continue
            with self._lock:
                if sid != self._active_schedule_id and sid not in self._queued_ids:
                    self._pending_queue.append((sid, "cron"))
                    self._queued_ids.add(sid)
            self._broadcast()

    def _poll_active_run(self) -> None:
        with self._lock:
            sid = self._active_schedule_id
            tid = self._active_task_id
            rid = self._active_run_id
        if not sid or not tid:
            return
        snap = self.ai_mgr.get_status()
        st = str(snap.get("state") or "idle")
        snap_tid = str(snap.get("task_id") or "")
        # If another task replaced it or it reached a terminal state, finalize.
        if snap_tid != tid or st not in _ACTIVE_AGENT_STATES:
            now = self._clock()
            if snap_tid != tid:
                status, summary, err = "stopped", "", "任务已被新操作替代"
            elif st == "completed":
                status = "completed"
                summary = str(snap.get("summary") or snap.get("thought") or "执行完成").strip()[:1000]
                err = ""
            elif st == "error":
                status = "error"
                summary = str(snap.get("summary") or "").strip()[:500]
                err = str(snap.get("error") or "执行失败").strip()[:500]
            else:
                status = "stopped"
                summary = str(snap.get("summary") or "").strip()[:500]
                err = str(snap.get("error") or "任务已停止").strip()[:500]

            if rid is not None:
                self.db.update_ai_schedule_run(rid, status=status, summary=summary, error=err, finished_at=now)
            item = self.db.get_ai_schedule(sid)
            if item:
                self.db.update_ai_schedule(
                    sid,
                    last_status=status,
                    last_summary=summary or item.get("last_summary", ""),
                    last_error=err,
                    last_run_at=now,
                )
            with self._lock:
                self._active_schedule_id = ""
                self._active_task_id = ""
                self._active_run_id = None
            self._broadcast()

    def _try_dispatch_next(self) -> None:
        with self._lock:
            if self._active_schedule_id or not self._pending_queue:
                return
        if not self.db.get_settings().get("remote_control_enabled", True):
            return
        if self._is_agent_busy():
            return
        with self._lock:
            if not self._pending_queue:
                return
            sid, trigger = self._pending_queue.popleft()
            self._queued_ids.discard(sid)
        item = self.db.get_ai_schedule(sid)
        if not item:
            self._broadcast()
            return
        if trigger == "cron" and not item.get("enabled"):
            self._broadcast()
            return

        now = self._clock()
        try:
            snap = self.ai_mgr.start_task(
                item["instruction"],
                int(item.get("monitor_id") or 0),
                session=f"sched_{sid}",
            )
            task_id = str(snap.get("task_id") or "")
            run = self.db.add_ai_schedule_run(
                schedule_id=sid,
                task_id=task_id,
                trigger=trigger,
                status="running",
                started_at=now,
            )
            self.db.update_ai_schedule(
                sid,
                last_status="running",
                last_error="",
                last_run_at=now,
                run_count=int(item.get("run_count") or 0) + 1,
            )
            with self._lock:
                self._active_schedule_id = sid
                self._active_task_id = task_id
                self._active_run_id = run["id"]
        except Exception as exc:
            err_msg = str(exc)[:400]
            self.db.add_ai_schedule_run(
                schedule_id=sid,
                task_id="",
                trigger=trigger,
                status="error",
                error=err_msg,
                started_at=now,
                finished_at=now,
            )
            self.db.update_ai_schedule(
                sid,
                last_status="error",
                last_error=err_msg,
                last_run_at=now,
            )
        self._broadcast()

    def tick(self) -> None:
        """Single scheduler step (also callable directly from unit tests)."""
        self._poll_active_run()
        self._enqueue_due_tasks()
        self._try_dispatch_next()

    def _loop(self) -> None:
        while not self._stop_evt.is_set():
            try:
                self.tick()
            except Exception:
                pass
            self._stop_evt.wait(1.0)
