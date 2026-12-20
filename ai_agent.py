import base64
import io
import ipaddress
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
import webbrowser
from typing import Any, Callable, Dict, List, Optional, Tuple

from PIL import Image

from net_utils import get_lan_addresses
from remote_control import (
    capture_monitor_pil,
    list_host_monitors,
    macos_has_accessibility_access,
    macos_has_screen_capture_access,
    release_ai_capture,
)
from updater import _get_ssl_context, _make_opener
from ui_automation import HybridUIExecutor

AI_CONFIG_DB_KEY = "ai_harness_config_v1"
MASK_SENTINEL = "__KEEP_EXISTING_KEY__"
# Tasks normally run until the model returns `done`. This ceiling only protects
# against a model that never emits a terminal action.
AI_HARD_STEP_LIMIT = 200

VISION_PRESETS: List[Dict[str, Any]] = [
    {
        "preset_id": "local_qwen",
        "name": "本地 Qwen-VL (Ollama / vLLM)",
        "protocol": "openai_chat",
        "base_url": "http://127.0.0.1:11434/v1",
        "model": "qwen2.5vl:7b",
        "coord_mode": "norm_1000",
        "note": "支持本机或局域网部署的 Qwen4-VL / Qwen2.5-VL / UI-TARS，API Key 可留空",
    },
    {
        "preset_id": "openai",
        "name": "OpenAI (GPT-4o / GPT-4.1)",
        "protocol": "openai_chat",
        "base_url": "https://api.openai.com/v1",
        "model": "gpt-4o",
        "coord_mode": "pixel",
        "note": "支持 OpenAI 官方账号及任意 OpenAI 兼容网关",
    },
    {
        "preset_id": "volc_uitars",
        "name": "豆包 UI-TARS-1.5 (火山方舟国内直连)",
        "protocol": "ui_tars",
        "base_url": "https://ark.cn-beijing.volces.com/api/v3",
        "model": "doubao-1-5-ui-tars-250428",
        "coord_mode": "norm_1000",
        "note": "原生桌面 GUI 专精模型，国内免代理毫秒级直连",
    },
    {
        "preset_id": "dashscope_qwen",
        "name": "通义千问 Qwen-VL-Max (阿里云百炼)",
        "protocol": "openai_chat",
        "base_url": "https://dashscope.aliyuncs.com/compatible-mode/v1",
        "model": "qwen-vl-max-latest",
        "coord_mode": "norm_1000",
        "note": "阿里云百炼 OpenAI 兼容接口，国内直连稳定",
    },
    {
        "preset_id": "gemini",
        "name": "Google Gemini (2.5 Flash / Pro)",
        "protocol": "gemini",
        "base_url": "https://generativelanguage.googleapis.com/v1beta",
        "model": "gemini-2.5-flash",
        "coord_mode": "norm_1000",
        "note": "支持视觉空间接地，并可直接复用同一个 Key 做原声语音识别",
    },
    {
        "preset_id": "anthropic",
        "name": "Anthropic Claude Sonnet",
        "protocol": "anthropic",
        "base_url": "https://api.anthropic.com/v1",
        "model": "claude-sonnet-4-20250514",
        "coord_mode": "pixel",
        "note": "支持官方 Messages 接口及兼容反代地址",
    },
    {
        "preset_id": "siliconflow",
        "name": "硅基流动 / OpenRouter 自定义网关",
        "protocol": "openai_chat",
        "base_url": "https://api.siliconflow.cn/v1",
        "model": "Qwen/Qwen2.5-VL-72B-Instruct",
        "coord_mode": "norm_1000",
        "note": "国内免代理聚合平台，也可填入 NewAPI / OneAPI 自定义地址",
    },
]

STT_PRESETS: List[Dict[str, Any]] = [
    {
        "preset_id": "siliconflow_sensevoice",
        "name": "硅基流动 SenseVoiceSmall (国内免代理极速)",
        "protocol": "openai_whisper",
        "base_url": "https://api.siliconflow.cn/v1",
        "model": "FunAudioLLM/SenseVoiceSmall",
    },
    {
        "preset_id": "openai_whisper",
        "name": "OpenAI Whisper (whisper-1 / gpt-4o-mini-transcribe)",
        "protocol": "openai_whisper",
        "base_url": "https://api.openai.com/v1",
        "model": "whisper-1",
    },
    {
        "preset_id": "groq_whisper",
        "name": "Groq Whisper Large v3 Turbo",
        "protocol": "openai_whisper",
        "base_url": "https://api.groq.com/openai/v1",
        "model": "whisper-large-v3-turbo",
    },
    {
        "preset_id": "gemini_audio",
        "name": "Google Gemini 原生语音转写",
        "protocol": "gemini_audio",
        "base_url": "https://generativelanguage.googleapis.com/v1beta",
        "model": "gemini-2.5-flash",
    },
    {
        "preset_id": "local_whisper",
        "name": "本地 Whisper / FunASR (OpenAI 兼容服务)",
        "protocol": "openai_whisper",
        "base_url": "http://127.0.0.1:8000/v1",
        "model": "whisper-large-v3",
    },
]


def _mask_secret(raw_key: str) -> str:
    s = (raw_key or "").strip()
    if not s:
        return ""
    if len(s) <= 8:
        return s[:2] + "****"
    return f"{s[:4]}****{s[-4:]}"


def _is_masked_or_keep(val: Optional[str], existing_secret: str) -> bool:
    if val is None:
        return True
    s = val.strip()
    if s == MASK_SENTINEL:
        return True
    if existing_secret and s == _mask_secret(existing_secret):
        return True
    return False


def _is_local_or_lan_url(url: str) -> bool:
    try:
        parsed = urllib.parse.urlparse(url)
        host = (parsed.hostname or "").strip().lower()
        if not host:
            return False
        if host in ("localhost", "127.0.0.1", "::1") or host.endswith(".local") or host.endswith(".ts.net"):
            return True
        ip_obj = ipaddress.ip_address(host)
        if ip_obj.is_loopback or ip_obj.is_private or ip_obj.is_link_local:
            return True
        # Tailscale CGNAT 100.64.0.0/10
        if ip_obj.version == 4 and (int(ip_obj) & 0xFFC00000) == 0x64400000:
            return True
    except Exception:
        pass
    return False


def _rewrite_own_lan_ip_to_loopback(url: str) -> str:
    """
    If the user typed this host PC's own LAN IP from their phone (e.g. http://192.168.1.3:8090/v1),
    and a local server (like Strata / Ollama) is listening on 127.0.0.1:<port>, rewrite to 127.0.0.1
    BEFORE creating the HTTP request so the Host header is 127.0.0.1:<port> and zero TCP refusal occurs.
    """
    try:
        parsed = urllib.parse.urlparse(url)
        host = (parsed.hostname or "").strip()
        port = parsed.port
        if not host or not port or host in ("127.0.0.1", "localhost", "::1"):
            return url
        own_ips = {a.get("ip") for a in get_lan_addresses() if a.get("ip")}
        if host in own_ips:
            with socket.create_connection(("127.0.0.1", int(port)), timeout=0.15):
                return urllib.parse.urlunparse(parsed._replace(netloc=f"127.0.0.1:{port}"))
    except Exception:
        pass
    return url


def _open_http_request(req: urllib.request.Request, timeout: float = 35.0) -> bytes:
    orig_url = req.full_url
    eff_url = _rewrite_own_lan_ip_to_loopback(orig_url)
    if eff_url != orig_url:
        clean_hdrs = {
            k: v for k, v in req.header_items() if k.lower() not in ("host", "content-length")
        }
        req = urllib.request.Request(
            eff_url,
            data=req.data,
            headers=clean_hdrs,
            method=req.get_method(),
        )
    url = req.full_url
    if _is_local_or_lan_url(url):
        ctx = _get_ssl_context()
        opener = urllib.request.build_opener(
            urllib.request.ProxyHandler({}),
            urllib.request.HTTPSHandler(context=ctx),
        )
    else:
        opener = _make_opener(use_system_proxy=True)

    try:
        with opener.open(req, timeout=timeout) as resp:
            return resp.read()
    except urllib.error.HTTPError as exc:
        err_body = ""
        try:
            err_body = exc.read().decode("utf-8", errors="replace")[:500]
        except Exception:
            pass
        detail = err_body
        try:
            err_json = json.loads(err_body)
            if isinstance(err_json, dict):
                e_obj = err_json.get("error")
                if isinstance(e_obj, dict) and e_obj.get("message"):
                    detail = str(e_obj["message"])
                elif isinstance(e_obj, str):
                    detail = e_obj
                elif err_json.get("message"):
                    detail = str(err_json["message"])
        except Exception:
            pass
        raise RuntimeError(f"模型接口返回 HTTP {exc.code}: {detail or exc.reason}") from exc
    except urllib.error.URLError as exc:
        raise RuntimeError(f"无法连接模型接口 ({exc.reason})") from exc


def _compute_image_ahash(im: Image.Image) -> int:
    small = im.convert("L").resize((12, 12), Image.Resampling.BILINEAR)
    pixels = list(small.getdata())
    avg = sum(pixels) / float(len(pixels))
    bits = 0
    for idx, px in enumerate(pixels):
        if px >= avg:
            bits |= 1 << idx
    return bits


def _hamming_distance(a: int, b: int) -> int:
    return bin(a ^ b).count("1")


