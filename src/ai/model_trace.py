"""Bounded public action diagnostics for the authenticated remote control panel."""
from __future__ import annotations

import math
import re
from urllib.parse import urlsplit

from remote_control import monitor_point


# Never forward provider messages, prompts, hidden reasoning or arbitrary fields.
_FIELDS = (
    "verified_through", "replan",
    "action", "observation", "thought", "expected", "plan", "summary", "ref", "target", "name",
    "role", "scope", "automation_id", "checked", "aim", "coord_mode", "x", "y", "to_x", "to_y",
    "bbox_2d", "bbox", "box", "point", "coordinate", "button", "direction", "amount", "keys",
    "key", "purpose", "clear_first", "press_enter", "enter", "mark", "to", "note",
    "window_id", "app", "offset", "seconds",
)
_SECRET = re.compile(
    r"密码|验证码|口令|密钥|密码框|password|passcode|secret|bearer\s|api[ _-]?key|access[ _-]?token|"
    r"\b(?:token|otp|pin)\b|\b(?:sk|pk)-[\w-]{10,}|https?://\S+[?@]", re.I,
)


def _public_fields(parsed, private):
    if private:
        return {"action": "已隐藏", "notice": "密码框处于焦点，已隐藏本步模型输出"}
    typed = parsed.get("text")
    typed = typed.strip() if isinstance(typed, str) else ""

    def clean(value):
        if isinstance(value, str):
            if _SECRET.search(value) or re.search(r"</?(think|reasoning|analysis)\b", value, re.I):
                return "已隐藏"
            if typed:
                value = value.replace(typed, "〔输入已隐藏〕")
            return value[:240]
        if isinstance(value, (bool, int)):
            return value if abs(value) <= 10**12 else None
        if isinstance(value, float) and math.isfinite(value):
            return value
        return None

    output = {}
    for key in _FIELDS:
        if key not in parsed:
            continue
        value = parsed[key]
        if isinstance(value, list):
            output[key] = [clean(part) for part in value[:8]]
        elif (sanitized := clean(value)) is not None:
            output[key] = sanitized
    if "text" in parsed:
        output["text"] = f"已隐藏（{len(str(parsed['text']))} 字符）"
    if "message" in parsed:
        output["message"] = f"已隐藏（{len(str(parsed['message']))} 字符）"
    if "selector" in parsed:
        output["selector"] = "已提供 CSS 选择器"
    if "keyword" in parsed:
        output["keyword"] = "已隐藏查询内容"
    if isinstance(parsed.get("url"), str):
        try:
            output["host"] = clean(urlsplit(parsed["url"]).hostname)
        except ValueError:
            pass
    return output


def model_entry(step, parsed, desktop, source, elapsed_ms, image_size, mon, coord_mode, points, private):
    """Keep the proposal before ref enrichment and the host's projected point separate."""
    output = _public_fields(parsed, private)
    entry = {
        "step": step, "output": output, "elapsed_ms": elapsed_ms, "source": source,
        "control_count": len(desktop.controls), "image": image_size, "screen": [mon["w"], mon["h"]],
    }
    if not parsed:
        entry["error"] = "没有可解析的公开操作指令，未执行"
    if private:
        return entry
    if parsed.get("ref") and str(parsed.get("action")).strip().lower() in (
            "click", "left_click", "double_click", "right_click", "type"):
        match = next((c for c in desktop.controls if c.get("ref") == parsed["ref"]), None)
        if match:
            entry["control"] = _public_fields({**match, "text": parsed.get("text", "")}, False)
            entry["control"].pop("text", None)
        else:
            entry["error"] = "编号不在本轮控件中"
    elif points is None:
        entry["error"] = "模型坐标无效或超出截图范围"
    elif points[0][0] is not None:
        entry["coord_mode"] = str(parsed.get("coord_mode") or coord_mode)[:24]
        entry["points"] = [
            {"percent": [round(x * 100, 3), round(y * 100, 3)], "pixel": monitor_point(mon, x, y)}
            for x, y in (p for p in points if p is not None)
        ]
    return entry
