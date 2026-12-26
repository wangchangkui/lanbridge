import _paths  # noqa: F401
import json
import threading
import time
import unittest
from unittest.mock import Mock, patch

from PIL import Image

import lean_agent
from ai_agent import ComputerUseAgentManager, _build_default_config
from desktop_context import Desktop, Window
from screen_marks import Mark, _segments_from_words, detect_marks, find_mark
from wechat_skill import parse_wechat_send


class ExtractJsonTests(unittest.TestCase):
    def test_strips_think_fences_and_chatter(self):
        raw = '<think>看一下</think>好的：\n```json\n{"action":"click","mark":3,"thought":"点发送"}\n```'
        self.assertEqual(lean_agent.extract_json(raw)["mark"], 3)

    def test_takes_first_action_object(self):
        raw = '说明 {"note":1} 然后 {"action":"done","summary":"答案 {1}"} {"action":"click"}'
        self.assertEqual(lean_agent.extract_json(raw)["action"], "done")

    def test_rejects_missing_action(self):
        with self.assertRaises(ValueError):
            lean_agent.extract_json('{"thought":"x"}')

    def test_function_call_style_actions(self):
        self.assertEqual(lean_agent.extract_json('{"action":"click([3])"}')["mark"], 3)
        self.assertEqual(lean_agent.extract_json('{"action":"double_click(mark=7)"}')["mark"], "7")
        typed = lean_agent.extract_json('{"action":"type(\\"你好\\")"}')
        self.assertEqual((typed["action"], typed["text"]), ("type", "你好"))
        self.assertEqual(lean_agent.extract_json('{"action":"Click","target":"[12]"}')["mark"], 12)


class WeChatParseTests(unittest.TestCase):
    def test_common_phrasings(self):
        cases = {
            "给张三发微信说晚上一起吃饭": ("张三", "晚上一起吃饭"),
            "用微信给 文件传输助手 发消息：测试123": ("文件传输助手", "测试123"),
            "微信上跟李四说「明天见」": ("李四", "明天见"),
            "发微信给王五，内容是会议改到3点": ("王五", "会议改到3点"),
            "在微信给老婆发一条消息说我到家了。": ("老婆", "我到家了"),
            "帮我给张三发个微信，问他明天几点开会": ("张三", "明天几点开会？"),
            "打开微信给文件传输助手发送hello world": ("文件传输助手", "hello world"),
        }
        for text, expected in cases.items():
            with self.subTest(text=text):
                req = parse_wechat_send(text)
                self.assertIsNotNone(req)
                self.assertEqual((req.to, req.message), expected)

    def test_ignores_non_wechat_or_incomplete(self):
        self.assertIsNone(parse_wechat_send("给张三发邮件说你好"))
        self.assertIsNone(parse_wechat_send("打开微信"))


class SegmentTests(unittest.TestCase):
    def test_splits_columns_on_large_gaps(self):
        lines = [[["张三", 10, 10, 30, 14], ["12:30", 300, 10, 40, 14]],
                 [["发", 500, 400, 14, 14], ["送", 516, 400, 14, 14]]]
        segs = _segments_from_words(lines, 1.0)
        self.assertEqual([s[0] for s in segs], ["张三", "12:30", "发送"])

    def test_find_mark_prefers_exact(self):
        marks = [Mark(1, "张三丰", (0, 0, 1, 1)), Mark(2, "张三", (0, 0, 1, 1))]
        self.assertEqual(find_mark(marks, "张三").id, 2)

    def test_detect_marks_prioritizes_foreground_bottom_over_background(self):
        bg = [(f"背景{i}", (10, i * 2, 60, i * 2 + 12)) for i in range(180)]
        fg = [("顶部标题", (500, 420, 580, 440)), ("底部按钮", (500, 880, 580, 900))]
        with patch("screen_marks._ocr_windows", return_value=bg + fg), \
             patch("screen_marks.sys.platform", "win32"):
            marks = detect_marks(Image.new("RGB", (1000, 1000)), limit=40, front_box=(450, 400, 950, 950))
        texts = [m.text for m in marks]
        self.assertEqual(texts[:2], ["顶部标题", "底部按钮"])