def _build_default_config() -> Dict[str, Any]:
    return {
        "active_profile_id": "prof_openai_local",
        "profiles": [
            {
                "id": "prof_openai_local",
                "name": "qwen4-vl",
                "protocol": "openai_chat",
                "base_url": "http://127.0.0.1:11434/v1",
                "api_key": "",
                "model": "qwen4-vl",
                "coord_mode": "auto",
            },
            {
                "id": "prof_openai_cloud",
                "name": "gpt-4o",
                "protocol": "openai_chat",
                "base_url": "https://api.openai.com/v1",
                "api_key": "",
                "model": "gpt-4o",
                "coord_mode": "auto",
            },
        ],
        "agent": {
            # 0 means autonomous completion. Older configs using the legacy
            # default of 15 are migrated below.
            "max_steps": 0,
            "confirm_sensitive": True,
            "step_delay_ms": 650,
        },
    }


def _auto_profile_label(model: str, base_url: str, protocol: str) -> str:
    m = (model or "").strip()
    if m:
        return m[:28]
    if _is_local_or_lan_url(base_url):
        return "本地模型"
    return "Anthropic" if protocol == "anthropic" else "OpenAI"


def _transcribe_wav_windows_native(wav_bytes: bytes) -> str:
    """
    Zero-config, 100% offline Windows 10/11 built-in System.Speech WAV recognizer fallback.
    Requires no API key and no external model download.
    """
    if sys.platform != "win32" or not wav_bytes:
        return ""
    tmp_wav = os.path.join(tempfile.gettempdir(), f"lb_voice_{uuid.uuid4().hex[:8]}.wav")
    try:
        with open(tmp_wav, "wb") as f:
            f.write(wav_bytes)
        ps_script = (
            "Add-Type -AssemblyName System.Speech; "
            "$in = [System.Speech.Recognition.SpeechRecognitionEngine]::InstalledRecognizers(); "
            "if (-not $in -or $in.Count -eq 0) { exit 2 }; "
            "$zh = $in | Where-Object { $_.Culture.Name -like 'zh*' } | Select-Object -First 1; "
            "$info = if ($zh) { $zh } else { $in[0] }; "
            "$rec = New-Object System.Speech.Recognition.SpeechRecognitionEngine($info); "
            "$rec.LoadGrammar((New-Object System.Speech.Recognition.DictationGrammar)); "
            f"$rec.SetInputToWaveFile('{tmp_wav.replace(chr(39), chr(39)*2)}'); "
            "$sb = New-Object System.Text.StringBuilder; "
            "while ($true) { "
            "  $res = $rec.Recognize(); "
            "  if (-not $res) { break }; "
            "  if ($res.Text) { [void]$sb.Append($res.Text) } "
            "}; "
            "$rec.Dispose(); "
            "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; "
            "Write-Output $sb.ToString()"
        )
        proc = subprocess.run(
            ["powershell", "-NoProfile", "-NonInteractive", "-Command", ps_script],
            capture_output=True,
            timeout=12.0,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        if proc.returncode == 0:
            return proc.stdout.decode("utf-8", errors="replace").strip()
    except Exception:
        pass
    finally:
        try:
            if os.path.exists(tmp_wav):
                os.remove(tmp_wav)
        except OSError:
            pass
    return ""


def _infer_coord_mode(profile: Dict[str, Any]) -> str:
    explicit = str(profile.get("coord_mode") or "auto").strip().lower()
    if explicit in ("norm_1000", "pixel", "norm_1"):
        return explicit
    proto = str(profile.get("protocol") or "").lower()
    model_l = str(profile.get("model") or "").lower()
    if proto in ("ui_tars", "gemini"):
        return "norm_1000"
    if any(k in model_l for k in ("qwen", "tars", "gemini", "doubao", "glm", "internvl")):
        return "norm_1000"
    return "pixel"


def _normalize_xy(
    raw_x: Any,
    raw_y: Any,
    img_w: int,
    img_h: int,
    coord_mode: str,
) -> Tuple[float, float]:
    def _extract_scalar(val: Any, is_y: bool) -> float:
        if isinstance(val, (list, tuple)) and len(val) >= 4:
            return (float(val[1]) + float(val[3])) / 2.0 if is_y else (float(val[0]) + float(val[2])) / 2.0
        return float(val)

    fx = _extract_scalar(raw_x, False)
    fy = _extract_scalar(raw_y, True)

    if 0.0 < fx <= 1.0 and 0.0 < fy <= 1.0 and coord_mode != "pixel":
        nx, ny = fx, fy
    elif coord_mode == "norm_1":
        nx, ny = fx, fy
    elif coord_mode == "norm_1000":
        # If a 1000-mode model accidentally returned >1000 pixel coords on a 1280px image, fall back gracefully
        if fx > 1000.0 or fy > 1000.0:
            nx = fx / float(max(1, img_w))
            ny = fy / float(max(1, img_h))
        else:
            nx = fx / 1000.0
            ny = fy / 1000.0
    else:
        nx = fx / float(max(1, img_w))
        ny = fy / float(max(1, img_h))

    return (max(0.002, min(0.998, nx)), max(0.002, min(0.998, ny)))


def _build_system_prompt(os_name: str, img_w: int, img_h: int, coord_mode: str, confirm_sensitive: bool) -> str:
    if coord_mode == "norm_1000":
        coord_rule = (
            "坐标系统：使用 0 到 1000 的归一化整数坐标（左上角为 x=0, y=0，右下角为 x=1000, y=1000）。"
        )
    else:
        coord_rule = (
            f"坐标系统：使用当前截图的像素坐标（左上角 x=0, y=0，右下角 x={img_w}, y={img_h}）。"
        )

    safety_rule = (
        "安全红线：如果下一步操作涉及【支付转账、永久删除重要文件、正式对外点击发送消息/邮件、执行破坏性终端命令】，"
        "请勿直接点击，必须先输出 action='ask_confirm' 并在 question 中说明即将执行的操作，等待用户手机端确认！"
        if confirm_sensitive
        else ""
    )

    shortcut_hint = (
        "macOS 快捷键提示：主修饰键为 'cmd'（如 ['cmd','space'] 打开聚焦搜索、['cmd','l'] 聚焦浏览器地址栏、['cmd','t'] 新建标签页）。"
        if os_name == "macOS"
        else "Windows 快捷键提示：常用组合如 ['ctrl','l'] 聚焦浏览器地址栏、['ctrl','t'] 新建标签页、['win'] 打开开始菜单。"
    )

    return (
        f"你是一个运行在用户真实 {os_name} 桌面上的高精度视觉操控智能体 (Computer Use Agent)。\n"
        f"每一步你会收到用户目标、历史步骤记录和当前电脑屏幕的最新截图（分辨率 {img_w}x{img_h}，画面中已绘出当前鼠标指针）。\n"
        f"{coord_rule}\n"
        f"{shortcut_hint}\n"
        "提速准则：\n"
        "1. 打开网页优先直接用 open_url，启动常见应用优先用 open_app，最大化当前窗口可直接用快捷键 ['win','up']，比满屏找图标快得多；\n"
        "2. 网页按钮、链接和输入框优先提供语义定位字段 target（可见文字）、role（button/link/textbox 等）或 selector；Windows/macOS 控件优先提供 target/name/role。只有找不到语义控件时才提供截图坐标 x,y 作为回退；type 的输入内容放在 text，目标控件放在 target/name/selector。\n"
        "3. 在输入框打字前，先确认该输入框已获得焦点（若未聚焦可先 click 输入框，下一步再 type）；type 动作会优先通过 DOM/UI Automation 设置值，失败后才通过剪贴板极速输入中英文，并可通过 press_enter=true 直接提交；\n"
        "4. 坐标类动作（click / double_click / right_click / move）在没有语义定位时必须同时提供目标整数坐标 x 和 y；每次只输出【一步】最确定的原子动作，严禁输出多余解释文字，必须且只能输出如下格式的单个 JSON 对象：\n"
        '{\n'
        '  "thought": "简短一句话说明当前观察与下一步意图（不超过35字）",\n'
        '  "action": "click | double_click | right_click | move | drag | scroll | type | hotkey | open_url | open_app | wait | ask_confirm | done | fail",\n'
        '  "x": 500,\n'
        '  "y": 320,\n'
        '  "target": "按钮或控件的可见文字",\n'
        '  "role": "button | link | textbox | checkbox | menuitem",\n'
        '  "name": "控件名称",\n'
        '  "selector": "可选 CSS selector（网页）",\n'
        '  "automation_id": "可选 Windows AutomationId",\n'
        '  "to_x": 600,\n'
        '  "to_y": 400,\n'
        '  "text": "要输入的文本",\n'
        '  "press_enter": false,\n'
        '  "keys": ["ctrl", "l"],\n'
        '  "direction": "down",\n'
        '  "amount": 5,\n'
        '  "url": "https://...",\n'
        '  "app": "应用名称",\n'
        '  "seconds": 1.5,\n'
        '  "question": "需要用户确认的问题",\n'
        '  "summary": "任务完成或失败的简明结论"\n'
        '}\n'
        "（仅保留当前 action 所需的字段即可。当界面已经达成用户目标时立即输出 action='done'。）\n"
        f"{safety_rule}"
    )


_UITARS_SYSTEM_PROMPT = """You are a GUI agent. You are given a task and your action history, with screenshots. You need to perform the next action to complete the task.

## Output Format
```
Thought: ...
Action: ...
```

## Action Space
click(start_box='<|box_start|>(x1,y1)<|box_end|>')
left_double(start_box='<|box_start|>(x1,y1)<|box_end|>')
right_single(start_box='<|box_start|>(x1,y1)<|box_end|>')
drag(start_box='<|box_start|>(x1,y1)<|box_end|>', end_box='<|box_start|>(x2,y2)<|box_end|>')
hotkey(key='ctrl c') # Split keys with a space and use lowercase.
type(content='xxx') # Use escape characters \\', \\", and \\n in content part. If you want to submit your input, use \\n at the end of content.
scroll(start_box='<|box_start|>(x1,y1)<|box_end|>', direction='down or up or right or left')
wait()
finished(content='xxx')

## Note
- Use Chinese in `Thought` part.
"""


def _extract_first_box_coords(expr: str) -> Optional[Tuple[float, float]]:
    # Matches (512,340) or (512, 340, 560, 380) or <point>512 340</point>
    m4 = re.search(r"\(\s*(\d+(?:\.\d+)?)\s*,\s*(\d+(?:\.\d+)?)\s*,\s*(\d+(?:\.\d+)?)\s*,\s*(\d+(?:\.\d+)?)\s*\)", expr)
    if m4:
        return (
            (float(m4.group(1)) + float(m4.group(3))) / 2.0,
            (float(m4.group(2)) + float(m4.group(4))) / 2.0,
        )
    m2 = re.search(r"\(\s*(\d+(?:\.\d+)?)\s*[,\s]\s*(\d+(?:\.\d+)?)\s*\)", expr)
    if m2:
        return (float(m2.group(1)), float(m2.group(2)))
    mp = re.search(r"<point>\s*(\d+(?:\.\d+)?)\s+(\d+(?:\.\d+)?)\s*</point>", expr)
    if mp:
        return (float(mp.group(1)), float(mp.group(2)))
    return None


def _parse_uitars_text(raw: str) -> Optional[Dict[str, Any]]:
    thought = ""
    tm = re.search(r"Thought:\s*(.+?)(?:\nAction:|\Z)", raw, flags=re.S)
    if tm:
        thought = tm.group(1).strip().splitlines()[0][:120]
    am = re.search(r"Action:\s*([a-zA-Z_]+)\s*\((.*)\)", raw, flags=re.S)
    if not am:
        return None
    fn = am.group(1).strip().lower()
    args_str = am.group(2).strip()

    if fn in ("click", "left_single"):
        pt = _extract_first_box_coords(args_str)
        if pt:
            return {"thought": thought, "action": "click", "x": pt[0], "y": pt[1]}
    elif fn in ("left_double", "double_click"):
        pt = _extract_first_box_coords(args_str)
        if pt:
            return {"thought": thought, "action": "double_click", "x": pt[0], "y": pt[1]}
    elif fn in ("right_single", "right_click"):
        pt = _extract_first_box_coords(args_str)
        if pt:
            return {"thought": thought, "action": "right_click", "x": pt[0], "y": pt[1]}
    elif fn == "drag":
        sb = re.search(r"start_box\s*=\s*['\"]([^'\"]+)['\"]", args_str)
        eb = re.search(r"end_box\s*=\s*['\"]([^'\"]+)['\"]", args_str)
        p1 = _extract_first_box_coords(sb.group(1)) if sb else None
        p2 = _extract_first_box_coords(eb.group(1)) if eb else None
        if p1 and p2:
            return {
                "thought": thought,
                "action": "drag",
                "x": p1[0],
                "y": p1[1],
                "to_x": p2[0],
                "to_y": p2[1],
            }
    elif fn == "scroll":
        pt = _extract_first_box_coords(args_str) or (500.0, 500.0)
        dm = re.search(r"direction\s*=\s*['\"](up|down|left|right)['\"]", args_str, flags=re.I)
        direction = dm.group(1).lower() if dm else "down"
        return {
            "thought": thought,
            "action": "scroll",
            "x": pt[0],
            "y": pt[1],
            "direction": direction,
            "amount": 5,
        }
    elif fn == "type":
        cm = re.search(r"content\s*=\s*(['\"])(.*)\1", args_str, flags=re.S)
        txt = cm.group(2) if cm else args_str.strip("'\"")
        txt = txt.replace("\\n", "\n").replace("\\'", "'").replace('\\"', '"')
        press_enter = txt.endswith("\n")
        if press_enter:
            txt = txt.rstrip("\n")
        return {"thought": thought, "action": "type", "text": txt, "press_enter": press_enter}
    elif fn == "hotkey":
        km = re.search(r"(?:key|hotkey)\s*=\s*['\"]([^'\"]+)['\"]", args_str)
        raw_k = km.group(1) if km else args_str.strip("'\"")
        keys = [k for k in re.split(r"[\s+\-]+", raw_k.strip()) if k]
        return {"thought": thought, "action": "hotkey", "keys": keys}
    elif fn == "wait":
        return {"thought": thought, "action": "wait", "seconds": 2.0}
    elif fn in ("finished", "done"):
        cm = re.search(r"content\s*=\s*(['\"])(.*)\1", args_str, flags=re.S)
        summary = cm.group(2) if cm else (thought or "任务已完成")
        return {"thought": thought, "action": "done", "summary": summary}
    elif fn == "call_user":
        return {"thought": thought, "action": "ask_confirm", "question": thought or "请确认或协助完成当前步骤"}
    return None


def _coerce_xy_pair(val: Any) -> Optional[Tuple[float, float]]:
    if isinstance(val, (list, tuple)) and len(val) >= 2:
        try:
            if len(val) >= 4:
                return (
                    (float(val[0]) + float(val[2])) / 2.0,
                    (float(val[1]) + float(val[3])) / 2.0,
                )
            return (float(val[0]), float(val[1]))
        except Exception:
            return None
    if isinstance(val, dict):
        if "x" in val and "y" in val:
            try:
                return (float(val["x"]), float(val["y"]))
            except Exception:
                return None
    if isinstance(val, str):
        return _extract_first_box_coords(val)
    return None


def _query_os_cursor_norm(mon: Dict[str, Any]) -> Optional[Tuple[float, float]]:
    if sys.platform == "win32":
        try:
            import ctypes
            from remote_control import CURSORINFO, CURSOR_SHOWING, user32

            if user32 is not None:
                ci = CURSORINFO()
                ci.cbSize = ctypes.sizeof(CURSORINFO)
                if user32.GetCursorInfo(ctypes.byref(ci)) and (ci.flags & CURSOR_SHOWING):
                    px, py = int(ci.ptScreenPos.x), int(ci.ptScreenPos.y)
                    mx, my = int(mon.get("x", 0)), int(mon.get("y", 0))
                    mw, mh = max(1, int(mon.get("w", 1920))), max(1, int(mon.get("h", 1080)))
                    if mx <= px <= mx + mw and my <= py <= my + mh:
                        return (
                            max(0.002, min(0.998, (px - mx) / float(mw))),
                            max(0.002, min(0.998, (py - my) / float(mh))),
                        )
        except Exception:
            pass
    return None


def _parse_agent_response(raw_text: str) -> Dict[str, Any]:
    cleaned = re.sub(r"<think>.*?</think>", "", raw_text or "", flags=re.S).strip()

    # 1. Try UI-TARS native Action syntax if present
    if "Action:" in cleaned:
        parsed_tars = _parse_uitars_text(cleaned)
        if parsed_tars:
            return parsed_tars

    # 2. Extract JSON object (fenced ```json ... ``` or balanced {...})
    fence = re.search(r"```(?:json)?\s*(\{.*?\})\s*```", cleaned, flags=re.S)
    candidates: List[str] = []
    if fence:
        candidates.append(fence.group(1))

    first_brace = cleaned.find("{")
    last_brace = cleaned.rfind("}")
    if first_brace != -1 and last_brace > first_brace:
        candidates.append(cleaned[first_brace : last_brace + 1])

    for cand in candidates:
        try:
            obj = json.loads(cand)
            if isinstance(obj, dict) and obj.get("action"):
                act_l = str(obj.get("action") or "").strip().lower()
                # Normalize all common VLM coordinate schemas (coordinate, point, point_2d, bbox_2d, position, x1/y1, etc.)
                if "x" not in obj or "y" not in obj or obj.get("x") is None or obj.get("y") is None:
                    for key_name in (
                        "coordinate",
                        "coords",
                        "coord",
                        "point",
                        "point_2d",
                        "position",
                        "pos",
                        "location",
                        "target",
                        "bbox_2d",
                        "bbox",
                        "box",
                        "start_box",
                    ):
                        if key_name in obj and obj[key_name] is not None:
                            pair = _coerce_xy_pair(obj[key_name])
                            if pair is not None:
                                obj["x"], obj["y"] = pair[0], pair[1]
                                break
                    if ("x" not in obj or "y" not in obj) and "x1" in obj and "y1" in obj:
                        if act_l != "drag" and "x2" in obj and "y2" in obj:
                            obj["x"] = (float(obj["x1"]) + float(obj["x2"])) / 2.0
                            obj["y"] = (float(obj["y1"]) + float(obj["y2"])) / 2.0
                        else:
                            obj["x"] = float(obj["x1"])
                            obj["y"] = float(obj["y1"])

                if act_l == "drag" and ("to_x" not in obj or "to_y" not in obj):
                    for end_key in ("end_coordinate", "end_point", "end_box", "to", "target_coordinate"):
                        if end_key in obj and obj[end_key] is not None:
                            epair = _coerce_xy_pair(obj[end_key])
                            if epair is not None:
                                obj["to_x"], obj["to_y"] = epair[0], epair[1]
                                break
                    if ("to_x" not in obj or "to_y" not in obj) and "x2" in obj and "y2" in obj:
                        obj["to_x"], obj["to_y"] = float(obj["x2"]), float(obj["y2"])

                return obj
        except Exception:
            continue

    # 3. Last-resort fallback: if model answered directly in natural language without JSON
    if cleaned:
        return {"thought": cleaned[:120], "action": "done", "summary": cleaned[:240]}
    raise ValueError("模型未返回可解析的操作指令")


class ComputerUseAgentManager:
    """
    Manages custom AI Vision + Speech-to-Text model configurations and runs the demand-driven
    Computer Use observation-reasoning-execution loop with live mobile telemetry & instant kill-switch.
    """

    def __init__(self, db, remote_mgr, bus):
        self.db = db
        self.remote_mgr = remote_mgr
        self.bus = bus

        self._lock = threading.RLock()
        self._worker: Optional[threading.Thread] = None
        self._stop_evt = threading.Event()
        self._confirm_evt = threading.Event()
        self._confirm_approved = False
        self.ui_executor = HybridUIExecutor()

        self._task_state: Dict[str, Any] = {
            "task_id": "",
            "state": "idle",  # idle | transcribing | thinking | aiming | acting | waiting_confirm | completed | stopped | error
            "instruction": "",
            "profile_name": "",
            "model": "",
            "step": 0,
            "max_steps": 0,
            "thought": "",
            "last_action": "",
            "target_x": None,
            "target_y": None,
            "confirm_question": "",
            "summary": "",
            "error": "",
            "steps_log": [],
            "updated_at": time.time(),
        }

    # ---------------- Configuration Management ----------------

    def _load_raw_config(self) -> Dict[str, Any]:
        default_cfg = _build_default_config()
        raw_str = self.db.get_kv(AI_CONFIG_DB_KEY, "")
        if not raw_str:
            return default_cfg
        try:
            loaded = json.loads(raw_str)
            if not isinstance(loaded, dict):
                return default_cfg
            profiles = loaded.get("profiles")
            if not isinstance(profiles, list) or not profiles:
                loaded["profiles"] = default_cfg["profiles"]
            if not loaded.get("active_profile_id"):
                loaded["active_profile_id"] = loaded["profiles"][0]["id"]
            agent = default_cfg["agent"].copy()
            if isinstance(loaded.get("agent"), dict):
                agent.update(loaded["agent"])
            try:
                if int(agent.get("max_steps", 0)) == 15:
                    agent["max_steps"] = 0
            except (TypeError, ValueError):
                agent["max_steps"] = 0
            loaded["agent"] = agent
            return loaded
        except Exception:
            return default_cfg

    def _save_raw_config(self, cfg: Dict[str, Any]) -> None:
        self.db.set_kv(AI_CONFIG_DB_KEY, json.dumps(cfg, ensure_ascii=False))

    def get_active_profile(self) -> Dict[str, Any]:
        cfg = self._load_raw_config()
        active_id = cfg.get("active_profile_id")
        profiles = cfg.get("profiles") or []
        for p in profiles:
            if p.get("id") == active_id:
                return dict(p)
        return dict(profiles[0]) if profiles else dict(_build_default_config()["profiles"][0])

    def get_public_config(self) -> Dict[str, Any]:
        cfg = self._load_raw_config()
        safe_profiles = []
        for p in cfg.get("profiles") or []:
            raw_key = str(p.get("api_key") or "")
            proto = "anthropic" if str(p.get("protocol") or "").lower() == "anthropic" else "openai_chat"
            model_id = str(p.get("model") or "")
            base_u = str(p.get("base_url") or "")
            label = _auto_profile_label(model_id, base_u, proto)
            safe_profiles.append(
                {
                    "id": str(p.get("id") or ""),
                    "name": label,
                    "protocol": proto,
                    "base_url": base_u,
                    "model": model_id,
                    "api_key_masked": _mask_secret(raw_key),
                    "has_key": bool(raw_key.strip()),
                }
            )
        return {
            "active_profile_id": str(cfg.get("active_profile_id") or ""),
            "profiles": safe_profiles,
        }

    def update_config(self, payload: Dict[str, Any]) -> Dict[str, Any]:
        with self._lock:
            existing = self._load_raw_config()
            old_keys_by_id = {
                str(p.get("id")): str(p.get("api_key") or "")
                for p in (existing.get("profiles") or [])
            }

            if isinstance(payload.get("profiles"), list) and payload["profiles"]:
                new_profiles = []
                for idx, item in enumerate(payload["profiles"]):
                    if not isinstance(item, dict):
                        continue
                    pid = str(item.get("id") or f"prof_{uuid.uuid4().hex[:8]}").strip()
                    prev_secret = old_keys_by_id.get(pid, "")
                    submitted_key = item.get("api_key")
                    if _is_masked_or_keep(submitted_key, prev_secret):
                        final_key = prev_secret
                    else:
                        final_key = str(submitted_key or "").strip()

                    raw_proto = str(item.get("protocol") or "openai_chat").strip().lower()
                    proto = "anthropic" if raw_proto == "anthropic" else "openai_chat"
                    base_u = str(item.get("base_url") or "").strip().rstrip("/")
                    model_id = str(item.get("model") or "").strip()[:120]

                    # Auto-detect single loaded model on local OpenAI-compatible servers (e.g. Strata / vLLM)
                    if proto == "openai_chat" and base_u and _is_local_or_lan_url(base_u):
                        try:
                            remote_list = self.list_provider_models(
                                {
                                    "protocol": proto,
                                    "base_url": base_u,
                                    "api_key": final_key,
                                }
                            )
                            if remote_list and (not model_id or (len(remote_list) == 1 and model_id not in remote_list)):
                                model_id = remote_list[0]
                        except Exception:
                            pass

                    label = _auto_profile_label(model_id, base_u, proto)

                    new_profiles.append(
                        {
                            "id": pid,
                            "name": label,
                            "protocol": proto,
                            "base_url": base_u,
                            "api_key": final_key,
                            "model": model_id,
                            "coord_mode": "auto",
                        }
                    )
                if new_profiles:
                    existing["profiles"] = new_profiles

            if payload.get("active_profile_id"):
                cand_id = str(payload["active_profile_id"]).strip()
                if any(p["id"] == cand_id for p in existing["profiles"]):
                    existing["active_profile_id"] = cand_id
                else:
                    existing["active_profile_id"] = existing["profiles"][0]["id"]
            elif not any(p["id"] == existing.get("active_profile_id") for p in existing["profiles"]):
                existing["active_profile_id"] = existing["profiles"][0]["id"]

            self._save_raw_config(existing)
            pub = self.get_public_config()
            if self.bus:
                self.bus.publish("ai_config_updated", pub)
            return pub

    def _resolve_profile_with_secret(self, partial_profile: Dict[str, Any]) -> Dict[str, Any]:
        cfg = self._load_raw_config()
        pid = str(partial_profile.get("id") or "")
        stored = next((p for p in (cfg.get("profiles") or []) if p.get("id") == pid), None)
        prev_key = str((stored or {}).get("api_key") or "")
        sub_key = partial_profile.get("api_key")
        final_key = prev_key if _is_masked_or_keep(sub_key, prev_key) else str(sub_key or "").strip()
        merged = dict(stored or {})
        merged.update(partial_profile)
        merged["api_key"] = final_key
        merged["base_url"] = str(merged.get("base_url") or "").strip().rstrip("/")
        return merged

    # ---------------- Model Discovery & Connectivity Test ----------------

    def list_provider_models(self, partial_profile: Dict[str, Any]) -> List[str]:
        prof = self._resolve_profile_with_secret(partial_profile)
        proto = str(prof.get("protocol") or "openai_chat").lower()
        base_url = prof["base_url"]
        api_key = prof["api_key"]
        if not base_url:
            raise ValueError("请先填写接口地址 (Base URL)")

        if proto == "gemini":
            url = f"{base_url}/models?key={urllib.parse.quote(api_key)}"
            req = urllib.request.Request(url, headers={"User-Agent": "LanBridge-Agent/2.0"})
            raw = _open_http_request(req, timeout=12.0)
            data = json.loads(raw.decode("utf-8"))
            names = []
            for m in data.get("models") or []:
                n = str(m.get("name") or "")
                if n.startswith("models/"):
                    n = n[7:]
                if n:
                    names.append(n)
            return names

        # OpenAI-compatible & Anthropic /v1/models
        headers = {"User-Agent": "LanBridge-Agent/2.0", "Accept": "application/json"}
        if proto == "anthropic":
            if api_key:
                headers["x-api-key"] = api_key
            headers["anthropic-version"] = "2023-06-01"
        elif api_key:
            headers["Authorization"] = f"Bearer {api_key}"

        req = urllib.request.Request(f"{base_url}/models", headers=headers)
        raw = _open_http_request(req, timeout=12.0)
        data = json.loads(raw.decode("utf-8"))
        items = data.get("data") or data.get("models") or []
        out = []
        for it in items:
            if isinstance(it, dict):
                mid = str(it.get("id") or it.get("name") or "").strip()
                if mid:
                    out.append(mid)
            elif isinstance(it, str):
                out.append(it)
        return out

    def test_profile_connection(self, partial_profile: Dict[str, Any]) -> Dict[str, Any]:
        prof = self._resolve_profile_with_secret(partial_profile)
        base_url = prof.get("base_url") or ""
        model = str(prof.get("model") or "").strip()
        proto = str(prof.get("protocol") or "openai_chat").lower()
        api_key = str(prof.get("api_key") or "").strip()
        if not base_url or not model:
            raise ValueError("请填写完整的 Base URL 和模型名称 (Model ID)")

        t0 = time.perf_counter()
        if proto == "gemini":
            url = f"{base_url}/models/{urllib.parse.quote(model)}:generateContent?key={urllib.parse.quote(api_key)}"
            body = {
                "contents": [{"role": "user", "parts": [{"text": "Reply with OK"}]}],
                "generationConfig": {"maxOutputTokens": 16},
            }
            req = urllib.request.Request(
                url,
                data=json.dumps(body).encode("utf-8"),
                headers={"Content-Type": "application/json", "User-Agent": "LanBridge-Agent/2.0"},
                method="POST",
            )
            raw = _open_http_request(req, timeout=15.0)
            resp = json.loads(raw.decode("utf-8"))
            reply = (
                (((resp.get("candidates") or [{}])[0].get("content") or {}).get("parts") or [{}])[0].get(
                    "text", "OK"
                )
            )
        elif proto == "anthropic":
            url = f"{base_url}/messages"
            headers = {
                "Content-Type": "application/json",
                "anthropic-version": "2023-06-01",
                "User-Agent": "LanBridge-Agent/2.0",
            }
            if api_key:
                headers["x-api-key"] = api_key
            body = {
                "model": model,
                "max_tokens": 16,
                "messages": [{"role": "user", "content": "Reply with OK"}],
            }
            req = urllib.request.Request(
                url, data=json.dumps(body).encode("utf-8"), headers=headers, method="POST"
            )
            raw = _open_http_request(req, timeout=15.0)
            resp = json.loads(raw.decode("utf-8"))
            reply = ((resp.get("content") or [{}])[0]).get("text", "OK")
        else:
            url = f"{base_url}/chat/completions"
            headers = {"Content-Type": "application/json", "User-Agent": "LanBridge-Agent/2.0"}
            if api_key:
                headers["Authorization"] = f"Bearer {api_key}"
            body: Dict[str, Any] = {
                "model": model,
                "messages": [{"role": "user", "content": "Reply with OK"}],
                "max_tokens": 32,
                "temperature": 0.0,
            }
            if _is_local_or_lan_url(base_url):
                body["reasoning_effort"] = "none"
                body["chat_template_kwargs"] = {"enable_thinking": False}
            req = urllib.request.Request(
                url, data=json.dumps(body).encode("utf-8"), headers=headers, method="POST"
            )
            raw = _open_http_request(req, timeout=18.0)
            resp = json.loads(raw.decode("utf-8"))
            msg_obj = ((resp.get("choices") or [{}])[0]).get("message") or {}
            reply = msg_obj.get("content") or msg_obj.get("reasoning_content") or "OK"

        dt_ms = int(round((time.perf_counter() - t0) * 1000))
        return {"ok": True, "latency_ms": dt_ms, "reply": str(reply).strip()[:60]}

    # ---------------- Speech-to-Text (16kHz WAV / WebM / M4A) ----------------

    def transcribe_audio(
        self,
        audio_bytes: bytes,
        filename: str = "voice.wav",
        mime_type: str = "audio/wav",
    ) -> str:
        """
        Zero-config backend speech-to-text fallback (used only if browser native SpeechRecognition
        is unavailable):
          1. Automatically reuses an OpenAI-compatible active profile's `/audio/transcriptions` if configured;
          2. Falls back to built-in offline Windows System.Speech recognizer (`zh-CN`).
        """
        if not audio_bytes or len(audio_bytes) < 200:
            raise ValueError("录音时间过短或未采集到有效音频")

        cfg = self._load_raw_config()
        # Look for any configured OpenAI-compatible profile with an API key (active first)
        active_prof = self.get_active_profile()
        candidates = [active_prof] + [
            p for p in (cfg.get("profiles") or []) if p.get("id") != active_prof.get("id")
        ]

        last_api_err = None
        for prof in candidates:
            proto = str(prof.get("protocol") or "openai_chat").lower()
            base_url = str(prof.get("base_url") or "").strip().rstrip("/")
            api_key = str(prof.get("api_key") or "").strip()
            if proto == "anthropic" or not base_url:
                continue
            # Local Ollama / vLLM usually doesn't expose /audio/transcriptions unless it's a Whisper gateway
            if _is_local_or_lan_url(base_url) and ":11434" in base_url:
                continue
            if not _is_local_or_lan_url(base_url) and not api_key:
                continue

            if "siliconflow.cn" in base_url:
                stt_model = "FunAudioLLM/SenseVoiceSmall"
            elif "groq.com" in base_url:
                stt_model = "whisper-large-v3-turbo"
            else:
                stt_model = "whisper-1"

            try:
                boundary = f"----LanBridgeVoice{uuid.uuid4().hex}"
                buf = io.BytesIO()

                def _write_field(name: str, val: str):
                    buf.write(f"--{boundary}\r\n".encode("utf-8"))
                    buf.write(f'Content-Disposition: form-data; name="{name}"\r\n\r\n'.encode("utf-8"))
                    buf.write(f"{val}\r\n".encode("utf-8"))

                _write_field("model", stt_model)
                if "sensevoice" not in stt_model.lower():
                    _write_field("language", "zh")

                safe_fname = os.path.basename(filename or "voice.wav")
                buf.write(f"--{boundary}\r\n".encode("utf-8"))
                buf.write(
                    f'Content-Disposition: form-data; name="file"; filename="{safe_fname}"\r\n'.encode("utf-8")
                )
                buf.write(f"Content-Type: {mime_type or 'audio/wav'}\r\n\r\n".encode("utf-8"))
                buf.write(audio_bytes)
                buf.write(f"\r\n--{boundary}--\r\n".encode("utf-8"))

                headers = {
                    "Content-Type": f"multipart/form-data; boundary={boundary}",
                    "User-Agent": "LanBridge-Agent/2.0",
                }
                if api_key:
                    headers["Authorization"] = f"Bearer {api_key}"

                req = urllib.request.Request(
                    f"{base_url}/audio/transcriptions",
                    data=buf.getvalue(),
                    headers=headers,
                    method="POST",
                )
                raw = _open_http_request(req, timeout=20.0)
                try:
                    resp = json.loads(raw.decode("utf-8"))
                    text = str(resp.get("text") or "").strip()
                except Exception:
                    text = raw.decode("utf-8", errors="replace").strip()
                text = re.sub(r"<\|[^|>]+\|>", "", text).strip()
                if text:
                    return text
            except Exception as exc:
                last_api_err = exc
                continue

        # Built-in offline Windows System.Speech fallback (0 API key, 0 config)
        local_text = _transcribe_wav_windows_native(audio_bytes)
        if local_text:
            return local_text

        if last_api_err is not None:
            raise RuntimeError(f"语音识别未成功：{last_api_err}")
        raise ValueError("当前浏览器未启用原生流式语音识别，请使用 Safari / Chrome / Edge 或直接使用键盘语音听写")

    # ---------------- Task Lifecycle & Telemetry ----------------

    def get_status(self) -> Dict[str, Any]:
        with self._lock:
            snap = dict(self._task_state)
            snap["steps_log"] = list(self._task_state.get("steps_log") or [])
            return snap

    def get_capabilities(self) -> Dict[str, Any]:
        """Report semantic computer-use backends detected on this host."""
        cdp_configured = bool(os.environ.get("LANBRIDGE_CDP_URL"))
        cdp_connected = bool(getattr(self.ui_executor.browser, "_ws", None))
        if cdp_configured and not cdp_connected:
            try:
                cdp_connected = bool(self.ui_executor.browser._connect())
            except Exception:
                cdp_connected = False

        windows_uia = bool(self.ui_executor.windows.available)
        mac_accessibility = bool(self.ui_executor.macos.available)
        mac_permission = False
        if mac_accessibility:
            try:
                mac_permission = bool(macos_has_accessibility_access())
            except Exception:
                mac_permission = False

        semantic_backends = []
        if cdp_connected:
            semantic_backends.append("browser_dom")
        if windows_uia:
            semantic_backends.append("windows_uia")
        if mac_accessibility and mac_permission:
            semantic_backends.append("macos_accessibility")

        return {
            "platform": sys.platform,
            "browser_dom": {"configured": cdp_configured, "connected": cdp_connected},
            "windows_uia": {"installed": windows_uia, "active": sys.platform == "win32" and windows_uia},
            "macos_accessibility": {
                "installed": mac_accessibility,
                "permission": mac_permission,
                "active": sys.platform == "darwin" and mac_accessibility and mac_permission,
            },
            "semantic_backends": semantic_backends,
            "coordinate_fallback": True,
            "dynamic_download_required": False,
        }

    def _emit_state(self, **updates) -> None:
        with self._lock:
            self._task_state.update(updates)
            self._task_state["updated_at"] = time.time()
            snap = dict(self._task_state)
            snap["steps_log"] = list(self._task_state.get("steps_log") or [])
        if self.bus:
            self.bus.publish("ai_task_update", snap)

    def _append_step_log(self, step_num: int, thought: str, action_desc: str, nx: Optional[float] = None, ny: Optional[float] = None):
        entry = {
            "step": step_num,
            "thought": thought,
            "action": action_desc,
            "x": round(nx, 4) if nx is not None else None,
            "y": round(ny, 4) if ny is not None else None,
            "ts": time.time(),
        }
        with self._lock:
            logs = list(self._task_state.get("steps_log") or [])
            logs.append(entry)
            self._task_state["steps_log"] = logs[-30:]
            self._task_state["updated_at"] = time.time()
            snap = dict(self._task_state)
            snap["steps_log"] = list(self._task_state.get("steps_log") or [])
        # Publish immediately so the mobile operation log is live between model
        # rounds instead of waiting for the next poll or state transition.
        if self.bus:
            self.bus.publish("ai_task_update", snap)

    def stop_task(self, reason: str = "已手动停止并接管控制权") -> Dict[str, Any]:
        with self._lock:
            cur_state = self._task_state.get("state")
            self._stop_evt.set()
            self._confirm_approved = False
            self._confirm_evt.set()
            if cur_state in ("thinking", "aiming", "acting", "waiting_confirm", "transcribing"):
                self._task_state["state"] = "stopped"
                self._task_state["summary"] = reason
                self._task_state["confirm_question"] = ""
                self._task_state["target_x"] = None
                self._task_state["target_y"] = None
                self._task_state["updated_at"] = time.time()
            snap = self.get_status()
        if self.bus:
            self.bus.publish("ai_task_update", snap)
        return snap

    def resolve_confirmation(self, approved: bool) -> Dict[str, Any]:
        with self._lock:
            if self._task_state.get("state") != "waiting_confirm":
                return self.get_status()
            self._confirm_approved = bool(approved)
            self._confirm_evt.set()
        return self.get_status()

    def start_task(self, instruction: str, monitor_id: int = 0) -> Dict[str, Any]:
        clean_inst = (instruction or "").strip()
        if not clean_inst:
            raise ValueError("请输入或说出要执行的操控指令")

        if sys.platform == "darwin":
            if not macos_has_screen_capture_access():
                raise RuntimeError("macOS 尚未开启「屏幕录制」权限，AI 无法观察桌面画面")
            if not macos_has_accessibility_access():
                raise RuntimeError("macOS 尚未开启「辅助功能」权限，AI 无法注入键鼠操作")

        cfg = self._load_raw_config()
        prof = self.get_active_profile()
        base_url = str(prof.get("base_url") or "").strip()
        model = str(prof.get("model") or "").strip()
        api_key = str(prof.get("api_key") or "").strip()
        if not base_url or not model:
            raise ValueError("请先在电脑端 LanBridge「设置 → AI 远程操控模型」中填写 Base URL 与模型名称")
        if not _is_local_or_lan_url(base_url) and not api_key:
            raise ValueError(f"模型「{prof.get('name')}」尚未填写 API Key，请在电脑端 LanBridge「设置 → AI 远程操控模型」中配置")

        # If a previous worker is still running, signal it to stop cleanly first
        prev_worker = None
        with self._lock:
            if self._worker is not None and self._worker.is_alive():
                self._stop_evt.set()
                self._confirm_approved = False
                self._confirm_evt.set()
                prev_worker = self._worker
        if prev_worker is not None:
            prev_worker.join(timeout=1.5)

        configured_steps = int((cfg.get("agent") or {}).get("max_steps", 0) or 0)
        # A positive value remains an explicit escape hatch. The default 0
        # means the model runs until it returns done, with only the hard guard
        # enforced inside the worker.
        max_steps = min(max(3, configured_steps), AI_HARD_STEP_LIMIT) if configured_steps > 0 else 0
        task_id = f"ai_{uuid.uuid4().hex[:10]}"

        with self._lock:
            self._stop_evt = threading.Event()
            self._confirm_evt = threading.Event()
            self._confirm_approved = False
            self._task_state = {
                "task_id": task_id,
                "state": "thinking",
                "instruction": clean_inst,
                "profile_name": str(prof.get("name") or model),
                "model": model,
                "step": 1,
                "max_steps": max_steps,
                "thought": "正在截取当前屏幕画面并规划第一步操作...",
                "last_action": "",
                "target_x": None,
                "target_y": None,
                "confirm_question": "",
                "summary": "",
                "error": "",
                "steps_log": [],
                "updated_at": time.time(),
            }
            snap = self.get_status()
            self._worker = threading.Thread(
                target=self._run_agent_loop,
                args=(task_id, clean_inst, int(monitor_id), prof, dict(cfg.get("agent") or {})),
                name=f"LanBridge-AIAgent-{task_id}",
                daemon=True,
            )
            self._worker.start()

        if self.bus:
            self.bus.publish("ai_task_update", snap)
        return snap

    # ---------------- Vision VLM Invocation Adapters ----------------

    def _call_vision_model(
        self,
        prof: Dict[str, Any],
        sys_prompt: str,
        user_prompt: str,
        jpeg_bytes: bytes,
    ) -> str:
        proto = str(prof.get("protocol") or "openai_chat").lower()
        base_url = str(prof.get("base_url") or "").strip().rstrip("/")
        api_key = str(prof.get("api_key") or "").strip()
        model = str(prof.get("model") or "").strip()
        b64_img = base64.b64encode(jpeg_bytes).decode("ascii")

        if proto == "gemini":
            url = f"{base_url}/models/{urllib.parse.quote(model)}:generateContent?key={urllib.parse.quote(api_key)}"
            body = {
                "system_instruction": {"parts": [{"text": sys_prompt}]},
                "contents": [
                    {
                        "role": "user",
                        "parts": [
                            {"text": user_prompt},
                            {"inline_data": {"mime_type": "image/jpeg", "data": b64_img}},
                        ],
                    }
                ],
                "generationConfig": {"temperature": 0.1, "maxOutputTokens": 600},
            }
            req = urllib.request.Request(
                url,
                data=json.dumps(body).encode("utf-8"),
                headers={"Content-Type": "application/json", "User-Agent": "LanBridge-Agent/2.0"},
                method="POST",
            )
            raw = _open_http_request(req, timeout=45.0)
            resp = json.loads(raw.decode("utf-8"))
            parts = (((resp.get("candidates") or [{}])[0]).get("content") or {}).get("parts") or []
            return "\n".join(str(p.get("text") or "") for p in parts if p.get("text")).strip()

        if proto == "anthropic":
            url = f"{base_url}/messages"
            headers = {
                "Content-Type": "application/json",
                "anthropic-version": "2023-06-01",
                "User-Agent": "LanBridge-Agent/2.0",
            }
            if api_key:
                headers["x-api-key"] = api_key
            body = {
                "model": model,
                "max_tokens": 600,
                "temperature": 0.1,
                "system": sys_prompt,
                "messages": [
                    {
                        "role": "user",
                        "content": [
                            {
                                "type": "image",
                                "source": {
                                    "type": "base64",
                                    "media_type": "image/jpeg",
                                    "data": b64_img,
                                },
                            },
                            {"type": "text", "text": user_prompt},
                        ],
                    }
                ],
            }
            req = urllib.request.Request(
                url, data=json.dumps(body).encode("utf-8"), headers=headers, method="POST"
            )
            raw = _open_http_request(req, timeout=45.0)
            resp = json.loads(raw.decode("utf-8"))
            blocks = resp.get("content") or []
            return "\n".join(str(b.get("text") or "") for b in blocks if b.get("type") == "text").strip()

        # OpenAI Chat Completions compatible (OpenAI, Ollama, vLLM, Qwen-VL, UI-TARS, SiliconFlow, OpenRouter)
        url = f"{base_url}/chat/completions"
        headers = {"Content-Type": "application/json", "User-Agent": "LanBridge-Agent/2.0"}
        if api_key:
            headers["Authorization"] = f"Bearer {api_key}"

        effective_sys = _UITARS_SYSTEM_PROMPT if proto == "ui_tars" else sys_prompt
        body = {
            "model": model,
            "temperature": 0.0,
            "max_tokens": 1024,
            "messages": [
                {"role": "system", "content": effective_sys},
                {
                    "role": "user",
                    "content": [
                        {"type": "text", "text": user_prompt},
                        {
                            "type": "image_url",
                            "image_url": {"url": f"data:image/jpeg;base64,{b64_img}"},
                        },
                    ],
                },
            ],
        }
        if _is_local_or_lan_url(base_url):
            body["reasoning_effort"] = "none"
            body["chat_template_kwargs"] = {"enable_thinking": False}
        req = urllib.request.Request(
            url, data=json.dumps(body).encode("utf-8"), headers=headers, method="POST"
        )
        raw = _open_http_request(req, timeout=55.0)
        resp = json.loads(raw.decode("utf-8"))
        msg = ((resp.get("choices") or [{}])[0]).get("message") or {}
        content = msg.get("content")
        if isinstance(content, list):
            text_out = "\n".join(str(c.get("text") or "") for c in content if isinstance(c, dict)).strip()
        else:
            text_out = str(content or "").strip()
        if not text_out and msg.get("reasoning_content"):
            text_out = str(msg.get("reasoning_content") or "").strip()
        return text_out

    # ---------------- OS Helper Actions & Core Loop ----------------

    @staticmethod
    def _launch_host_app(app_name: str) -> bool:
        name = (app_name or "").strip()
        if not name:
            return False
        try:
            if sys.platform == "darwin":
                rc = subprocess.call(
                    ["open", "-a", name],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    timeout=3.5,
                )
                return rc == 0
            if sys.platform == "win32":
                win_aliases = {
                    "浏览器": "msedge",
                    "edge": "msedge",
                    "chrome": "chrome",
                    "google chrome": "chrome",
                    "记事本": "notepad",
                    "notepad": "notepad",
                    "计算器": "calc",
                    "calc": "calc",
                    "终端": "wt",
                    "cmd": "cmd",
                    "powershell": "powershell",
                    "资源管理器": "explorer",
                    "explorer": "explorer",
                    "设置": "ms-settings:",
                }
                target = win_aliases.get(name.lower(), name)
                if target.endswith(":"):
                    os.startfile(target)
                    return True
                found = shutil.which(target)
                if found:
                    subprocess.Popen([found], creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
                    return True
                os.startfile(target)
                return True
            if sys.platform.startswith("linux"):
                found = shutil.which(name)
                if found:
                    subprocess.Popen([found], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                    return True
        except Exception:
            return False
        return False

    def _sleep_interruptible(self, seconds: float) -> bool:
        """Sleep up to `seconds`; returns False immediately if stop_evt was triggered."""
        return not self._stop_evt.wait(timeout=max(0.0, float(seconds)))

    def _run_agent_loop(
        self,
        task_id: str,
        instruction: str,
        monitor_id: int,
        prof: Dict[str, Any],
        agent_cfg: Dict[str, Any],
    ):
        os_name = "macOS" if sys.platform == "darwin" else ("Windows" if sys.platform == "win32" else "Linux")
        configured_steps = int(agent_cfg.get("max_steps", 0) or 0)
        autonomous_completion = configured_steps <= 0
        step_limit = (
            AI_HARD_STEP_LIMIT
            if autonomous_completion
            else min(max(3, configured_steps), AI_HARD_STEP_LIMIT)
        )
        confirm_sensitive = bool(agent_cfg.get("confirm_sensitive", True))
        step_delay_s = max(0.2, min(3.0, int(agent_cfg.get("step_delay_ms", 650)) / 1000.0))
        coord_mode = _infer_coord_mode(prof)

        history_lines: List[str] = []
        prev_ahash: Optional[int] = None
        prev_action_sig: str = ""
        unchanged_streak = 0
        last_nx: Optional[float] = None
        last_ny: Optional[float] = None
        format_retries = 0
        is_local_vlm = _is_local_or_lan_url(str(prof.get("base_url") or ""))
        cap_max_w = 960 if is_local_vlm else 1280
        jpeg_quality = 76 if is_local_vlm else 80

        step_idx = 0
        try:
            for step_idx in range(1, step_limit + 1):
                if self._stop_evt.is_set():
                    return

                mons = list_host_monitors()
                mon = next(
                    (m for m in mons if m["id"] == monitor_id),
                    next((m for m in mons if m["id"] >= 0), mons[0]),
                )

                self._emit_state(
                    step=step_idx,
                    state="thinking",
                    target_x=None,
                    target_y=None,
                    thought=f"第 {step_idx} 步：正在观察屏幕并思考下一步...",
                )

                shot_im = capture_monitor_pil(mon, max_width=cap_max_w)
                img_w, img_h = shot_im.size
                cur_ahash = _compute_image_ahash(shot_im)

                stuck_warning = ""
                if prev_ahash is not None and _hamming_distance(cur_ahash, prev_ahash) <= 2:
                    unchanged_streak += 1
                    if unchanged_streak >= 1 and prev_action_sig:
                        stuck_warning = (
                            "\n【系统反馈】：上一步操作执行后，屏幕画面几乎没有发生任何变化！"
                            "请检查是否需要双击图标、先点击激活输入框、换个准确位置，或改用快捷键 / open_app / open_url。"
                        )
                else:
                    unchanged_streak = 0
                prev_ahash = cur_ahash

                jpeg_buf = io.BytesIO()
                shot_im.save(jpeg_buf, format="JPEG", quality=jpeg_quality)
                jpeg_bytes = jpeg_buf.getvalue()

                sys_prompt = _build_system_prompt(os_name, img_w, img_h, coord_mode, confirm_sensitive)
                hist_block = (
                    "\n已执行的历史步骤：\n" + "\n".join(history_lines[-10:])
                    if history_lines
                    else "\n（当前为第 1 步，尚未执行任何动作）"
                )
                progress_line = (
                    f"当前执行第 {step_idx} 步。请持续观察并操作，直到目标真正完成，再输出 action='done'。"
                    if autonomous_completion
                    else f"当前进度：第 {step_idx} / {step_limit} 步。"
                )
                user_prompt = (
                    f"用户目标指令：{instruction}\n"
                    f"{progress_line}"
                    f"{hist_block}"
                    f"{stuck_warning}\n"
                    "请结合最新桌面截图决定下一步唯一动作。"
                )

                if self._stop_evt.is_set():
                    return

                raw_reply = self._call_vision_model(prof, sys_prompt, user_prompt, jpeg_bytes)
                if self._stop_evt.is_set():
                    return

                try:
                    parsed = _parse_agent_response(raw_reply)
                except ValueError as ve:
                    if format_retries < 2:
                        format_retries += 1
                        history_lines.append(
                            f"【系统格式纠错】：你上一次回复未能解析（{ve}）。请严格只输出一个包含 action 及必要字段（如 x, y）的 JSON 对象！"
                        )
                        continue
                    raise
                # A later malformed response should get its own recovery budget.
                # Do not let an isolated formatting error near the beginning of a
                # task permanently disable retries for all subsequent steps.
                format_retries = 0

                act = str(parsed.get("action") or "").strip().lower()
                thought = str(parsed.get("thought") or "").strip()[:140]

                # Terminal actions
                if act in ("done", "finish", "finished"):
                    summary = str(parsed.get("summary") or thought or "已完成指令").strip()
                    self._append_step_log(step_idx, thought or summary, f"完成：{summary}")
                    self._emit_state(
                        state="completed",
                        thought=summary,
                        last_action="done",
                        summary=summary,
                        target_x=None,
                        target_y=None,
                    )
                    return

                if act == "fail":
                    summary = str(parsed.get("summary") or thought or "无法完成当前指令").strip()
                    self._append_step_log(step_idx, thought, f"中止：{summary}")
                    self._emit_state(
                        state="error",
                        thought=summary,
                        error=summary,
                        summary=summary,
                        target_x=None,
                        target_y=None,
                    )
                    return

                if act == "ask_confirm":
                    question = str(
                        parsed.get("question") or thought or "AI 请求执行敏感操作，是否允许继续？"
                    ).strip()
                    tx, ty = None, None
                    if "x" in parsed and "y" in parsed:
                        tx, ty = _normalize_xy(parsed["x"], parsed["y"], img_w, img_h, coord_mode)
                    self._confirm_evt.clear()
                    self._confirm_approved = False
                    self._emit_state(
                        state="waiting_confirm",
                        thought=thought or question,
                        confirm_question=question,
                        target_x=tx,
                        target_y=ty,
                    )
                    # Wait up to 120 seconds for mobile user confirmation
                    if not self._confirm_evt.wait(timeout=120.0) or self._stop_evt.is_set():
                        if not self._stop_evt.is_set():
                            self._emit_state(
                                state="stopped",
                                summary="等待确认超时，已自动取消任务",
                                confirm_question="",
                            )
                        return
                    if not self._confirm_approved:
                        self._append_step_log(step_idx, question, "用户已拒绝执行")
                        self._emit_state(
                            state="stopped",
                            summary="你已取消该敏感操作",
                            confirm_question="",
                            target_x=None,
                            target_y=None,
                        )
                        return
                    self._emit_state(confirm_question="")
                    self._append_step_log(step_idx, question, "用户已确认放行")
                    history_lines.append(
                        f"Step {step_idx}: 已向用户请求确认（{question}），用户已批准，现在请直接执行该动作（不要再次重复 ask_confirm）。"
                    )
                    continue

                injector = self.remote_mgr.injector
                action_desc = act
                aim_x: Optional[float] = None
                aim_y: Optional[float] = None

                if act in ("click", "left_click", "double_click", "right_click", "move"):
                    semantic_target = act in ("click", "double_click", "right_click") and any(
                        str(parsed.get(key) or "").strip()
                        for key in ("selector", "target", "name", "role", "automation_id", "test_id")
                    )
                    if "x" in parsed and "y" in parsed and parsed["x"] is not None and parsed["y"] is not None:
                        nx, ny = _normalize_xy(parsed["x"], parsed["y"], img_w, img_h, coord_mode)
                    elif semantic_target:
                        # Semantic backends do not need a screenshot coordinate.  If
                        # they fail, the fallback block below will use the cursor or
                        # ask the model for coordinates before injecting a click.
                        nx, ny = None, None
                    elif last_nx is not None and last_ny is not None:
                        # Official Computer Use behavior: click/double_click without coordinates acts at current cursor
                        nx, ny = last_nx, last_ny
                    else:
                        cur_os = _query_os_cursor_norm(mon)
                        if cur_os is not None:
                            nx, ny = cur_os
                        elif format_retries < 2:
                            format_retries += 1
                            history_lines.append(
                                f"【系统格式纠错】：上一步你输出了 {act} 但缺少目标坐标 x 和 y！请重新输出包含整数 x 和 y 的 JSON。"
                            )
                            continue
                        else:
                            raise ValueError(f"模型输出 {act} 缺少坐标 x, y")

                    aim_x, aim_y = nx, ny
                    btn = str(parsed.get("button") or ("right" if act == "right_click" else "left")).lower()

                    # Pre-aim visual feedback on mobile WebRTC stage (0.18s)
                    self._emit_state(
                        state="aiming",
                        thought=thought or f"准备执行 {act}",
                        target_x=nx,
                        target_y=ny,
                    )
                    ui_action = "click" if act == "left_click" else act
                    ui_result = self.ui_executor.execute(ui_action, parsed, mon, nx, ny)
                    if ui_result.handled:
                        self._emit_state(state="acting", last_action=act)
                        label = {
                            "double_click": "双击",
                            "right_click": "右键点击",
                        }.get(act, "点击")
                        target_label = ui_result.detail or str(parsed.get("target") or parsed.get("name") or "语义控件")
                        action_desc = f"{label}「{target_label[:32]}」[{ui_result.backend}]"
                    else:
                        fallback_detail = ui_result.detail or "截图坐标回退"
                        if nx is None or ny is None:
                            cur_os = _query_os_cursor_norm(mon)
                            if cur_os is not None:
                                nx, ny = cur_os
                                aim_x, aim_y = nx, ny
                            elif format_retries < 2:
                                format_retries += 1
                                history_lines.append(
                                    f"【系统格式纠错】：语义定位失败，上一步 {act} 需要回退坐标 x 和 y，请重新输出坐标。"
                                )
                                continue
                            else:
                                raise ValueError(f"模型输出 {act} 缺少可执行的语义定位和坐标 x, y")
                        last_nx, last_ny = nx, ny
                        injector.inject_mouse(mon, {"a": "move", "x": nx, "y": ny, "b": "left"})
                        if not self._sleep_interruptible(0.18):
                            return

                        self._emit_state(state="acting", last_action=act)
                        if act == "double_click":
                            injector.inject_mouse(mon, {"a": "dblclick", "x": nx, "y": ny, "b": "left"})
                            action_desc = f"双击 ({int(nx * 100)}%, {int(ny * 100)}%) [{fallback_detail}]"
                        elif act == "move":
                            action_desc = f"移动光标至 ({int(nx * 100)}%, {int(ny * 100)}%) [{fallback_detail}]"
                        else:
                            injector.inject_mouse(mon, {"a": "click", "x": nx, "y": ny, "b": btn})
                            label = "右键点击" if btn == "right" else "点击"
                            action_desc = f"{label} ({int(nx * 100)}%, {int(ny * 100)}%) [{fallback_detail}]"

                elif act == "drag":
                    if "x" not in parsed or "y" not in parsed:
                        if format_retries < 2:
                            format_retries += 1
                            history_lines.append("【系统格式纠错】：drag 动作必须包含起点 x, y 和终点 to_x, to_y！")
                            continue
                        raise ValueError("模型输出 drag 缺少起点坐标 x, y")
                    nx1, ny1 = _normalize_xy(parsed["x"], parsed["y"], img_w, img_h, coord_mode)
                    tx_raw = parsed.get("to_x", parsed.get("end_x", parsed["x"]))
                    ty_raw = parsed.get("to_y", parsed.get("end_y", parsed["y"]))
                    nx2, ny2 = _normalize_xy(tx_raw, ty_raw, img_w, img_h, coord_mode)
                    last_nx, last_ny = nx2, ny2
                    aim_x, aim_y = nx2, ny2
                    self._emit_state(state="acting", thought=thought, target_x=nx1, target_y=ny1, last_action="drag")
                    injector.inject_drag(mon, nx1, ny1, nx2, ny2)
                    action_desc = f"拖拽 ({int(nx1 * 100)}%,{int(ny1 * 100)}%) → ({int(nx2 * 100)}%,{int(ny2 * 100)}%)"

                elif act == "scroll":
                    rx = parsed.get("x", img_w / 2 if coord_mode == "pixel" else 500)
                    ry = parsed.get("y", img_h / 2 if coord_mode == "pixel" else 500)
                    nx, ny = _normalize_xy(rx, ry, img_w, img_h, coord_mode)
                    aim_x, aim_y = nx, ny
                    direction = str(parsed.get("direction") or "down").lower()
                    amt = max(1, min(20, int(parsed.get("amount", 5))))
                    dy, dx = 0, 0
                    if direction == "down":
                        dy = -120 * amt
                    elif direction == "up":
                        dy = 120 * amt
                    elif direction == "right":
                        dx = 120 * amt
                    elif direction == "left":
                        dx = -120 * amt
                    self._emit_state(state="acting", thought=thought, target_x=nx, target_y=ny, last_action="scroll")
                    injector.inject_mouse(mon, {"a": "wheel", "x": nx, "y": ny, "dx": dx, "dy": dy})
                    dir_cn = {"down": "向下", "up": "向上", "left": "向左", "right": "向右"}.get(direction, direction)
                    action_desc = f"{dir_cn}滚动屏幕"

                elif act == "type":
                    txt = str(parsed.get("text") or "")
                    press_enter = bool(parsed.get("press_enter", False))
                    clear_first = bool(parsed.get("clear_first", False))
                    self._emit_state(state="acting", thought=thought, last_action="type")
                    ui_result = self.ui_executor.execute("type", parsed, mon)
                    if ui_result.handled:
                        action_desc = f"设置「{txt[:24]}」[{ui_result.backend}]"
                    else:
                        fallback_detail = ui_result.detail or "原生键盘回退"
                        if clear_first:
                            injector.inject_hotkey("ctrl_a")
                            time.sleep(0.05)
                            injector.inject_combo(["backspace"])
                            time.sleep(0.05)
                        if txt:
                            # Use instant clipboard paste for Chinese or >=2 char strings to bypass IME candidate popup issues
                            use_paste = len(txt) >= 2 or any(ord(ch) > 127 for ch in txt)
                            injector.inject_text(txt, via_clipboard_paste=use_paste)
                            time.sleep(0.08)
                        if press_enter:
                            injector.inject_combo(["enter"])
                        short_txt = txt[:24] + ("..." if len(txt) > 24 else "")
                        action_desc = f"输入「{short_txt}」" + (" 并回车" if press_enter else "") + f" [{fallback_detail}]"

                elif act in ("hotkey", "key", "keypress"):
                    raw_keys = parsed.get("keys") or parsed.get("key") or []
                    if isinstance(raw_keys, str):
                        keys = [k for k in re.split(r"[\s+\-]+", raw_keys.strip()) if k]
                    else:
                        keys = [str(k) for k in raw_keys if str(k).strip()]
                    self._emit_state(state="acting", thought=thought, last_action="hotkey")
                    injector.inject_combo(keys)
                    action_desc = f"快捷键 {' + '.join(k.upper() for k in keys)}"

                elif act == "open_url":
                    url = str(parsed.get("url") or "").strip()
                    if url and not re.match(r"^[a-zA-Z]+://", url):
                        url = "https://" + url
                    self._emit_state(state="acting", thought=thought, last_action="open_url")
                    if url:
                        if not self.ui_executor.navigate(url):
                            webbrowser.open(url)
                    action_desc = f"打开网页 {url[:38]}"

                elif act == "open_app":
                    app_name = str(parsed.get("app") or parsed.get("name") or "").strip()
                    self._emit_state(state="acting", thought=thought, last_action="open_app")
                    launched = self._launch_host_app(app_name)
                    if launched:
                        action_desc = f"启动应用「{app_name}」"
                    else:
                        action_desc = f"尝试直接启动「{app_name}」未命中，下一步请通过系统搜索或点击图标打开"

                elif act == "wait":
                    secs = max(0.5, min(8.0, float(parsed.get("seconds", 1.5))))
                    self._emit_state(state="acting", thought=thought or f"等待 {secs:.1f} 秒...", last_action="wait")
                    action_desc = f"等待 {secs:.1f} 秒"
                    if not self._sleep_interruptible(secs):
                        return

                else:
                    if format_retries < 2:
                        format_retries += 1
                        history_lines.append(
                            f"【系统格式纠错】：未知的 action='{act}'，请仅从 click, double_click, right_click, drag, scroll, type, hotkey, open_url, open_app, wait, ask_confirm, done, fail 中选择！"
                        )
                        continue
                    raise ValueError(f"未知的模型动作类型: {act}")

                prev_action_sig = f"{act}:{aim_x}:{aim_y}"
                self._append_step_log(step_idx, thought, action_desc, aim_x, aim_y)
                history_lines.append(f"Step {step_idx}: Thought={thought} | Executed={action_desc}")

                if not self._sleep_interruptible(step_delay_s):
                    return

            # The loop only reaches here when the runaway guard is exhausted.
            msg = f"AI 已达到安全保护上限 ({step_limit} 步)，但模型尚未返回完成状态。请检查当前画面后重试。"
            self._append_step_log(step_idx or 1, msg, "安全保护：达到操作步数上限")
            self._emit_state(state="completed", thought=msg, summary=msg, target_x=None, target_y=None)

        except Exception as exc:
            if not self._stop_evt.is_set():
                err_msg = str(exc)
                self._append_step_log(step_idx or 1, f"执行出错：{err_msg}", f"错误：{err_msg}")
                self._emit_state(
                    state="error",
                    error=err_msg,
                    thought=f"执行出错：{err_msg}",
                    summary=err_msg,
                    target_x=None,
                    target_y=None,
                )
        finally:
            release_ai_capture(self.remote_mgr.active_count)
