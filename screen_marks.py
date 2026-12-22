"""Set-of-Mark screen annotation: OCR text boxes become numbered targets for the model.

Weak local VLMs are far better at choosing "mark 17" from a numbered list than at
estimating pixel coordinates. On Windows we use the built-in Windows.Media.Ocr engine
through one persistent PowerShell worker (no extra runtime in the packaged exe). When
RapidOCR is importable (developer installs) it is used as a fallback.
"""
from __future__ import annotations

import base64
import json
import os
import queue
import re
import subprocess
import sys
import tempfile
import threading
import time
from dataclasses import dataclass
from typing import List, Optional, Sequence, Tuple

from PIL import Image, ImageDraw, ImageFont

_CJK = re.compile(r"[\u3000-\u303f\u4e00-\u9fff\uff00-\uffef]")
# Drop icon glyph noise such as "囗" / "0" / "·" while keeping real one-character labels.
_MEANINGFUL = re.compile(r"[A-Za-z]{2,}|\d{2,}|[\u4e00-\u9fff](?<!囗)|[A-Za-z]\d|\d[A-Za-z]")


@dataclass
class Mark:
    id: int
    text: str
    box: Tuple[int, int, int, int]  # left, top, right, bottom in screenshot pixels

    @property
    def center(self) -> Tuple[float, float]:
        l, t, r, b = self.box
        return (l + r) / 2.0, (t + b) / 2.0


_PS_SERVER = r"""
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
[Console]::InputEncoding = [System.Text.Encoding]::UTF8
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$asTaskGeneric = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
    $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'
})[0]
Function Await($WinRtTask, $ResultType) {
    $asTask = $asTaskGeneric.MakeGenericMethod($ResultType)
    $netTask = $asTask.Invoke($null, @($WinRtTask))
    $netTask.Wait(-1) | Out-Null
    $netTask.Result
}
[Windows.Storage.StorageFile,Windows.Storage,ContentType=WindowsRuntime] | Out-Null
[Windows.Graphics.Imaging.BitmapDecoder,Windows.Graphics.Imaging,ContentType=WindowsRuntime] | Out-Null
[Windows.Media.Ocr.OcrEngine,Windows.Media.Ocr,ContentType=WindowsRuntime] | Out-Null
[Windows.Globalization.Language,Windows.Globalization,ContentType=WindowsRuntime] | Out-Null
$engine = $null
foreach ($tag in @('zh-Hans-CN', 'zh-Hans', 'zh-CN')) {
    if (-not $engine) {
        try {
            $lang = [Windows.Globalization.Language]::new($tag)
            if ([Windows.Media.Ocr.OcrEngine]::IsLanguageSupported($lang)) {
                $engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromLanguage($lang)
            }
        } catch {}
    }
}
if (-not $engine) { $engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromUserProfileLanguages() }
if (-not $engine) { [Console]::Out.WriteLine('{"ready":false}'); exit 1 }
[Console]::Out.WriteLine('{"ready":true,"max":' + [Windows.Media.Ocr.OcrEngine]::MaxImageDimension + '}')
[Console]::Out.Flush()
while ($true) {
    $path = [Console]::In.ReadLine()
    if ($path -eq $null -or $path -eq 'exit') { break }
    try {
        $file = Await ([Windows.Storage.StorageFile]::GetFileFromPathAsync($path)) ([Windows.Storage.StorageFile])
        $stream = Await ($file.OpenAsync([Windows.Storage.FileAccessMode]::Read)) ([Windows.Storage.Streams.IRandomAccessStream])
        try {
            $decoder = Await ([Windows.Graphics.Imaging.BitmapDecoder]::CreateAsync($stream)) ([Windows.Graphics.Imaging.BitmapDecoder])
            $bitmap = Await ($decoder.GetSoftwareBitmapAsync()) ([Windows.Graphics.Imaging.SoftwareBitmap])
            $result = Await ($engine.RecognizeAsync($bitmap)) ([Windows.Media.Ocr.OcrResult])
            $lines = New-Object System.Collections.ArrayList
            foreach ($line in $result.Lines) {
                $words = New-Object System.Collections.ArrayList
                foreach ($w in $line.Words) {
                    $r = $w.BoundingRect
                    [void]$words.Add(@($w.Text, [int]$r.X, [int]$r.Y, [int]$r.Width, [int]$r.Height))
                }
                [void]$lines.Add($words)
            }
            [Console]::Out.WriteLine((ConvertTo-Json -InputObject @{ lines = $lines } -Depth 6 -Compress))
        } finally { $stream.Dispose() }
    } catch {
        [Console]::Out.WriteLine('{"error":' + (ConvertTo-Json -InputObject ([string]$_) -Compress) + '}')
    }
    [Console]::Out.Flush()
}
"""


