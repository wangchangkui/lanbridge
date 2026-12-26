"""One guarded streaming planning turn. No user input can be dispatched here."""
import http.client
import json
import threading
import time

from lb_freefall.brain.stream_guard import StreamGuard
from lb_freefall.providers.base import Delta


class ModelOutputError(ValueError):
    """Only public diagnostics belong in the task log, never raw provider text."""

    def __init__(self, message, *, retryable=True):
        super().__init__(message)
        self.retryable = retryable


class ModelStreamInterrupted(ModelOutputError):
    """Transport ended before the provider finished this turn."""


def _check_finish(reason):
    # Even a syntactically complete object in a truncated turn may be an example.
    code = str(reason or "").lower()
    if code in ("length", "max_tokens", "model_context_window_exceeded"):
        raise ModelOutputError("模型回复被截断，已达到输出或上下文上限")
    if code in ("content_filter", "refusal", "safety", "blocked", "blocklist", "prohibited_content"):
        raise ModelOutputError("模型服务拒绝了本轮请求，未执行操作", retryable=False)
    if code and code not in ("stop", "end_turn", "stop_sequence", "eos", "eos_token"):
        raise ModelOutputError("模型未正常结束回复，已丢弃本次输出")


def _draft(text):
    """Inspect only a root plan array. Never expose partial strings or action parameters."""
    text = text.lstrip()
    if not text.startswith("{"):
        return ()
    decode = json.JSONDecoder().raw_decode
    items = []
    try:
        rest = text[1:].lstrip()
        while rest:
            key, end = decode(rest)
            rest = rest[end:].lstrip()
            if not rest.startswith(":"):
                break
            rest = rest[1:].lstrip()
            if key == "plan" and rest.startswith("["):
                rest = rest[1:].lstrip()
                while len(items) < 8 and rest.startswith('"'):
                    item, end = decode(rest)
                    items.append(item[:56])
                    rest = rest[end:].lstrip()
                    if not rest.startswith(","):
                        break
                    rest = rest[1:].lstrip()
                break
            _, end = decode(rest)
            rest = rest[end:].lstrip()
            if not rest.startswith(","):
                break
            rest = rest[1:].lstrip()
    except (ValueError, RecursionError):
        pass  # still receiving this field
    return tuple(items)


def _event(data, protocol):
    if protocol == "openai_codex" and isinstance(data, dict):
        kind = data.get("type")
        response = data.get("response") or {}
        error = data.get("error") or response.get("error")
        if error or kind in ("error", "response.failed", "response.incomplete", "response.cancelled"):
            code = (error or data).get("code")
            if code in ("server_error", "service_unavailable", "timeout", "rate_limit_exceeded"):
                raise ModelStreamInterrupted("Codex 服务暂时不可用，已丢弃本次输出")
            raise ModelOutputError("Codex 未正常完成回复，已丢弃本次输出", retryable=False)
        if kind in ("response.refusal.delta", "response.refusal.done"):
            _check_finish("refusal")
        if kind == "response.output_text.delta":
            if not isinstance(data.get("delta"), str):
                raise ValueError()
            return data["delta"], None
        if kind == "response.completed":
            if response.get("status") != "completed" or response.get("incomplete_details"):
                raise ModelOutputError("Codex 回复不完整，未执行操作")
            return "", "stop"
        return "", None
    if not isinstance(data, dict) or data.get("error") or data.get("type") == "error":
        raise ModelOutputError("模型流返回错误，已丢弃本次输出")
    if protocol == "gemini":
        if (data.get("promptFeedback") or {}).get("blockReason"):
            _check_finish("blocked")
        choices = data.get("candidates") or []
        if len(choices) > 1:
            raise ValueError()
        row = choices[0] if choices else {}
        parts = (row.get("content") or {}).get("parts") or []
        return "".join(p.get("text", "") for p in parts if not p.get("thought")), row.get("finishReason")
    if protocol == "anthropic":
        kind = data.get("type")
        if kind == "message_stop":
            return "", "stop"
        if kind == "content_block_start":
            block = data["content_block"]
            if block["type"] == "text":
                return block.get("text", ""), None
        delta = data.get("delta") or {}
        return (delta["text"] if delta.get("type") == "text_delta" else ""), delta.get("stop_reason")
    choices = data.get("choices") or []
    if not choices:
        return "", None
    if len(choices) != 1 or choices[0].get("index", 0) != 0:
        raise ValueError()
    choice = choices[0]
    delta = choice.get("delta") or {}
    if delta.get("refusal"):
        _check_finish("refusal")
    if delta.get("tool_calls") or delta.get("function_call"):
        raise ValueError()
    content = delta.get("content") or ""
    if isinstance(content, list):
        content = "".join(p["text"] for p in content if p.get("type") in (None, "text", "output_text"))
    if not isinstance(content, str):
        raise ValueError()
    return content, choice.get("finish_reason")


