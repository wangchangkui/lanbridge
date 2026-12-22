"""Lean computer-use loop: one model call per step, short prompt, numbered OCR marks.

Design goals (see ai_control_diagnosis.md):
* exactly one model request per step (no reviewer / decider round trips);
* compact prompt a 3B-active local model can follow;
* click targets chosen by mark number instead of estimated coordinates;
* few hard stops: user stop, too many ineffective steps in a row, step limit;
  every other problem is written back into the history so the model can recover;
* deterministic skills (WeChat send) are used whenever the request matches.
"""
from __future__ import annotations

import json
import os
import re
import sys
import time
import urllib.parse
import webbrowser
from typing import Any, Dict, List, Optional, Tuple

from PIL import Image

import screen_marks
from freefall_gate import diff_score, thumbnail
from screen_marks import Mark, annotate, marks_prompt
from wechat_skill import WeChatSender, parse_wechat_send

LOCAL_IMAGE_SIDE = 1280
CLOUD_IMAGE_SIDE = 1600
DEFAULT_STEP_LIMIT = 40
MAX_NO_EFFECT = 6
MAX_BAD_OUTPUT = 3
CLICKS = ("click", "left_click", "double_click", "right_click")


def _normalize_action(obj: Dict[str, Any]) -> Dict[str, Any]:
    """Accept function-call style actions such as click([3]), click(mark=3), type("hi")."""
    action = str(obj.get("action") or "").strip()
    m = re.fullmatch(r"([A-Za-z_]+)\s*\((.*)\)", action, re.S)
    if not m:
        obj = dict(obj, action=action.lower())
        name, args = obj["action"], ""
    else:
        name, args = m.group(1).lower(), m.group(2).strip()
        obj = dict(obj, action=name)
    for key, val in re.findall(r"(\w+)\s*=\s*(\"[^\"]*\"|'[^']*'|\[[^\]]*\]|[^,\)]+)", args):
        val = val.strip().strip("\"'")
        obj.setdefault(key, val)
    if not re.search(r"\w+\s*=", args):
        num = re.fullmatch(r"\[?\s*(\d+)\s*\]?", args)
        if num:
            obj.setdefault("mark", int(num.group(1)))
        elif args and name in ("type", "input", "write"):
            obj.setdefault("text", args.strip("\"'"))
        elif args and name in ("hotkey", "key", "press"):
            obj.setdefault("keys", [k.strip("\"' ") for k in re.split(r"[,+]", args) if k.strip("\"' ")])
        elif args and name in ("open_app", "launch"):
            obj.setdefault("app", args.strip("\"'"))
    for key in ("target", "element", "id"):
        val = obj.get(key)
        if "mark" not in obj and isinstance(val, str) and re.fullmatch(r"\[?\s*\d+\s*\]?", val):
            obj["mark"] = int(re.sub(r"\D", "", val))
    return obj


def extract_json(raw: str) -> Dict[str, Any]:
    """Lenient: strip <think>, fences and chatter; take the first balanced JSON object."""
    text = (raw or "").strip()
    text = re.sub(r"(?is)<think>.*?</think>", "", text).strip()
    if text.lower().startswith("<think>"):
        raise ValueError("模型只输出了思考过程，没有给出动作")
    start = text.find("{")
    while start >= 0:
        depth, in_str, esc = 0, False, False
        for i in range(start, len(text)):
            ch = text[i]
            if in_str:
                if esc:
                    esc = False
                elif ch == "\\":
                    esc = True
                elif ch == '"':
                    in_str = False
            elif ch == '"':
                in_str = True
            elif ch == "{":
                depth += 1
            elif ch == "}":
                depth -= 1
                if depth == 0:
                    try:
                        obj = json.loads(text[start:i + 1])
                    except ValueError:
                        break
                    if isinstance(obj, dict) and isinstance(obj.get("action"), str):
                        return _normalize_action(obj)
                    break
        start = text.find("{", start + 1)
    raise ValueError("没有找到包含 action 的 JSON")