class _WinOcrServer:
    """One long-lived PowerShell process; each request costs ~0.3-1 s instead of a fresh spawn."""

    def __init__(self):
        self._lock = threading.Lock()
        self._proc: Optional[subprocess.Popen] = None
        self._out: "queue.Queue[str]" = queue.Queue()
        self.max_dim = 2600
        self.failed = False

    def _reader(self, proc):
        for raw in iter(proc.stdout.readline, b""):
            self._out.put(raw.decode("utf-8", errors="replace").strip())
        self._out.put("")

    def _start(self):
        encoded = base64.b64encode(_PS_SERVER.encode("utf-16le")).decode("ascii")
        flags = getattr(subprocess, "CREATE_NO_WINDOW", 0x08000000)
        proc = subprocess.Popen(
            ["powershell", "-NoProfile", "-NonInteractive", "-EncodedCommand", encoded],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            creationflags=flags,
        )
        self._out = queue.Queue()
        threading.Thread(target=self._reader, args=(proc,), daemon=True, name="LanBridge-OCR").start()
        try:
            hello = json.loads(self._out.get(timeout=20) or "{}")
        except (queue.Empty, ValueError):
            hello = {}
        if not hello.get("ready"):
            proc.kill()
            raise RuntimeError("Windows OCR 引擎不可用")
        self.max_dim = int(hello.get("max") or 2600)
        self._proc = proc

    def recognize(self, path: str, timeout: float = 12.0):
        with self._lock:
            if self._proc is None or self._proc.poll() is not None:
                self._start()
            try:
                self._proc.stdin.write((path + "\n").encode("utf-8"))
                self._proc.stdin.flush()
                line = self._out.get(timeout=timeout)
            except Exception:
                self._kill()
                raise
            if not line:
                self._kill()
                raise RuntimeError("Windows OCR 进程已退出")
            data = json.loads(line)
            if "error" in data:
                raise RuntimeError(str(data["error"])[:200])
            return data.get("lines") or []

    def _kill(self):
        try:
            if self._proc:
                self._proc.kill()
        except Exception:
            pass
        self._proc = None


_WIN = _WinOcrServer()


def _join(words: Sequence[str]) -> str:
    out = ""
    for w in words:
        if out and not (_CJK.search(out[-1]) or _CJK.search(w[:1])):
            out += " "
        out += w
    return out