class LeanLoopTests(unittest.TestCase):
    def setUp(self):
        self.config = _build_default_config()
        self.config["agent"]["engine"] = "lean"
        db = Mock()
        db.get_kv.side_effect = lambda key, default="": (
            "all" if key == "ai_operation_permission_v1" else json.dumps(self.config)
        )
        self.remote = Mock(active_count=0)
        self.manager = ComputerUseAgentManager(db, self.remote, Mock())
        self.manager._calibration.resolve(self.manager.get_active_profile(),
                                          lambda *_: '{"points":[[150,200],[800,450],[450,800]]}')
        self.manager._sleep_interruptible = Mock(return_value=True)
        self.model = Mock()
        self.manager._call_vision_model = self.model
        self.front = Window(1, 2, "Weixin.exe", rect=(0, 0, 1000, 500))
        frames = iter([Image.new("RGB", (1000, 1000), c) for c in ("white", "black") * 20])
        for name, value in (
            ("macos_has_screen_capture_access", {"return_value": True}),
            ("macos_has_accessibility_access", {"return_value": True}),
            ("list_host_monitors", {"return_value": [{"id": 0, "x": 0, "y": 0, "w": 1000, "h": 1000}]}),
            ("capture_monitor_pil", {"side_effect": lambda *a, **k: next(frames)}),
            ("read_desktop", {"return_value": Desktop(front=self.front)}),
            ("release_ai_capture", {"return_value": None}),
        ):
            p = patch("ai_agent." + name, **value)
            p.start()
            self.addCleanup(p.stop)
        for target, kwargs in (
            ("lean_agent.sys.platform", {"new": "win32"}),
            ("screen_marks.detect_marks", {"return_value": [Mark(1, "发送", (600, 900, 700, 940))]}),
            ("screen_marks.focused_input_mark", {"return_value": None}),
        ):
            p = patch(target, **kwargs)
            p.start()
            self.addCleanup(p.stop)

    def run_task(self, replies, instruction="点击发送"):
        self.model.side_effect = replies
        self.manager.start_task(instruction)
        self.manager._worker.join(5)
        self.assertFalse(self.manager._worker.is_alive())
        return self.manager.get_status()

    def test_unlimited_task_can_finish_past_40_and_200_steps(self):
        with patch("ai_agent.capture_monitor_pil", return_value=Image.new("RGB", (100, 100))):
            status = self.run_task(['{"action":"wait"}'] * 200 + ['{"action":"done"}'])
        self.assertEqual((status["state"], status["max_steps"], status["step"]), ("completed", 0, 201))

    def test_explicit_step_limit_still_stops_task(self):
        self.config["agent"]["max_steps"] = 2
        status = self.run_task(['{"action":"wait"}'] * 2 + ['{"action":"done"}'])
        self.assertEqual((status["state"], status["step"]), ("stopped", 2))
        self.assertEqual(self.model.call_count, 2)

    def test_reconnect_refreshes_screen_and_resets_budget_without_replaying_click(self):
        self.config["agent"]["max_steps"] = 2
        replies = [ConnectionRefusedError()] * 5 + ['{"action":"click","mark":1}']
        replies += [TimeoutError()] * 5 + ['{"action":"done"}']
        status = self.run_task(replies)
        self.assertEqual((status["state"], status["step"]), ("completed", 2))
        self.assertEqual(self.model.call_count, 12)
        self.assertNotEqual(self.model.call_args_list[0].args[3], self.model.call_args_list[1].args[3])
        delays = [c.args[0] for c in self.manager._sleep_interruptible.call_args_list]
        self.assertEqual(delays.count(30), 10)
        clicks = [c for c in self.remote.injector.inject_mouse.call_args_list if c.args[1]["a"] == "click"]
        self.assertEqual(len(clicks), 1)

    def test_stop_interrupts_reconnect_wait(self):
        waiting = threading.Event()

        def wait(seconds):
            waiting.set()
            return ComputerUseAgentManager._sleep_interruptible(self.manager, seconds)

        self.manager._sleep_interruptible.side_effect = wait
        self.model.side_effect = ConnectionResetError()
        self.manager.start_task("查看屏幕")
        try:
            self.assertTrue(waiting.wait(2))
            self.assertIn("1/5", self.manager.get_status()["thought"])
        finally:
            self.manager.stop_task()
            self.manager._worker.join(2)
        self.assertFalse(self.manager._worker.is_alive())
        self.assertEqual(self.manager.get_status()["state"], "stopped")
        self.assertEqual(self.model.call_count, 1)

    def test_mark_click_then_done_uses_one_call_per_step(self):
        status = self.run_task(['{"action":"click","mark":1,"thought":"点发送"}',
                                '{"action":"done","summary":"已发送"}'])
        self.assertEqual(status["state"], "completed")
        self.assertEqual(status["summary"], "已发送")
        self.assertEqual(self.model.call_count, 2)
        clicks = [c.args[1] for c in self.remote.injector.inject_mouse.call_args_list if c.args[1]["a"] == "click"]
        self.assertAlmostEqual(clicks[0]["x"], 0.65)
        self.assertAlmostEqual(clicks[0]["y"], 0.92)
        prompt = self.model.call_args_list[0].args[2]
        self.assertIn("[1] 发送", prompt)

    def test_scroll_without_target_uses_foreground_window(self):
        self.run_task(['{"action":"scroll","direction":"down","amount":2}', '{"action":"done","summary":"ok"}'])
        wheel = [c.args[1] for c in self.remote.injector.inject_mouse.call_args_list if c.args[1]["a"] == "wheel"][0]
        self.assertEqual((wheel["x"], wheel["y"], wheel["dy"]), (0.5, 0.25, -240))

    def test_consecutive_scrolls_keep_cross_screen_notes_without_false_ban(self):
        status = self.run_task([
            '{"action":"scroll","direction":"down","amount":4,"note":"首屏：项目介绍"}',
            '{"action":"scroll","direction":"down","amount":4,"note":"次屏：安装步骤"}',
            '{"action":"scroll","direction":"down","amount":4,"note":"末屏：常见问题"}',
            '{"action":"done","summary":"共三部分"}',
        ], instruction="总结整页")
        self.assertEqual(status["state"], "completed")
        last_prompt = self.model.call_args_list[3].args[2]
        self.assertNotIn("禁止再做", last_prompt)
        self.assertIn("首屏：项目介绍", last_prompt)
        self.assertIn("次屏：安装步骤", last_prompt)
        self.assertIn("末屏：常见问题", last_prompt)

    def test_scroll_oscillation_locks_and_stops_runaway_ping_pong(self):
        status = self.run_task([
            '{"action":"scroll","direction":"down","amount":4}',
            '{"action":"scroll","direction":"up","amount":4}',
            '{"action":"scroll","direction":"down","amount":4}',
            '{"action":"scroll","direction":"up","amount":4}',
            '{"action":"scroll","direction":"down","amount":4}',
            '{"action":"scroll","direction":"up","amount":4}',
        ], instruction="来回滚测试")
        self.assertEqual(status["state"], "stopped")
        self.assertLessEqual(status["step"], 6)
        wheels = [c for c in self.remote.injector.inject_mouse.call_args_list if c.args[1]["a"] == "wheel"]
        self.assertEqual(len(wheels), 4)

    def test_bad_output_is_retried_then_recovers(self):
        status = self.run_task(["我觉得应该点击", '{"action":"done","summary":"完成"}'])
        self.assertEqual(status["state"], "completed")

    def test_invalid_mark_is_fed_back_not_fatal(self):
        status = self.run_task(['{"action":"click","mark":99}', '{"action":"done","summary":"完成"}'])
        self.assertEqual(status["state"], "completed")
        self.assertIn("编号 99 不存在", self.model.call_args_list[1].args[2])

    def test_wechat_request_uses_deterministic_skill(self):
        with patch("lean_agent.WeChatSender") as sender:
            sender.return_value.send.return_value = (True, "已在微信发送给「张三」：晚上吃饭")
            status = self.run_task([], instruction="给张三发微信说晚上吃饭")
        sender.return_value.send.assert_called_once_with("张三", "晚上吃饭")
        self.assertEqual(status["state"], "completed")
        self.model.assert_not_called()

    def test_wechat_failure_falls_back_to_model(self):
        with patch("lean_agent.WeChatSender") as sender:
            sender.return_value.send.return_value = (False, "没有找到联系人「张三」")
            status = self.run_task(['{"action":"fail","summary":"联系人不存在"}'], instruction="给张三发微信说你好")
        self.assertEqual(status["state"], "error")
        self.assertIn("没有找到联系人", self.model.call_args.args[2])

    def test_wechat_asks_confirm_only_when_allow_all_disabled(self):
        self.manager._task_state["allow_all"] = False
        with patch("lean_agent.WeChatSender") as sender:
            sender.return_value.send.return_value = (True, "已在微信发送给「张三」：你好")
            snap = self.manager.start_task("给张三发微信说你好")
            for _ in range(40):
                st = self.manager.get_status()
                if st["state"] == "waiting_confirm":
                    break
                time.sleep(0.02)
            self.assertEqual(st["state"], "waiting_confirm")
            self.manager.resolve_confirmation(True, task_id=snap["task_id"], confirm_id=st["confirm_id"])
            self.manager._worker.join(3)
        self.assertEqual(self.manager.get_status()["state"], "completed")


if __name__ == "__main__":
    unittest.main()