def _system_prompt(os_name: str, unit_desc: str) -> str:
    mod = "cmd" if os_name == "macOS" else "ctrl"
    return (
        f"你在操控用户的 {os_name} 电脑完成任务。每一步你会看到最新截图、带编号的文字标注列表和已执行的步骤。\n"
        "每次只输出一个 JSON 对象，不要输出其他文字。所有 JSON 都带 \"thought\"：一句话说明这一步要做什么。\n"
        "可用动作：\n"
        '{"action":"click","mark":12}  点击编号 12 的标注（首选）。没有合适编号时用 "x","y" 坐标\n'
        '{"action":"double_click","mark":12}  /  {"action":"right_click","mark":12}\n'
        '{"action":"type","text":"内容","mark":5,"enter":false}  输入文字：给出输入框的 mark 或 x,y 会自动先点击再输入（不需要单独点击）；省略则输入到当前焦点；enter=true 输入后回车\n'
        f'{{"action":"hotkey","keys":["{mod}","f"]}}  按快捷键\n'
        '{"action":"scroll","direction":"down","amount":3,"mark":8}  在标注 8 所在区域滚动 amount 格（1 格约 3 行），省略 mark 则滚动当前窗口\n'
        '{"action":"drag","x":100,"y":200,"to_x":300,"to_y":200}\n'
        '{"action":"open_app","app":"应用名"}  打开或切换到应用\n'
        '{"action":"open_url","url":"https://..."}\n'
        '{"action":"wechat_send","to":"联系人","message":"内容"}  用微信给联系人发消息（自动搜索联系人、发送并核对）\n'
        '{"action":"wait","seconds":2}\n'
        '{"action":"done","summary":"结果或问题的答案"}\n'
        '{"action":"fail","summary":"无法完成的原因"}\n'
        f"坐标单位：{unit_desc}。标注列表中 @(x,y) 是该标注中心，单位相同。\n"
        "规则：\n"
        "1. 先看截图和标注，确认当前状态，再决定一步。\n"
        "2. 上一步显示“画面无变化”说明没生效，换一种方法（换目标、用快捷键、先滚动找到目标）。\n"
        "3. 需要看更多内容时用 scroll，滚动后核对新内容。\n"
        "4. 问题能直接从屏幕回答，或任务已经完成，就立即 done，并把答案或结果写进 summary。\n"
        "5. 发微信消息直接用 wechat_send。\n"
        "6. 打开应用直接用 open_app，不要用 Win+R 或开始菜单。\n"
        "7. type 之前确认输入框属于目标窗口（看“前台窗口”），不要往无关窗口里输入或回车。"
    )


