"""Measure a vision endpoint's preferred coordinate convention on a synthetic chart."""
from __future__ import annotations

import json
import math
import time
from dataclasses import dataclass

from PIL import Image, ImageDraw

from agent_context import _jpeg

LABELS = {"norm_1000": "0–1000", "pixel": "截图像素", "norm_1": "0–1"}
SIZE = (1600, 880)
MARKS = ((240, 176), (1280, 396), (720, 704))
PROBE = (
    "这是合成坐标测试图，禁止执行动作。按红、蓝、绿的顺序返回三个色块的中心点，原图 1600×880。"
    "使用你定位最准确的一种单位，整张图片从左上角起算，可选千分比 norm_1000、原图像素 pixel、"
    "比例小数 norm_1。只输出 JSON，points 是三个 [x,y] 数值对，不要解释。"
    '格式 {"coord_mode":"单位","points":[[x1,y1],[x2,y2],[x3,y3]]}'
)


def chart():
    im = Image.new("RGB", SIZE, "white")
    draw = ImageDraw.Draw(im)
    for (x, y), color in zip(MARKS, ("#ee1834", "#144be1", "#0caa47")):
        draw.rectangle((x-54, y-36, x+54, y+36), fill=color)
    return _jpeg(im)


@dataclass(frozen=True)
class Calibration:
    mode: str
    source: str
    error: float | None = None

    def describe(self):
        result = self.source + " · " + LABELS[self.mode]
        if self.error is not None:
            result += f" · 测试图最大单轴偏差 {self.error:.1%}"
        return result


def measure(raw):
    try:
        data = json.loads(raw.rsplit("</think>", 1)[-1].strip().removeprefix("```json").removesuffix("```").strip())
        points = data.get("points") if isinstance(data, dict) else None
        if not isinstance(points, list) or len(points) != len(MARKS):
            return None
        if any(not isinstance(p, list) or len(p) != 2 or
               any(type(v) not in (int, float) or not math.isfinite(v) for v in p) for p in points):
            return None
        # Trust the measured convention, never the model's unit label alone.
        fits = []
        for mode, scale in (("pixel", SIZE), ("norm_1000", (1000, 1000)), ("norm_1", (1, 1))):
            error = max(abs(p[i] / scale[i] - target[i] / SIZE[i])
                        for p, target in zip(points, MARKS) for i in (0, 1))
            if error <= .035:
                fits.append(Calibration(mode, "自动校准", error))
        return fits[0] if len(fits) == 1 else None
    except (ValueError, TypeError, AttributeError, OverflowError):
        return None


class CoordinateCalibration:
    def __init__(self):
        self.cache = {}

    def resolve(self, profile, predict):
        mode = str(profile.get("coord_mode") or "auto").strip().lower()
        if mode in LABELS:
            return Calibration(mode, "手动指定")
        if profile.get("protocol") == "ui_tars":
            return Calibration("norm_1000", "协议固定")
        key = tuple(profile.get(k) for k in ("id", "protocol", "base_url", "model"))
        cached = self.cache.get(key)
        if cached and cached[0] > time.monotonic():
            return cached[1]
        try:
            result = measure(predict(PROBE, chart()))
        except (OSError, RuntimeError, ValueError, TimeoutError):
            result = None
        # A transient outage must not pin a bad convention for the whole session.
        ttl = float("inf") if result else time.monotonic() + 300
        result = result or Calibration("norm_1000", "未通过校准，暂用相对坐标")
        if len(self.cache) >= 12:
            self.cache.pop(next(iter(self.cache)))
        self.cache[key] = (ttl, result)
        return result