class StreamTurn:
    """The HTTP thread owns the guard. Only the task worker polls immutable snapshots."""

    def __init__(self, cancel):
        self.cancel = cancel
        self.started = time.monotonic()
        self.streaming = False
        self.superseded = threading.Event()
        self.fallback = False
        self.guard = StreamGuard()
        self.pieces = 0
        self.first_ms = None
        self._lock = threading.Lock()

    def snapshot(self):
        with self._lock:
            return self.pieces, _draft(self.guard.text[:8192])

    def describe(self):
        if not self.streaming:
            return "完整回复（接口不支持流式）" if self.fallback else "完整回复"
        label = f"Freefall 流式 · {self.pieces} 个片段"
        if self.first_ms is not None:
            label += f" · 首段 {self.first_ms} ms"
        if self.guard.repeats or self.guard.reordered:
            label += f" · 去重 {self.guard.repeats} · 重排 {self.guard.reordered}"
        return label

    def feed(self, part):
        """Accept one provider delta for guarded plan previews."""
        with self._lock:
            if self.guard.feed(part):
                self.pieces += 1
                if self.first_ms is None:
                    self.first_ms = round((time.monotonic() - self.started) * 1000)
            if self.guard.diverged or len(self.guard.text) > 128 * 1024:
                raise ModelOutputError("模型流出现冲突或超过长度限制")

    def read(self, response, protocol):
        self.streaming = True
        try:
            return self._read(response, protocol)
        except (ModelOutputError, OSError, http.client.HTTPException):
            raise
        except Exception as exc:
            raise ModelOutputError("模型流中断或格式异常，已丢弃本次输出") from exc

    def _read(self, response, protocol):
        lines, size, finished = [], 0, False
        while True:
            if self.cancel.is_set() or self.superseded.is_set():
                raise ModelOutputError("流式规划已取消")
            if time.monotonic() - self.started > 120:
                raise TimeoutError("流式规划超时")
            line = response.readline(512 * 1024)
            size += len(line)
            if size > 8 * 1024 * 1024 or len(line) >= 512 * 1024:
                raise ModelOutputError("模型流超过长度限制")
            if not line:
                break  # unframed final data is never a complete SSE event
            field = line.decode("utf-8-sig").rstrip("\r\n")
            if field.startswith("data:"):
                lines.append(field[5:].lstrip(" "))
            elif field.startswith("event:") and field[6:].strip() == "error" and protocol != "openai_codex":
                raise ValueError()
            if field or not lines:
                continue
            payload, lines = "\n".join(lines).strip(), []
            if not payload:
                continue
            if payload == "[DONE]":
                finished = protocol != "openai_codex"
                break
            data = json.loads(payload)
            part, reason = _event(data, protocol)
            _check_finish(reason)
            if part:
                if finished:
                    raise ValueError()
                # Provider completion IDs are normally identical across all chunks.
                # Only explicitly position-tagged deltas can be deduplicated safely.
                if "offset" in data:
                    offset, attempt = data["offset"], data.get("attempt", 0)
                    if type(offset) is not int or type(attempt) is not int or attempt < 0:
                        raise ValueError()
                    part = Delta(part, offset, attempt)
                self.feed(part)
            finished |= bool(reason)
            if finished and protocol == "openai_codex":
                break
        if not finished:
            raise ModelStreamInterrupted("模型流提前断开，已丢弃本次输出")
        if lines or self.guard.missing or self.guard.diverged or not self.guard.text.strip():
            raise ModelOutputError("模型流缺少完整回复或结束标记，已丢弃本次输出")
        return self.guard.text.strip()