class LeanAgent:
    def __init__(self, mgr):
        self.m = mgr

    # ------------------------------------------------------------------ helpers
    def _log(self, step, text, nx=None, ny=None, kind="action"):
        self.m._append_step_log(step, text, nx, ny, kind=kind)

    def _ask(self, prof, system, prompt, jpeg, think=False):
        return self.m._interruptible_model(dict(prof, _read_timeout=110.0, _no_think=not think),
                                           system, prompt, jpeg)

    def _wechat(self, step, mon_lookup, capture, req) -> Tuple[bool, str]:
        if not self.m._confirm_action(step, f"即将通过微信发送给「{req.to}」：{req.message[:40]}，是否继续？"):
            import ai_agent as core
            raise core._TaskStopped()
        self.m._emit_state(state="acting", last_action="wechat_send",
                           thought=f"正在用微信给「{req.to}」发送消息")
        sender = WeChatSender(self.m.remote_mgr.injector, mon_lookup, capture, self.m._sleep_interruptible,
                              lambda text: self._log(step, "微信 · " + text, kind="observation"))
        try:
            return sender.send(req.to, req.message)
        except Exception as exc:  # environment issue: report, let the model decide
            return False, f"微信发送失败：{exc}"

    # ------------------------------------------------------------------ main loop
    def run(self, instruction: str, monitor_id: int, prof: Dict[str, Any], agent_cfg: Dict[str, Any]):
        import ai_agent as core
        from remote_control import physical_desktop_coordinates

        capture_monitor_pil = core.capture_monitor_pil
        list_host_monitors = core.list_host_monitors
        read_desktop = core.read_desktop

        m = self.m
        os_name = "macOS" if sys.platform == "darwin" else ("Windows" if sys.platform == "win32" else "Linux")
        configured = core._configured_step_limit(agent_cfg)
        step_limit = configured or DEFAULT_STEP_LIMIT
        delay = max(0.3, min(3.0, int(agent_cfg.get("step_delay_ms", 650)) / 1000.0))
        local = core._is_local_or_lan_url(str(prof.get("base_url") or ""))
        max_side = LOCAL_IMAGE_SIDE if local else CLOUD_IMAGE_SIDE
        injector = m.remote_mgr.injector
        history: List[str] = []
        no_effect = 0
        bad_output = 0
        launched = getattr(m, "_launched", set())

        def monitors():
            return list_host_monitors()

        def current_monitor():
            mon = next((x for x in list_host_monitors() if x["id"] == monitor_id), None)
            if mon is None:
                raise RuntimeError("选中的显示器已不可用，请重新选择屏幕")
            return mon

        with physical_desktop_coordinates():
            # Deterministic fast path for "给 X 发微信 ..." requests.
            req = parse_wechat_send(instruction) if sys.platform in ("win32", "darwin") else None
            if req:
                m._emit_state(step=1, state="acting", thought=f"识别为微信发消息：发给「{req.to}」")
                ok, detail = self._wechat(1, monitors, capture_monitor_pil, req)
                if ok:
                    self._log(1, detail, kind="completed")
                    m._emit_state(state="completed", thought=detail, summary=detail, last_action="done",
                                  target_x=None, target_y=None)
                    return
                self._log(1, detail, kind="retry")
                history.append(f"0. 尝试 wechat_send 给「{req.to}」→ {detail}")

            coord_mode = None
            for step in range(1, step_limit + 1):
                if m._stop_evt.is_set():
                    return
                m._next_step = step + 1
                mon = current_monitor()
                m._emit_state(step=step, state="thinking", thought="正在观察屏幕", target_x=None, target_y=None)

                if coord_mode is None:
                    def probe(prompt, chart):
                        m._emit_state(state="thinking", thought="正在校准模型坐标（仅首次）")
                        return m._interruptible_model(dict(prof, _read_only=True, _read_timeout=25.0),
                                                      "只测量图形位置，禁止执行操作。", prompt, chart)
                    try:
                        coord_mode = m._calibration.resolve(prof, probe).mode
                    except core._TaskStopped:
                        raise
                    except Exception:
                        coord_mode = core._infer_coord_mode(prof)

                shot = capture_monitor_pil(mon, max_width=mon["w"])
                front = read_desktop().front
                marks = screen_marks.detect_marks(shot)
                focus = screen_marks.focused_input_mark(mon, shot.size)
                if focus:
                    marks = [focus] + marks
                front_box = None
                if front and front.rect and not front.minimized:
                    fsx = shot.width / float(mon["w"])
                    l, t, r, b = front.rect
                    front_box = ((l - mon["x"]) * fsx, (t - mon["y"]) * fsx, (r - mon["x"]) * fsx, (b - mon["y"]) * fsx)
                ratio = min(1.0, max_side / float(max(shot.size)))
                model_img = shot.resize((max(1, int(shot.width * ratio)), max(1, int(shot.height * ratio))),
                                        Image.Resampling.LANCZOS) if ratio < 1.0 else shot.convert("RGB")
                img_w, img_h = model_img.size
                model_img = annotate(model_img, marks, ratio)
                buf = __import__("io").BytesIO()
                model_img.save(buf, format="JPEG", quality=82)
                jpeg = buf.getvalue()
                m._remember_frame("screen", jpeg, monitor_id=mon.get("id", 0))

                if coord_mode == "pixel":
                    unit_desc = f"截图像素，左上角(0,0)，右下角({img_w - 1},{img_h - 1})"
                    to_unit = lambda cx, cy: (cx * ratio, cy * ratio)  # noqa: E731
                elif coord_mode == "norm_1":
                    unit_desc = "0 到 1 的小数，左上角(0,0)，右下角(1,1)"
                    to_unit = lambda cx, cy: (cx / shot.width * 1000, cy / shot.height * 1000)  # noqa: E731
                else:
                    unit_desc = "0 到 1000 的千分比整数，左上角(0,0)，右下角(1000,1000)"
                    to_unit = lambda cx, cy: (cx / shot.width * 1000, cy / shot.height * 1000)  # noqa: E731
                if coord_mode == "norm_1":
                    # Present marks in thousandths for readability but keep the declared unit honest.
                    unit_desc = "0 到 1000 的千分比整数，左上角(0,0)，右下角(1000,1000)"
                    coord_mode = "norm_1000"

                front_desc = ""
                if front:
                    front_desc = front.product or front.app
                recent = history[-8:]
                loop_hint = ""
                sigs = [re.sub(r"\d+%", lambda mm: f"{round(int(mm.group()[:-1]) / 5) * 5}%",
                               re.sub(r"^\d+\.\s*", "", h).split(" → ")[0]) for h in recent]
                repeated = sorted({s for s in sigs if sigs.count(s) >= 2})
                if repeated:
                    loop_hint = ("注意：以下操作已经重复做过，没有推进任务，禁止再做，直接执行任务的下一个环节"
                                 "（例如需要输入文字就直接用 type）：" + "；".join(repeated[:4]) + "\n")
                user_prompt = (
                    f"{getattr(m, '_past', '') or ''}{getattr(m, '_guide_hint', '') or ''}"
                    f"任务：{instruction}\n"
                    f"前台窗口：{front_desc or '未知'}\n"
                    f"已执行步骤（最近 8 步）：\n" + ("\n".join(recent) or "（还没有执行任何步骤）") + "\n"
                    f"{loop_hint}"
                    f"当前第 {step} 步。截图中的文字标注：\n{marks_prompt(marks, to_unit, front_box=front_box)}\n"
                    "请输出下一步的 JSON。"
                )

                m._emit_state(state="thinking", thought=f"模型思考中（第 {step} 步）")
                started = time.monotonic()
                try:
                    raw = self._ask(prof, _system_prompt(os_name, unit_desc), user_prompt, jpeg,
                                    think=bool(agent_cfg.get("thinking")))
                    if os.environ.get("LANBRIDGE_AGENT_TRACE"):
                        with open(os.environ["LANBRIDGE_AGENT_TRACE"], "a", encoding="utf-8") as fh:
                            fh.write(json.dumps({"step": step, "prompt": user_prompt, "raw": raw},
                                                ensure_ascii=False) + "\n")
                    act = extract_json(raw)
                    bad_output = 0
                except core._TaskStopped:
                    raise
                except (ValueError, core.ModelOutputError) as exc:
                    bad_output += 1
                    try:
                        from desktop_context import Desktop
                        m._record_model_output(step, {}, Desktop(front=front), started, (img_w, img_h),
                                               mon, coord_mode, ((None, None), None), m._private_turn,
                                               error=str(exc), planning="精简回路 + OCR 标注")
                    except Exception:
                        pass
                    self._log(step, f"模型输出无法解析（{exc}），重试 {bad_output}/{MAX_BAD_OUTPUT}", kind="retry")
                    history.append(f"{step}. 上一次输出格式错误：必须只输出一个 JSON 对象")
                    if bad_output >= MAX_BAD_OUTPUT:
                        raise RuntimeError("模型连续多次没有按格式输出动作，请换用视觉能力更强的模型")
                    continue
                elapsed = time.monotonic() - started

                action = str(act.get("action") or "").strip().lower()
                thought = str(act.get("thought") or "").strip()[:120]
                try:
                    desc, nx, ny, terminal = self._execute(step, action, act, mon, shot, marks, img_w, img_h,
                                                           coord_mode, front, launched, monitors,
                                                           capture_monitor_pil, injector, core)
                except core._TaskStopped:
                    raise
                except Exception as exc:
                    try:
                        from desktop_context import Desktop
                        m._record_model_output(step, act, Desktop(front=front), started, (img_w, img_h),
                                               mon, coord_mode, ((None, None), None), m._private_turn,
                                               error=str(exc), planning=f"精简回路 · {len(marks)} 个标注")
                    except Exception:
                        pass
                    desc, nx, ny, terminal = f"{action} 执行失败：{exc}", None, None, None
                    self._log(step, desc, kind="retry")
                    history.append(f"{step}. {desc}")
                    continue

                try:
                    from desktop_context import Desktop
                    pts = ((nx, ny), None) if nx is not None and ny is not None else ((None, None), None)
                    m._record_model_output(step, act, Desktop(front=front), started, (img_w, img_h),
                                           mon, coord_mode, pts, m._private_turn,
                                           planning=f"精简回路 · {len(marks)} 个标注")
                except core._TaskStopped:
                    raise
                except Exception:
                    pass

                if terminal == "done":
                    summary = str(act.get("summary") or thought or "任务已完成").strip()
                    self._log(step, summary, kind="completed")
                    m._emit_state(state="completed", thought=summary, summary=summary, last_action="done",
                                  target_x=None, target_y=None)
                    return
                if terminal == "fail":
                    summary = str(act.get("summary") or thought or "无法完成").strip()
                    self._log(step, summary, kind="error")
                    m._emit_state(state="error", thought=summary, error=summary, summary=summary,
                                  target_x=None, target_y=None)
                    return
                if terminal == "skill_done":
                    self._log(step, desc, kind="completed")
                    m._emit_state(state="completed", thought=desc, summary=desc, last_action="done",
                                  target_x=None, target_y=None)
                    return

                label = f"{thought} · {desc}" if thought else desc
                self._log(step, f"{label} · {elapsed:.1f}s", nx, ny)
                hint = core.guide_step(action, act)
                if hint and not m._private_turn and getattr(m, "_guide_steps", [])[-1:] != [hint]:
                    m._guide_steps.append(hint)

                # Let the UI settle, then measure whether the action did anything visible.
                wait_s = float(act.get("seconds") or 1.5) if action == "wait" else delay
                if not m._sleep_interruptible(max(0.3, min(8.0, wait_s))):
                    return
                after = capture_monitor_pil(mon, max_width=mon["w"])
                changed = self._changed(shot, after, mon, front)
                if action == "wait" or changed or terminal == "info":
                    no_effect = 0
                else:
                    no_effect += 1
                effect = "画面有变化" if changed else "画面无变化"
                if not changed and action in CLICKS:
                    effect = "画面无明显变化（如果点的是输入框，这是正常的，下一步直接 type）"
                new_front = read_desktop().front
                new_desc = (new_front.product or new_front.app) if new_front else ""
                if new_desc and new_desc != front_desc:
                    effect += f"，前台变为「{new_desc}」"
                history.append(f"{step}. {desc} → {effect}")
                if no_effect >= MAX_NO_EFFECT:
                    msg = f"连续 {MAX_NO_EFFECT} 步操作后画面都没有变化，已停止。请检查目标窗口或换个说法"
                    self._log(step, msg, kind="stopped")
                    m._emit_state(state="stopped", thought=msg, summary=msg, target_x=None, target_y=None)
                    return

        msg = f"已执行 {step_limit} 步，模型仍未确认完成，已停止"
        self._log(step_limit, msg, kind="stopped")
        m._emit_state(state="stopped", thought=msg, summary=msg, target_x=None, target_y=None)

    # ------------------------------------------------------------------ actions
    @staticmethod
    def _changed(before, after, mon, front) -> bool:
        """Count clearly changed pixels at ~960 px width: catches typed text and small menus,
        ignores the blinking caret."""
        from PIL import ImageChops
        if after.size != before.size:
            after = after.resize(before.size)
        w = min(960, before.width)
        h = max(1, int(before.height * w / before.width))
        a = before.convert("L").resize((w, h), Image.Resampling.BILINEAR)
        b = after.convert("L").resize((w, h), Image.Resampling.BILINEAR)
        diff = ImageChops.difference(a, b).point(lambda v: 255 if v > 30 else 0)
        return diff.histogram()[255] >= 40
    def _target(self, act, marks: List[Mark], shot, img_w, img_h, coord_mode, core) -> Tuple[Optional[float], Optional[float], str]:
        mark_id = act.get("mark", act.get("id", act.get("element")))
        if mark_id is not None and str(mark_id).strip().lstrip("[").rstrip("]").isdigit():
            mid = int(str(mark_id).strip().lstrip("[").rstrip("]"))
            mk = next((x for x in marks if x.id == mid), None)
            if mk is None:
                raise ValueError(f"编号 {mid} 不存在，请使用本轮列表中的编号")
            cx, cy = mk.center
            return cx / shot.width, cy / shot.height, f"「{mk.text}」"
        obj = core._normalize_proposal(dict(act))
        if obj.get("x") is None or obj.get("y") is None:
            return None, None, ""
        nx, ny = core._normalize_xy(obj["x"], obj["y"], img_w, img_h, coord_mode)
        return nx, ny, f"({nx:.0%}, {ny:.0%})"

    def _window_center(self, front, mon):
        if front and front.rect and not front.minimized:
            l, t, r, b = front.rect
            l, t = max(l, mon["x"]), max(t, mon["y"])
            r, b = min(r, mon["x"] + mon["w"]), min(b, mon["y"] + mon["h"])
            if r > l and b > t:
                return ((l + r) / 2 - mon["x"]) / mon["w"], ((t + b) / 2 - mon["y"]) / mon["h"]
        return 0.5, 0.5

    def _execute(self, step, action, act, mon, shot, marks, img_w, img_h, coord_mode, front, launched,
                 monitors, capture, injector, core):
        """Returns (description, nx, ny, terminal) where terminal is None/'done'/'fail'/'skill_done'/'info'."""
        m = self.m
        if action in ("done", "finish", "finished", "answer"):
            return "", None, None, "done"
        if action == "fail":
            return "", None, None, "fail"

        if action in CLICKS:
            nx, ny, label = self._target(act, marks, shot, img_w, img_h, coord_mode, core)
            if nx is None:
                raise ValueError("缺少 mark 或 x,y")
            m._emit_state(state="acting", last_action=action, target_x=nx, target_y=ny,
                          thought=str(act.get("thought") or "")[:120])
            injector.inject_mouse(mon, {"a": "move", "x": nx, "y": ny, "b": "left"})
            m._sleep_interruptible(0.08)
            if action == "double_click":
                injector.inject_mouse(mon, {"a": "dblclick", "x": nx, "y": ny, "b": "left"})
                return f"双击{label}", nx, ny, None
            btn = "right" if action == "right_click" or str(act.get("button") or "") == "right" else "left"
            injector.inject_mouse(mon, {"a": "click", "x": nx, "y": ny, "b": btn})
            return f"{'右键' if btn == 'right' else ''}点击{label}", nx, ny, None

        if action in ("type", "input", "write"):
            text = str(act.get("text") or act.get("content") or "")
            nx, ny, label = self._target(act, marks, shot, img_w, img_h, coord_mode, core)
            m._emit_state(state="acting", last_action="type", target_x=nx, target_y=ny)
            if nx is not None:
                injector.inject_mouse(mon, {"a": "click", "x": nx, "y": ny, "b": "left"})
                m._sleep_interruptible(0.2)
            if act.get("clear") or act.get("clear_first"):
                injector.inject_combo(["cmd" if sys.platform == "darwin" else "ctrl", "a"])
                injector.inject_combo(["backspace"])
            if text:
                injector.inject_text(text, via_clipboard_paste=len(text) > 1 or any(ord(c) > 127 for c in text))
            submit = bool(act.get("enter") or act.get("press_enter") or act.get("submit"))
            if submit:
                m._sleep_interruptible(0.15)
                injector.inject_combo(["enter"])
            where = f"在{label}" if label else ""
            return f"{where}输入 {len(text)} 个字符{'并回车' if submit else ''}", nx, ny, None

        if action in ("hotkey", "key", "keypress", "press"):
            raw = act.get("keys") or act.get("key") or []
            keys = [k for k in re.split(r"[\s+]+", raw.strip()) if k] if isinstance(raw, str) else \
                [str(k) for k in raw if str(k).strip()]
            if not keys:
                raise ValueError("缺少 keys")
            m._emit_state(state="acting", last_action="hotkey")
            injector.inject_combo(keys)
            return "按键 " + "+".join(k.upper() for k in keys), None, None, None

        if action == "scroll":
            direction = str(act.get("direction") or "down").lower()
            try:
                amount = int(float(act.get("amount") or 3))
            except (TypeError, ValueError):
                amount = 3
            amount = max(1, min(15, amount))
            nx, ny, label = self._target(act, marks, shot, img_w, img_h, coord_mode, core)
            if nx is None:
                nx, ny = self._window_center(front, mon)
                label = "当前窗口"
            dy = {"down": -120, "up": 120}.get(direction, 0) * amount
            dx = {"right": 120, "left": -120}.get(direction, 0) * amount
            if not dx and not dy:
                raise ValueError("direction 只能是 up/down/left/right")
            m._emit_state(state="acting", last_action="scroll", target_x=nx, target_y=ny)
            injector.inject_mouse(mon, {"a": "wheel", "x": nx, "y": ny, "dx": dx, "dy": dy})
            cn = {"down": "向下", "up": "向上", "left": "向左", "right": "向右"}[direction]
            return f"在{label}{cn}滚动 {amount} 格", nx, ny, None

        if action == "drag":
            obj = core._normalize_proposal(dict(act))
            x1, y1 = core._normalize_xy(obj["x"], obj["y"], img_w, img_h, coord_mode)
            x2, y2 = core._normalize_xy(obj["to_x"], obj["to_y"], img_w, img_h, coord_mode)
            m._emit_state(state="acting", last_action="drag", target_x=x1, target_y=y1)
            injector.inject_drag(mon, x1, y1, x2, y2)
            return f"拖拽 ({x1:.0%},{y1:.0%}) → ({x2:.0%},{y2:.0%})", x2, y2, None

        if action in ("open_app", "focus_window", "launch"):
            import ai_agent
            name = str(act.get("app") or act.get("name") or "").strip()
            if not name:
                raise ValueError("缺少 app")
            m._emit_state(state="acting", last_action="open_app", thought=f"打开「{name}」")
            from desktop_context import app_key
            key = app_key(name)

            def raise_window(win):
                if sys.platform == "win32":
                    from wechat_skill import _force_foreground
                    for _ in range(3):
                        if _force_foreground(win.handle):
                            return True
                        m._sleep_interruptible(0.3)
                    return False
                from desktop_context import focus_window
                return focus_window(win)

            now = ai_agent.read_desktop()
            if now.front and now.front.matches(key):
                return f"「{name}」已在前台", None, None, None
            existing = [w for w in now.background if w.matches(key) and not w.hidden]
            if existing:
                ok = raise_window(existing[0])
                m._sleep_interruptible(0.4)
                return (f"已切换到「{name}」" if ok else f"「{name}」已打开但无法切到前台"), None, None, None
            if key in launched:
                return f"「{name}」已经启动过，请在画面中查找它的窗口", None, None, None
            launched.add(key)
            if not m._launch_host_app(name):
                return f"没有找到应用「{name}」，请换个名称或从开始菜单搜索", None, None, None
            # Wait for the launched window and bring it to the front so the next step sees it.
            for _ in range(24):
                if not m._sleep_interruptible(0.3):
                    break
                now = ai_agent.read_desktop()
                if now.front and now.front.matches(key):
                    return f"已启动「{name}」并在前台", None, None, None
                cands = [w for w in now.background if w.matches(key) and not w.hidden]
                if cands and raise_window(cands[0]):
                    return f"已启动「{name}」并切到前台", None, None, None
            return f"已请求启动「{name}」，窗口尚未出现", None, None, None

        if action == "open_url":
            url = str(act.get("url") or "").strip()
            if url and not urllib.parse.urlsplit(url).scheme:
                url = "https://" + url
            dest = urllib.parse.urlsplit(url)
            if dest.scheme not in ("http", "https") or not dest.hostname:
                raise ValueError("只能打开 http/https 网址")
            m._emit_state(state="acting", last_action="open_url")
            if not m.ui_executor.navigate(url):
                webbrowser.open(url)
            m._sleep_interruptible(1.5)
            return f"打开网页 {dest.hostname}", None, None, None

        if action == "wechat_send":
            to = str(act.get("to") or act.get("contact") or "").strip()
            message = str(act.get("message") or act.get("text") or "").strip()
            if not to or not message:
                raise ValueError("wechat_send 需要 to 和 message")
            from wechat_skill import WeChatRequest
            ok, detail = self._wechat(step, monitors, capture, WeChatRequest(to, message))
            if ok:
                return detail, None, None, "skill_done"
            return detail, None, None, "info"

        if action == "wait":
            secs = max(0.5, min(8.0, float(act.get("seconds") or 1.5)))
            m._emit_state(state="acting", last_action="wait", thought=f"等待 {secs:.1f} 秒")
            return f"等待 {secs:.1f} 秒", None, None, None

        if action == "move":
            nx, ny, label = self._target(act, marks, shot, img_w, img_h, coord_mode, core)
            if nx is None:
                raise ValueError("缺少 mark 或 x,y")
            injector.inject_mouse(mon, {"a": "move", "x": nx, "y": ny, "b": "left"})
            return f"移动鼠标到{label}", nx, ny, None

        raise ValueError(f"不支持的动作「{action}」，请从动作列表中选择")