def _segments_from_words(lines, scale: float) -> List[Tuple[str, Tuple[int, int, int, int]]]:
    """Split OCR lines on large horizontal gaps so separate UI columns stay separate targets."""
    result = []
    for words in lines:
        if not words:
            continue
        if isinstance(words[0], str):  # single word serialized flat
            words = [words]
        words = sorted(words, key=lambda w: w[1])
        height = max(6, sorted(w[4] for w in words)[len(words) // 2])
        group = []
        for w in words:
            if group:
                prev = group[-1]
                gap = w[1] - (prev[1] + prev[3])
                if gap > height * 1.6:
                    result.append(group)
                    group = []
            group.append(w)
        if group:
            result.append(group)
    segments = []
    for group in result:
        text = _join([str(w[0]) for w in group]).strip()
        if not text:
            continue
        l = min(w[1] for w in group)
        t = min(w[2] for w in group)
        r = max(w[1] + w[3] for w in group)
        b = max(w[2] + w[4] for w in group)
        segments.append((text, (int(l / scale), int(t / scale), int(r / scale), int(b / scale))))
    return segments


def _ocr_windows(image: Image.Image, upscale: float = 1.5):
    # Windows OCR reads small 1x desktop UI text noticeably better after a 1.5x upscale
    # (same speed on a 2560x1440 screen), capped by the engine's MaxImageDimension.
    img = image.convert("RGB")
    limit = max(800, _WIN.max_dim - 8)
    scale = min(upscale, limit / float(max(img.size)))
    if abs(scale - 1.0) > 0.01:
        img = img.resize((int(img.width * scale), int(img.height * scale)), Image.Resampling.LANCZOS)
    fd, path = tempfile.mkstemp(prefix="lanbridge_marks_", suffix=".png")
    os.close(fd)
    try:
        img.save(path, format="PNG")
        lines = _WIN.recognize(path)
    finally:
        try:
            os.remove(path)
        except OSError:
            pass
    return _segments_from_words(lines, scale)


def _ocr_rapid(image: Image.Image):
    try:
        import numpy as np
        from ocr_tool import _get_rapid_ocr
    except Exception:
        return None
    engine = _get_rapid_ocr()
    if engine is None:
        return None
    res, _ = engine(np.array(image.convert("RGB")))
    segments = []
    for item in res or []:
        box, text = item[0], str(item[1] or "").strip()
        if not text:
            continue
        xs = [float(p[0]) for p in box]
        ys = [float(p[1]) for p in box]
        segments.append((text, (int(min(xs)), int(min(ys)), int(max(xs)), int(max(ys)))))
    return segments


def detect_marks(image: Image.Image, limit: int = 180, upscale: float = 1.5, front_box=None) -> List[Mark]:
    """Return numbered text targets in screenshot pixel space.
    Prioritizes the foreground window (and samples evenly if overflowing) so bottom items are never cut off."""
    segments = None
    if sys.platform == "win32" and not _WIN.failed:
        try:
            segments = _ocr_windows(image, upscale)
        except Exception:
            _WIN.failed = _WIN._proc is None and not segments
            segments = None
    if segments is None:
        try:
            segments = _ocr_rapid(image)
        except Exception:
            segments = None
    if not segments:
        return []
    # Reading order: top-to-bottom bands, then left-to-right.
    valid = []
    for text, box in segments:
        l, t, r, b = box
        if r - l < 4 or b - t < 4 or not _MEANINGFUL.search(text):
            continue
        valid.append((text[:40], box))
    valid.sort(key=lambda s: (round(s[1][1] / 12), s[1][0]))

    if front_box:
        fl, ft, fr, fb = front_box
        inside = [s for s in valid if fl <= (s[1][0] + s[1][2]) * 0.5 <= fr and ft <= (s[1][1] + s[1][3]) * 0.5 <= fb]
        outside = [s for s in valid if s not in inside]
        if len(inside) > limit:
            selected = [inside[i * len(inside) // limit] for i in range(limit)]
        else:
            bg_quota = max(0, min(30, limit - len(inside)))
            selected = inside + outside[:bg_quota]
    else:
        selected = [valid[i * len(valid) // limit] for i in range(limit)] if len(valid) > limit else valid

    return [Mark(idx + 1, text, box) for idx, (text, box) in enumerate(selected)]


def _font(size: int):
    for name in ("arialbd.ttf", "arial.ttf", "msyh.ttc", "DejaVuSans-Bold.ttf",
                 "/System/Library/Fonts/Helvetica.ttc"):
        try:
            return ImageFont.truetype(name, size)
        except Exception:
            continue
    return ImageFont.load_default()


_PALETTE = ((230, 25, 75), (0, 130, 200), (245, 130, 48), (60, 180, 75), (145, 30, 180), (0, 128, 128))


def annotate(model_image: Image.Image, marks: Sequence[Mark], scale: float) -> Image.Image:
    """Draw numbered boxes on the (already resized) model image. `scale` = model px / screen px."""
    if not marks:
        return model_image
    img = model_image.convert("RGB").copy()
    draw = ImageDraw.Draw(img)
    font = _font(max(11, int(13 * max(0.8, min(1.4, img.width / 1280)))))
    for m in marks:
        color = _PALETTE[m.id % len(_PALETTE)]
        l, t, r, b = (int(v * scale) for v in m.box)
        draw.rectangle((l - 1, t - 1, r + 1, b + 1), outline=color, width=1)
        label = str(m.id)
        tw = draw.textlength(label, font=font)
        th = font.size + 2
        lx, ly = max(0, l - 2), max(0, t - th)
        draw.rectangle((lx, ly, lx + tw + 4, ly + th), fill=color)
        draw.text((lx + 2, ly), label, fill=(255, 255, 255), font=font)
    return img


def marks_prompt(marks: Sequence[Mark], to_unit, limit: int = 160, front_box=None) -> str:
    """`to_unit(cx, cy)` converts a screenshot-pixel centre to the model's coordinate unit.
    Marks inside the foreground window are listed first; background text is clearly separated."""
    if not marks:
        return "（本轮未识别到文字标注，只能用 x,y 坐标）"

    def row(m):
        ux, uy = to_unit(*m.center)
        return f"[{m.id}] {m.text} @({int(ux)},{int(uy)})"

    if not front_box:
        return "\n".join(row(m) for m in marks[:limit])
    l, t, r, b = front_box
    inside = [m for m in marks if l <= m.center[0] <= r and t <= m.center[1] <= b]
    outside = [m for m in marks if m not in inside]
    lines = ["前台窗口内："] + [row(m) for m in inside[:limit]]
    rest = max(0, min(40, limit - len(inside)))
    if outside and rest:
        lines += ["其他区域（背景窗口、任务栏，通常与任务无关）："] + [row(m) for m in outside[:rest]]
    return "\n".join(lines)


def focused_input_mark(mon, shot_size, timeout: float = 0.8) -> Optional[Mark]:
    """Windows: the keyboard-focused text field as mark 0, so weak models know where `type` goes."""
    if sys.platform != "win32":
        return None
    result = []

    def probe():
        try:
            import uiautomation as auto
            with auto.UIAutomationInitializerInThread():
                ctrl = auto.GetFocusedControl()
                if not ctrl or ctrl.ControlTypeName not in ("EditControl", "DocumentControl", "ComboBoxControl"):
                    return
                rc = ctrl.BoundingRectangle
                result.append((ctrl.ControlTypeName, (rc.left, rc.top, rc.right, rc.bottom)))
        except Exception:
            return

    worker = threading.Thread(target=probe, daemon=True, name="LanBridge-FocusProbe")
    worker.start()
    worker.join(timeout)
    if not result:
        return None
    kind, (l, t, r, b) = result[0]
    sx = shot_size[0] / float(mon["w"])
    box = (int((l - mon["x"]) * sx), int((t - mon["y"]) * sx), int((r - mon["x"]) * sx), int((b - mon["y"]) * sx))
    box = (max(0, box[0]), max(0, box[1]), min(shot_size[0], box[2]), min(shot_size[1], box[3]))
    if box[2] - box[0] < 8 or box[3] - box[1] < 6:
        return None
    # Keep the label anchored on the field's first line, not the middle of a huge document.
    if box[3] - box[1] > 120:
        box = (box[0], box[1], box[2], box[1] + 60)
    return Mark(0, "当前输入焦点（文本框，可直接 type）", box)


def find_mark(marks: Sequence[Mark], text: str) -> Optional[Mark]:
    """Best mark whose text contains `text` (case-insensitive, spaces ignored)."""
    needle = re.sub(r"\s+", "", text or "").casefold()
    if not needle:
        return None
    exact = [m for m in marks if re.sub(r"\s+", "", m.text).casefold() == needle]
    if exact:
        return exact[0]
    partial = [m for m in marks if needle in re.sub(r"\s+", "", m.text).casefold()]
    return min(partial, key=lambda m: len(m.text)) if partial else None
