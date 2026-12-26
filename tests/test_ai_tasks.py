import _paths  # noqa: F401
import io
import json
import tempfile
import threading
import time
import unittest
import urllib.error
from unittest.mock import Mock, call, patch

from PIL import Image

from ai_agent import ComputerUseAgentManager, _build_default_config, _parse_agent_response
from db import Database
from desktop_context import Desktop, Window
from ui_automation import UIActionResult
from windows_apps import AppEntry


class AgentTaskTests(unittest.TestCase):
    """Exercise the real worker and status path without touching the host desktop."""

    def setUp(self):
        self.config = _build_default_config()
        # These scripted actions do not include independent read-only verdicts.
        self.config["decision_profile_id"] = "local"
        # These fixtures exercise the classic verified loop; the lean loop has its own tests.
        self.config["agent"]["engine"] = "classic"
        db = Mock()
        db.get_kv.side_effect = lambda *_: json.dumps(self.config)
        self.remote = Mock(active_count=0)
        self.bus = Mock()
        self.manager = ComputerUseAgentManager(db, self.remote, self.bus)
        # Most fixtures script only the task replies. Exercise the real warm cache,
        # keeping the synthetic chart request in the dedicated calibration tests.
        self.manager._calibration.resolve(self.manager.get_active_profile(), lambda *_:
            '{"points":[[150,200],[800,450],[450,800]]}')
        self.uia = Mock()
        self.manager.ui_executor.windows._uia = self.uia
        self.manager.ui_executor.browser.execute = Mock(return_value=UIActionResult(False))
        self.manager.ui_executor.macos.execute = Mock(return_value=UIActionResult(False))
        self.manager._sleep_interruptible = Mock(return_value=True)
        self.model = Mock()
        self.manager._call_vision_model = self.model
        self.manager._launch_host_app = Mock(return_value=True)
        resolver = patch("ai_agent.resolve_app", return_value=None)
        self.resolve_app = resolver.start()
        self.addCleanup(resolver.stop)
        for name, value in (("observe_desktop", Desktop()), ("read_desktop", Desktop()),
                            ("foreground_matches", True), ("focus_window", True)):
            mock = patch("ai_agent." + name, return_value=value)
            setattr(self, name, mock.start())
            self.addCleanup(mock.stop)
        for name, value in (
            ("macos_has_screen_capture_access", True),
            ("macos_has_accessibility_access", True),
            ("list_host_monitors", [{"id": 0, "x": 0, "y": 0, "w": 100, "h": 100}]),
            ("capture_monitor_pil", Image.new("RGB", (100, 100))),
            ("release_ai_capture", None),
        ):
            mock = patch("ai_agent." + name, return_value=value)
            mock.start()
            self.addCleanup(mock.stop)

    def run_task(self, actions, instruction="测试任务", *, session=""):
        self.model.side_effect = [json.dumps(a) if isinstance(a, dict) else a for a in actions]
        self.manager.start_task(instruction, session=session)
        self.manager._worker.join(3)
        self.assertFalse(self.manager._worker.is_alive())
        return self.manager.get_status()

    def test_frame_log_matches_exact_model_inputs_even_after_failure(self):
        session = "a" * 32
        task = self.run_task([
            dict(action="inspect", x=500, y=500, question="读数"), dict(reading="42"),
            dict(action="click", x=500, y=500, aim="目标"), dict(found=False),
            dict(action="fail", summary="未能确认目标"),
        ], session=session)
        self.assertEqual(task["state"], "error")
        frames, tid = task["frames"], task["task_id"]
        self.assertEqual(set(frames), {"1", "2", "3"})
        self.assertNotIn("frames", self.manager.get_status(session="b" * 32))
        self.assertNotIn("base64", json.dumps(task))
        self.assertEqual(frames["2"]["areas"], ((0, 0, 100, 100),))
        for i, (step, kind) in enumerate([(1, "screen"), (1, "detail"), (2, "screen"),
                                           (2, "review"), (3, "screen")]):
            rev = frames[str(step)][kind]
            self.assertEqual(self.manager.get_frame(session, tid, step, kind, rev),
                             self.model.call_args_list[i].args[3])
            self.assertIsNone(self.manager.get_frame("b" * 32, tid, step, kind, rev))
            self.assertIsNone(self.manager.get_frame(session, tid, step, kind, rev + 1))
        self.run_task([dict(action="done")], session=session)
        self.assertIsNone(self.manager.get_frame(session, tid, 1, "screen", frames["1"]["screen"]))
        self.assertEqual(set(self.manager.get_status()["frames"]), {"1"})
        self.manager.control("clear", session, "")
        self.assertEqual(self.manager.get_status()["frames"], {})

    def test_no_unowned_or_password_focused_frames(self):
        self.assertFalse(self.run_task([dict(action="done")])["frames"])
        session = "c" * 32
        self.assertFalse(self.run_task([dict(action="done")], "查看密码", session=session)["frames"])
        self.manager.control("full_text_on", session, "")
        self.observe_desktop.return_value = Desktop(focus="密码框")
        self.assertFalse(self.run_task([dict(action="done")], session=session)["frames"])

    def test_chat_followup_is_private_and_new_chat_forgets_history(self):
        self.run_task([dict(action="done", summary="预约在星期五")], "查日历")
        second = self.run_task([dict(action="done", summary="下午两点")], "那几点呢")
        self.assertIn("预约在星期五", self.model.call_args.args[2])
        self.assertEqual([m["role"] for m in second["messages"]], ["user", "assistant"] * 2)
        other = self.manager.get_status(session="other")
        self.assertEqual((other["messages"], other["instruction"], other["model_log"]), ([], "", []))
        self.manager.control("clear", "", "")
        self.run_task([dict(action="done")], "新问题")
        self.assertNotIn("预约在星期五", self.model.call_args.args[2])

    def test_correction_invalidates_slow_reply_even_after_resume(self):
        started, release = threading.Event(), threading.Event()

        def pending(_profile, _system, prompt, _image):
            if "换成蓝色" in prompt:
                return '{"action":"done","summary":"已选蓝色"}'
            started.set()
            release.wait(4)
            return '{"action":"hotkey","keys":["enter"]}'

        self.model.side_effect = pending
        tid = self.manager.start_task("选择红色", session="phone")["task_id"]
        try:
            self.assertTrue(started.wait(2))
            with self.assertRaises(RuntimeError):
                self.manager.control("pause", "other", tid)
            with self.assertRaises(RuntimeError):
                self.manager.control("pause", "phone", "stale")
            paused = self.manager.control("pause", "phone", tid)
            self.assertEqual(paused["state"], "paused")
            self.manager.control("steer", "phone", tid, text="换成蓝色")
            self.manager._worker.join(2)
            status = self.manager.get_status()
            self.assertEqual(status["summary"], "已选蓝色")
            self.assertEqual(status["messages"][-2]["text"], "换成蓝色")
            self.assertIn("换成蓝色", status["guide_goal"])
            self.assertEqual(len(status["model_log"]), 1)
        finally:
            release.set()
            self.manager.stop_task()
            self.manager._worker.join(2)
        self.remote.injector.inject_combo.assert_not_called()

    def test_paused_confirmation_is_invalid_on_resume(self):
        self.model.side_effect = ['{"action":"ask_confirm","question":"是否继续？"}', '{"action":"done"}']
        waiting = threading.Event()
        self.bus.publish.side_effect = lambda *_: waiting.set() if self.manager.get_status()["state"] == "waiting_confirm" else None
        tid = self.manager.start_task("测试确认")["task_id"]
        try:
            self.assertTrue(waiting.wait(2))
            cid = self.manager.get_status()["confirm_id"]
            self.manager.control("pause", "", tid)
            with self.assertRaises(RuntimeError):
                self.manager.resolve_confirmation(True, task_id=tid, confirm_id=cid)
            self.manager.control("resume", "", tid)
            self.manager._worker.join(2)
            self.assertEqual(self.manager.get_status()["state"], "completed")
            self.assertEqual(self.model.call_count, 2)
        finally:
            self.manager.stop_task()
            self.manager._worker.join(2)

    @patch("ai_agent.sys.platform", "win32")
    def test_scroll_and_browser_shortcuts_need_no_model_and_check_focus(self):
        self.config["active_profile_id"] = "prof_openai_cloud"  # no key
        self.read_desktop.return_value = Desktop(Window(1, 4, "chrome.exe"))
        self.assertTrue(self.run_task([], "往下滚")["local_command"])
        self.assertEqual(self.remote.injector.inject_mouse.call_args.args[1]["dy"], -360)
        self.run_task([], "再来一点")
        self.assertEqual(self.remote.injector.inject_mouse.call_args.args[1]["dy"], -120)
        self.read_desktop.return_value = Desktop(Window(2, 4, "chrome.exe"))
        self.assertEqual(self.run_task([], "再来一点")["state"], "error")
        self.assertEqual(self.remote.injector.inject_mouse.call_count, 2)
        self.run_task([], "下一个标签页")
        self.remote.injector.inject_combo.assert_called_once_with(["ctrl", "tab"])
        self.read_desktop.return_value = Desktop(Window(3, 4, "Editor"))
        self.assertEqual(self.run_task([], "刷新网页")["state"], "error")
        self.model.assert_not_called()

    def test_manual_experience_persists_and_never_replays_input(self):
        with tempfile.TemporaryDirectory() as path:
            self.manager.db = Database(path)
            self.manager._save_raw_config(self.config)
            done = self.run_task([dict(action="type", text="private-input"), dict(action="done")])
            self.assertTrue(done["savable"])
            with self.assertRaises(ValueError):
                self.manager.control("save", "", done["task_id"], name="示例", text="输入密码")
            status = self.manager.control("save", "", done["task_id"], name="示例", text="打开文档")
            guide = status["guides"][0]
            self.assertNotIn("private-input", json.dumps(guide))
            self.assertIn("检查输入焦点", guide["steps"])
            host = ComputerUseAgentManager(self.manager.db, self.remote, self.bus)
            self.assertEqual(host.get_status()["guides"], [guide])
            self.assertFalse(host.get_status(session="other")["guides"])
            with self.assertRaises(ValueError):
                host.start_task("查看文档", session="other", guide_id=guide["id"])
            self.model.side_effect = ['{"action":"done"}']
            self.remote.injector.reset_mock()
            self.manager.start_task("查看文档", guide_id=guide["id"])
            self.manager._worker.join(2)
            self.assertIn("检查输入焦点", self.model.call_args.args[2])
            self.assertFalse(self.remote.injector.mock_calls)
            self.assertFalse(self.manager.control("delete", "", "", guide_id=guide["id"])["guides"])

    def test_full_dialog_preserves_original_and_keeps_legacy_clients_masked(self):
        from agent_dialog import FULL_TEXT_KEY
        with tempfile.TemporaryDirectory() as path:
            self.manager.db = db = Database(path)
            owner = "a" * 32
            self.assertFalse(self.manager.get_status(session=owner)["full_text"])
            self.manager.control("full_text_on", owner, "")
            instruction = "查找密码管理器\nhttps://example.org/items?tag=art"
            answer = "密码管理器已打开"
            self.model.side_effect = [json.dumps(dict(action="done", summary=answer)), '{"action":"done"}']
            tid = self.manager.start_task(instruction, session=owner)["task_id"]
            self.manager._worker.join(2)
            snap = self.manager.get_status(session=owner)
            self.assertEqual([m["text"] for m in snap["messages"]], [instruction, answer])
            self.assertTrue(snap["savable"])
            self.assertNotIn(instruction, str(self.manager.get_status(session="b" * 32)))
            self.assertFalse(ComputerUseAgentManager(db, self.remote, None).get_status(session="b" * 32)["full_text"])
            self.assertTrue(ComputerUseAgentManager(db, self.remote, None).get_status(session=owner)["full_text"])
            saved = self.manager.control("save", owner, tid, text="查找密码管理器", name="管理器")
            self.assertEqual(saved["guides"][0]["goal"], "查找密码管理器")
            self.manager.start_task("然后呢", session=owner)
            self.manager._worker.join(2)
            self.assertIn("https://example.org/items?tag=art", self.model.call_args.args[2])
            self.assertIn(answer, self.model.call_args.args[2])
            masked = self.manager.control("full_text_off", owner, "")
            self.assertEqual((masked["messages"], masked["guides"], masked["instruction"]), ([], [], ""))
            db.set_kv(FULL_TEXT_KEY, "on")
            restarted = ComputerUseAgentManager(db, self.remote, None)
            self.assertFalse(restarted.get_status(session=owner)["full_text"])
            self.assertTrue(restarted.get_status(session="b" * 32)["full_text"])
            self.assertFalse(restarted.get_status(session="")["full_text"])

    def test_filter_still_masks_both_directions_by_default(self):
        task = self.run_task([dict(action="done", summary="测试内容")], "查找密码管理器")
        self.assertEqual([m["text"] for m in task["messages"]], ["（敏感内容已隐藏）", "（敏感任务已结束）"])
        self.assertFalse(task["savable"])

    def test_watch_is_optional_and_does_not_send_samples_to_model(self):
        actions = [dict(action="wait", seconds=.5), dict(action="done")]
        result = self.run_task(actions)
        self.assertGreater(result["watch_frames"], 0)
        self.assertEqual(self.model.call_count, 2)
        self.manager.control("watch_off", "", "")
        self.assertEqual(self.run_task(actions)["watch_frames"], 0)
        self.assertTrue(self.manager.get_status(session="elsewhere")["watch_enabled"])

    def test_review_model_only_reads_crop_and_failure_falls_back(self):
        self.config["review_profile_id"] = "prof_openai_cloud"
        self.config["profiles"][1]["api_key"] = "test-key"
        inspect = dict(action="inspect", x=50, y=50, question="显示多少")
        done = dict(action="done")
        task = self.run_task([inspect, TimeoutError(), {"reading": "42"}, done])
        self.assertEqual(task["state"], "completed")
        self.assertEqual([c.args[0]["model"] for c in self.model.call_args_list],
                         ["qwen4-vl", "gpt-4o", "qwen4-vl", "qwen4-vl"])
        self.assertIn("42", self.model.call_args.args[2])
        self.assertNotIn("test-key", str(task))
        self.manager.control("review_off", "", "")
        self.model.reset_mock()
        self.run_task([inspect, {"reading": "99"}, done])
        self.assertTrue(all(c.args[0]["model"] == "qwen4-vl" for c in self.model.call_args_list))

    def test_legacy_profile_autonomous_and_full_history(self):
        self.config["agent"]["max_steps"] = 15
        task = self.run_task([{"action": "wait"}] * 35 + [{"action": "done", "summary": "已到达目标"}])
        self.assertEqual((task["state"], task["max_steps"], task["step"]), ("completed", 0, 36))
        self.assertEqual([e["step"] for e in task["steps_log"]], list(range(1, 37)))
        self.assertNotIn("/ 15", self.model.call_args.args[2])
        self.assertEqual(task["steps_log"][-1]["kind"], "completed")

    def test_control_search_returns_current_ref_and_never_replays_old_coordinates(self):
        front = Window(12, 4, "Inventory.exe")
        item = dict(ref="w7-33", role="checkbox", scope="Order 72", target="Select")
        verified = Desktop(front, controls=[dict(item, ref="w9-1", checked=True)])
        self.observe_desktop.side_effect = [Desktop(front), Desktop(front, controls=[dict(item, checked=False)]),
                                            verified, verified]
        execute = self.manager.ui_executor.execute = Mock(return_value=UIActionResult(True, "windows-uia"))
        task = self.run_task([
            {"action": "find_control", "keyword": "Order 72", "offset": 40},
            {"action": "click", "ref": "w7-33", "checked": True, "x": 75, "y": 90},
            {"action": "click", "ref": "w7-33", "x": 75, "y": 90},
            {"action": "done", "observation": "Order 72 处于选中状态"},
        ])
        self.assertEqual(task["state"], "completed")
        query = self.observe_desktop.call_args_list[1].kwargs
        self.assertEqual((query["keyword"], query["offset"]), ("Order 72", 40))
        execute.assert_called_once()
        self.assertEqual(execute.call_args.args[1]["scope"], "Order 72")
        self.assertEqual(execute.call_args.args[3:5], (None, None))
        self.remote.injector.inject_mouse.assert_not_called()

    def test_destructive_control_by_ref_requires_approval(self):
        self.observe_desktop.return_value = Desktop(Window(7, 2, "Inventory.exe"),
            controls=[dict(ref="w1-3", target="删除", role="button")])
        self.manager._confirm_action = Mock(return_value=False)
        self.manager.ui_executor.execute = Mock()
        self.run_task([{"action": "click", "ref": "w1-3", "x": 100, "y": 100}])
        self.manager._confirm_action.assert_called_once()
        self.assertIn("删除", self.manager._confirm_action.call_args.args[1])
        self.manager.ui_executor.execute.assert_not_called()
        self.remote.injector.inject_mouse.assert_not_called()

    def test_host_permission_survives_completion_until_revoked(self):
        self.manager.set_permission("", True)
        self.manager._confirm_action = Mock(return_value=False)
        task = self.run_task([
            {"action": "ask_confirm", "question": "允许删除？"},
            {"action": "hotkey", "keys": ["delete"]},
            {"action": "done"},
        ], "删除测试项")
        self.assertEqual(task["state"], "completed")
        self.assertTrue(task["allow_all"])
        self.assertIn("全部允许", self.model.call_args.args[1])
        self.assertEqual(task["steps_log"][0]["kind"], "permission")
        self.manager._confirm_action.assert_not_called()
        self.remote.injector.inject_combo.assert_called_once_with(["delete"])
        task = self.run_task([{"action": "hotkey", "keys": ["delete"]}, {"action": "done"}])
        self.manager._confirm_action.assert_not_called()
        self.assertEqual(self.remote.injector.inject_combo.call_count, 2)
        self.manager.set_permission(task["task_id"], False)
        self.run_task([{"action": "hotkey", "keys": ["delete"], "allow_all": True}])
        self.manager._confirm_action.assert_called_once()
        self.assertEqual(self.remote.injector.inject_combo.call_count, 2)

    def test_permission_persists_after_host_restart_and_can_be_revoked_while_idle(self):
        with tempfile.TemporaryDirectory() as folder:
            def open_host():
                return ComputerUseAgentManager(Database(folder), self.remote, self.bus)

            initial = open_host()
            self.assertFalse(initial.get_status()["allow_all"])
            initial.set_permission("", True)
            restarted = open_host()
            self.assertTrue(restarted.get_status()["allow_all"])
            restarted.set_permission("", False)
            self.assertFalse(open_host().get_status()["allow_all"])

    def test_permission_requires_explicit_boolean_and_successful_storage(self):
        with self.assertRaises(ValueError):
            self.manager.set_permission("", "false")
        self.manager.db.set_kv.side_effect = OSError("read-only database")
        with self.assertRaises(OSError):
            self.manager.set_permission("", True)
        self.assertFalse(self.manager.get_status()["allow_all"])

    def test_allow_all_preserves_send_once_and_window_checks(self):
        self.manager.set_permission("", True)
        self.observe_desktop.return_value = Desktop(Window(7, 2, "TeamChat"))
        self.manager._confirm_action = Mock(return_value=False)
        task = self.run_task([
            {"action": "type", "purpose": "draft", "text": "hello"},
            {"action": "hotkey", "keys": ["enter"]},
            {"action": "hotkey", "keys": ["enter"]},
        ], "回复 Alex")
        self.assertIn("重复发送", task["error"])
        self.assertTrue(task["allow_all"])
        self.manager._confirm_action.assert_not_called()
        self.remote.injector.inject_combo.assert_called_once_with(["enter"])

    def test_permission_change_while_waiting_rejects_stale_approval(self):
        ready = threading.Event()
        self.model.side_effect = [json.dumps(a) for a in [
            {"action": "ask_confirm", "question": "允许操作？"},
            {"action": "hotkey", "keys": ["delete"]}, {"action": "done"},
        ]]
        self.bus.publish.side_effect = lambda *_: (
            ready.set() if self.manager.get_status()["state"] == "waiting_confirm" else None)
        task = self.manager.start_task("测试")
        try:
            self.assertTrue(ready.wait(2))
            pending = self.manager.get_status()
            tid = task["task_id"]
            with self.assertRaises(RuntimeError):
                self.manager.set_permission("wrong", True, pending["confirm_id"])
            with self.assertRaises(RuntimeError):
                self.manager.set_permission(tid, True, "old")
            with self.assertRaises(RuntimeError):
                self.manager.resolve_confirmation(True, task_id=tid, confirm_id="old")
            self.assertFalse(self.manager.get_status()["allow_all"])
            self.manager.set_permission(tid, True, pending["confirm_id"])
            self.manager._worker.join(2)
            self.assertEqual(self.manager.get_status()["state"], "completed")
            self.remote.injector.inject_combo.assert_called_once_with(["delete"])
            self.assertTrue(self.manager.get_status()["allow_all"])
        finally:
            self.manager.stop_task()
            self.manager._worker.join(2)

    def test_permission_revocation_during_model_call_invalidates_action(self):
        def request(*_):
            task = self.manager.get_status()
            if task["step"] == 1:
                self.manager.set_permission(task["task_id"], False)
                return '{"action":"hotkey","keys":["delete"]}'
            return '{"action":"done"}'
        self.model.side_effect = request
        self.manager.set_permission("", True)
        self.manager.start_task("测试")
        self.manager._worker.join(2)
        self.remote.injector.inject_combo.assert_not_called()
        self.assertEqual(self.manager.get_status()["state"], "completed")
        self.assertIn("等待用户手机端确认", self.model.call_args.args[1])

    def test_repeated_auto_confirmation_cannot_loop_without_an_action(self):
        self.manager.set_permission("", True)
        task = self.run_task([{"action": "ask_confirm"}] * 3)
        self.assertEqual(task["state"], "error")
        self.assertIn("反复请求确认", task["error"])
        self.assertTrue(task["allow_all"])
        self.assertFalse(self.remote.injector.mock_calls)

    def test_navigation_rejects_local_file_schemes(self):
        with patch("ai_agent.webbrowser.open") as launch:
            task = self.run_task([{"action": "open_url", "url": "file:///sample.txt"}])
        self.assertEqual(task["state"], "error")
        launch.assert_not_called()

    def test_findings_earlier_actions_and_failures_survive_23_steps(self):
        self.observe_desktop.side_effect = [Desktop()] + [Desktop(Window(5, 8, "Inventory"))] * 25
        task = self.run_task([
            {"action": "open_app", "app": "Inventory", "expected": "显示库存清单"},
            {"action": "wait", "observation": "看到清单", "finding": "配件库存为 428"},
            {"action": "click", "x": 1001, "y": 0},
        ] + [{"action": "wait"}] * 20 + [{"action": "done", "observation": "库存清单显示 428"}])
        self.assertEqual(task["state"], "completed")
        prompt = self.model.call_args.args[2]
        for phrase in ("Inventory", "显示库存清单", "看到清单", "配件库存为 428", "已拦截无效坐标", "#23"):
            self.assertIn(phrase, prompt)
        self.assertFalse(any("428" in e["action"] for e in task["steps_log"]))
        self.run_task([{"action": "done"}])
        self.assertNotIn("配件库存", self.model.call_args.args[2])

    def test_unique_readings_continue_past_step_17_without_host_input(self):
        actions = []
        for i in range(1, 19):
            actions.extend([dict(action="inspect", x=500, y=500, question=f"查看第{i}项"),
                            dict(reading=f"结果 {i}")])
        actions.append(dict(action="done", summary="已核对 18 项"))
        task = self.run_task(actions)
        self.assertEqual((task["state"], task["step"]), ("completed",19))
        self.assertIn("结果 18",self.model.call_args.args[2])
        self.assertNotIn("结果 18", str(task["steps_log"]))
        self.assertFalse(self.remote.injector.mock_calls)

    def test_search_recovery_restores_the_full_tree_and_clicks_only_when_requested(self):
        button = dict(ref="w10-2",role="button",target="Overview")
        self.observe_desktop.side_effect = [
            Desktop(), Desktop(), Desktop(), Desktop(controls=[button]), Desktop(focus="Details")]
        execute = self.manager.ui_executor.execute = Mock(return_value=UIActionResult(True,"windows-uia"))
        task = self.run_task([dict(action="find_control",keyword="Summary",role="button")]*3 + [
            dict(action="click",ref="w10-2",expected="详情出现"),dict(action="done",observation="详情已出现")])
        self.assertEqual(task["state"], "completed", task["error"])
        self.assertEqual([c.kwargs["keyword"] for c in self.observe_desktop.call_args_list],
                         ["","Summary","button","",""])
        self.assertIn("已取消重复筛选",str(task["steps_log"]))
        self.assertIn("请换方法",self.model.call_args_list[2].args[2])
        execute.assert_called_once()
        self.assertEqual(execute.call_args.args[1]["ref"],"w10-2")
        self.assertFalse(self.remote.injector.mock_calls)

    def test_same_reads_pause_and_resume_without_restarting_or_clicking(self):
        paused = threading.Event()
        self.bus.publish.side_effect = lambda *_: paused.set() if self.manager.get_status()["state"] == "paused" else None
        history = [dict(action="recall", keyword="没有这个结果")] * 5
        self.model.side_effect = [json.dumps(a) for a in history+[dict(action="done",summary="已核对")]]
        tid = self.manager.start_task("核对记录")["task_id"]
        try:
            self.assertTrue(paused.wait(2))
            task = self.manager.get_status()
            self.assertIn("没有新记录",task["thought"])
            self.assertEqual(self.model.call_count,5)
            self.manager.control("resume","",tid)
            self.manager._worker.join(2)
            task = self.manager.get_status()
            self.assertEqual((task["task_id"],task["state"],task["step"]),(tid,"completed",6))
            self.assertFalse(self.remote.injector.mock_calls)
        finally:
            self.manager.stop_task()
            self.manager._worker.join(2)

    def test_switching_lookup_types_makes_progress_when_results_are_new(self):
        self.observe_desktop.side_effect = [Desktop(),Desktop(),Desktop(),Desktop(controls=[
            dict(ref="w2-1",target="Info",role="tab")]),Desktop(),Desktop(),Desktop()]
        task = self.run_task([
            dict(action="inspect", x=300,y=500), dict(reading="42"),
            dict(action="recall",keyword="42"),
            dict(action="find_control",keyword="Info"),
            dict(action="inspect", x=500,y=500), dict(reading="43"),
            dict(action="recall",keyword="43"),
            dict(action="find_control",keyword="详情"),
            dict(action="done",summary="看完了")])
        self.assertEqual(task["state"],"completed",task["error"])
        self.assertIn("查控件返回 1 项",str(task["steps_log"]))
        self.assertFalse(self.remote.injector.mock_calls)

    def test_inspect_is_read_only_and_next_decision_uses_whole_screen(self):
        frame = Image.new("RGB", (1920, 1080))
        with patch("ai_agent.capture_monitor_pil", return_value=frame) as capture:
            task = self.run_task([
                {"action": "inspect", "x": 150, "y": 100, "question": "金额是多少"},
                {"reading": "42.50"},
                {"action": "recall", "keyword": "42.50"},
                {"action": "done"},
            ])
        self.assertEqual(task["state"], "completed")
        self.assertEqual(capture.call_count, 3)
        sizes = [Image.open(io.BytesIO(c.args[3])).size for c in self.model.call_args_list]
        self.assertEqual(sizes, [(1920, 1080), (1280, 800), (1920, 1080), (1920, 1080)])
        self.assertIn("42.50", self.model.call_args.args[2])
        self.assertFalse(any("42.50" in e["action"] for e in task["steps_log"]))
        self.assertIn("已查回", task["steps_log"][1]["action"])
        self.assertFalse(self.remote.injector.mock_calls)

    def test_inspect_cannot_dispatch_actions_or_read_a_password_field(self):
        task = self.run_task([
            {"action": "inspect", "x": 100, "y": 100},
            {"action": "click", "x": 150, "y": 150},
            {"action": "done"},
        ])
        self.assertIn("未能核实", task["steps_log"][0]["action"])
        self.assertFalse(self.remote.injector.mock_calls)
        self.observe_desktop.return_value = Desktop(focus="密码框")
        task = self.run_task([{"action": "inspect", "x": 100, "y": 100}, {"action": "done"}])
        self.assertEqual(task["state"], "completed")
        self.assertIn("避开密码框", task["steps_log"][0]["action"])

    def test_model_size_rejection_reuses_capture_without_replaying_input(self):
        self.manager.control("watch_off", "", "")
        with patch("ai_agent.capture_monitor_pil", return_value=Image.new("RGB", (1920, 1080))) as capture:
            task = self.run_task([
                RuntimeError("模型接口返回 HTTP 413: request too large"),
                {"action": "hotkey", "keys": ["tab"]},
                {"action": "done"},
            ])
        self.assertEqual(task["state"], "completed")
        self.assertEqual(capture.call_count, 2)
        self.remote.injector.inject_combo.assert_called_once_with(["tab"])
        sizes = [Image.open(io.BytesIO(c.args[3])).size for c in self.model.call_args_list]
        self.assertEqual(sizes, [(1920, 1080), (960, 540), (960, 540)])

    def test_unlimited_task_can_finish_past_200_steps(self):
        task = self.run_task([{"action": "wait"}] * 200 + [{"action": "done"}])
        self.assertEqual((task["state"], task["max_steps"], task["step"]), ("completed", 0, 201))

    def test_limit_is_not_completion(self):
        self.config["agent"]["max_steps"] = 3
        task = self.run_task([{"action": "wait"}] * 3)
        self.assertEqual(task["state"], "stopped")
        self.assertEqual(task["steps_log"][-1]["kind"], "stopped")

    def test_model_outage_stops_only_after_five_retries(self):
        task = self.run_task([urllib.error.URLError("offline")] * 6)
        self.assertEqual((task["state"], task["step"]), ("error", 1))
        self.assertIn("已重试 5 次", task["error"])
        self.assertEqual(self.manager._sleep_interruptible.call_args_list, [call(30)] * 5)
        self.assertEqual(self.model.call_count, 6)
        self.assertFalse(self.remote.injector.mock_calls)

    def test_http_outage_then_broken_stream_discards_partial_action(self):
        self.manager._call_vision_model = ComputerUseAgentManager._call_vision_model.__get__(self.manager)
        partial = b'data: {"choices":[{"delta":{"content":"{\\"action\\":\\"click\\"}"}}]}\n\n'
        done = json.dumps({"choices": [{"message": {"content": '{"action":"done"}'}}]}).encode()

        def response(body, mime):
            resp = io.BytesIO(body)
            resp.headers = Mock()
            resp.headers.get_content_type.return_value = mime
            return resp

        opener = Mock()
        opener.open.side_effect = [
            urllib.error.HTTPError("url", 503, "busy", {}, io.BytesIO()),
            urllib.error.URLError("offline"),
            response(partial, "text/event-stream"),
            response(done, "application/json"),
        ]
        with patch("ai_agent.urllib.request.build_opener", return_value=opener):
            task = self.run_task([])
        self.assertEqual((task["state"], task["step"]), ("completed", 1))
        self.assertEqual(self.manager._sleep_interruptible.call_args_list, [call(30)] * 3)
        self.assertFalse(self.remote.injector.mock_calls)

    def test_bad_api_credentials_are_not_retried(self):
        task = self.run_task([urllib.error.HTTPError("url", 401, "unauthorized", {}, io.BytesIO())])
        self.assertEqual(task["state"], "error")
        self.manager._sleep_interruptible.assert_not_called()

    def test_no_implicit_success_for_prose_or_unknown_actions(self):
        task = self.run_task(["继续尝试", {"action": "bad"}, {"action": "bad"}])
        self.assertEqual(task["state"], "error")
        self.assertEqual([e["kind"] for e in task["steps_log"]], ["retry", "retry", "error"])

    def test_repeated_action_on_unchanged_screen_stops(self):
        task = self.run_task([{"action": "hotkey", "keys": ["tab"]}] * 6)
        self.assertEqual(task["state"], "stopped")
        self.assertEqual(self.remote.injector.inject_combo.call_count, 4)

    def test_invalid_point_and_incomplete_drag_do_not_inject_input(self):
        task = self.run_task([
            {"action": "click", "x": 1055, "y": 780},
            {"action": "drag", "x": 10, "y": 87},
            {"action": "fail"},
        ])
        self.assertEqual([e["kind"] for e in task["steps_log"]], ["retry", "retry", "error"])
        self.remote.injector.inject_mouse.assert_not_called()
        self.remote.injector.inject_drag.assert_not_called()

    def test_missing_monitor_never_falls_back_to_another_screen(self):
        with patch("ai_agent.list_host_monitors", return_value=[{"id": 1}]):
            task = self.run_task([{"action": "click", "x": 20, "y": 30}])
        self.assertIn("显示器", task["error"])
        self.model.assert_not_called()
        self.remote.injector.inject_mouse.assert_not_called()

    def test_exact_shortcut_launch_waits_for_stable_host_instead_of_searching(self):
        self.resolve_app.return_value = AppEntry("arcade", r"D:\Arcade\Arcade.exe", "Arcade.lnk")
        other = Window(1, 2, "Mail.exe")
        host = Window(4, 8, "browser.exe", product="Arcade WebHelper")
        self.observe_desktop.return_value = Desktop(other)
        self.read_desktop.side_effect = [Desktop(other), Desktop(host), Desktop(host)]
        with patch("ai_agent.sys.platform", "win32"), patch.object(AppEntry, "launch") as launch, \
                patch.object(self.manager._stop_evt, "wait", return_value=False):
            task = self.run_task([], "打开桌面上的 Arcade")
        self.assertEqual(task["state"], "completed", task.get("error"))
        launch.assert_called_once_with()
        self.assertEqual(self.read_desktop.call_count, 3)
        self.model.assert_not_called()
        self.remote.injector.inject_combo.assert_not_called()

    def test_launch_switches_to_helper_after_hidden_launcher_and_rejected_focus(self):
        self.resolve_app.return_value = AppEntry("arcade", r"D:\Arcade.exe")
        other = Window(1, 10, "Notes.exe")
        hidden = Window(2, 20, "Arcade.exe", hidden=True, main=True)
        popup = Window(3, 20, "Arcade.exe", activatable=False)
        helper = Window(4, 21, "browser.exe", main=True, product="Arcade WebHelper")
        target = Window(5, 22, "Target.exe")
        starting = Desktop(other, [hidden, popup])
        ready = Desktop(other, [hidden, popup, helper])
        self.observe_desktop.side_effect = [Desktop(other), Desktop(helper), Desktop(target)]
        self.read_desktop.side_effect = [Desktop(other), starting, ready, ready, Desktop(helper), Desktop(helper)]
        self.focus_window.return_value = False
        clock = iter(range(120))
        with patch("ai_agent.sys.platform", "win32"), patch.object(AppEntry, "launch") as launch, \
                patch.object(self.manager.ui_executor.windows, "request_window_focus") as request_focus, \
                patch("ai_agent.time", wraps=time) as time_mock:
            time_mock.monotonic.side_effect = lambda: next(clock)
            task = self.run_task([{"action": "done"}], "启动 Arcade 并打开 Target")
        self.assertEqual(task["state"], "completed", task["error"])
        launch.assert_called_once_with()
        self.focus_window.assert_called_once_with(helper)
        request_focus.assert_called_once_with(helper)
        self.assertIn("UI Automation", str(task["steps_log"]))

    def test_replaced_startup_window_needs_two_matching_foreground_readings(self):
        self.resolve_app.return_value = AppEntry("arcade", r"D:\Arcade.exe")
        other = Window(1, 2, "Notes.exe")
        splash = Window(2, 12, "Arcade.exe")
        helper = Window(3, 19, "browser.exe", product="Arcade WebHelper", main=True)
        self.observe_desktop.return_value = Desktop(other, [splash])
        self.read_desktop.side_effect = [Desktop(splash), Desktop(other, [splash, helper]),
                                         Desktop(helper), Desktop(helper)]
        with patch("ai_agent.sys.platform", "win32"), patch.object(AppEntry, "launch") as launch:
            task = self.run_task([], "打开 Arcade")
        self.assertEqual(task["state"], "completed", task.get("error"))
        self.assertEqual([c.args[0] for c in self.focus_window.call_args_list], [splash, helper])
        self.assertEqual(self.read_desktop.call_count, 4)
        launch.assert_not_called()

    def test_known_elevated_window_reports_real_cause_after_switch(self):
        self.resolve_app.return_value = AppEntry("arcade", r"D:\Arcade.exe")
        other = Window(1, 2, "Notes.exe")
        helper = Window(4, 7, "browser.exe", product="Arcade WebHelper", main=True, higher_integrity=True)
        self.observe_desktop.side_effect = [Desktop(other, [helper]), Desktop(helper)]
        self.read_desktop.return_value = Desktop(helper)
        with patch("ai_agent.sys.platform", "win32"), patch.object(AppEntry, "launch") as launch:
            task = self.run_task([], "启动 Arcade 并打开 Target")
        self.assertIn("已经在前台", task["error"])
        self.assertIn("以管理员身份重启", task["error"])
        self.model.assert_not_called()
        self.assertFalse(self.remote.injector.mock_calls)
        launch.assert_not_called()

    def test_focus_success_alone_never_allows_input_in_another_window(self):
        self.resolve_app.return_value = AppEntry("arcade", r"D:\Arcade.exe")
        other = Window(1, 2, "Notes.exe")
        helper = Window(4, 7, "browser.exe", product="Arcade WebHelper", main=True)
        self.observe_desktop.return_value = self.read_desktop.return_value = Desktop(other, [helper])
        with patch("ai_agent.sys.platform", "win32"), patch.object(AppEntry, "launch") as launch, \
                patch("ai_agent.time", wraps=time) as time_mock:
            time_mock.monotonic.side_effect = iter(i / 3 for i in range(120))
            task = self.run_task([], "启动 Arcade 并打开 Target")
        self.assertIn("未将该窗口切到前台", task["error"])
        self.model.assert_not_called()
        self.assertFalse(self.remote.injector.mock_calls)
        launch.assert_not_called()

    def test_launch_requires_second_app_not_just_the_launcher(self):
        self.resolve_app.return_value = AppEntry("arcade", r"D:\Arcade\Arcade.exe")
        first = Desktop(Window(8, 9, "browser.exe", product="Arcade WebHelper"))
        final = Desktop(Window(20, 30, "Target.exe"))
        self.observe_desktop.side_effect = [first, first, final]
        with patch("ai_agent.sys.platform", "win32"), patch.object(AppEntry, "launch") as launch:
            task = self.run_task([{"action": "done", "summary": "已打开 Arcade"}], "打开 Arcade 启动 Target")
        self.assertEqual(task["state"], "completed", task.get("error"))
        self.assertIn("Target", task["summary"])
        self.assertIn("retry", [r["kind"] for r in task["steps_log"]])
        launch.assert_not_called()

    def test_launch_cannot_claim_success_on_launcher_screen(self):
        self.resolve_app.return_value = AppEntry("arcade", r"D:\Arcade\Arcade.exe")
        self.observe_desktop.return_value = Desktop(Window(8, 9, "Arcade.exe"))
        with patch("ai_agent.sys.platform", "win32"), patch.object(AppEntry, "launch") as launch:
            task = self.run_task([{"action": "done"}] * 3, "使用 Arcade 启动 Target")
        self.assertEqual(task["state"], "error")
        self.assertIn("未检测到", task["error"])
        launch.assert_not_called()

    def test_higher_integrity_is_not_overridden_by_allow_all(self):
        self.manager.set_permission("", True)
        self.observe_desktop.return_value = Desktop(Window(8, 9, "Elevated.exe", higher_integrity=True))
        task = self.run_task([{"action": "hotkey", "keys": ["enter"]}])
        self.assertEqual(task["state"], "error")
        self.assertIn("以管理员身份重启", task["error"])
        self.remote.injector.inject_combo.assert_not_called()

    def test_arbitrary_running_app_is_restored_before_planning(self):
        editor = Window(20, 400, "QuartzPad.exe", minimized=True)
        self.observe_desktop.side_effect = [
            Desktop(Window(1, 10, "Other.exe"), [editor]),
            Desktop(Window(20, 400, "QuartzPad.exe"), focus="EditControl"),
        ]
        task = self.run_task([{"action": "done"}], "打开 QuartzPad 编辑文档")
        self.assertEqual(task["state"], "completed")
        self.focus_window.assert_called_once_with(editor)
        self.manager._launch_host_app.assert_not_called()
        self.assertIn("EditControl", self.model.call_args.args[2])
        self.assertIn("【编辑】", self.model.call_args.args[2])
        self.assertIn("已切换", task["steps_log"][0]["action"])

    def test_foreground_is_reused_for_any_application_and_no_browser_dispatch(self):
        front = Window(1, 5, "Weixin.exe")
        control = dict(target="搜索",role="button",ref="w1-5")
        self.observe_desktop.side_effect = [Desktop(front), Desktop(front,controls=[control]), Desktop(front, focus="搜索框")]
        native = self.manager.ui_executor.windows.execute = Mock(return_value=UIActionResult(True,"windows-uia"))
        self.uia.GetForegroundControl.return_value = None
        with patch("ui_automation.sys.platform", "win32"):
            task = self.run_task([
                {"action": "open_app", "app": "微信"},
                {"action": "click", "target": "搜索", "x": 100, "y": 120},
                {"action": "done"},
            ], "打开微信查看聊天")
        self.assertEqual(task["state"], "completed")
        self.manager._launch_host_app.assert_not_called()
        self.focus_window.assert_not_called()
        self.manager.ui_executor.browser.execute.assert_not_called()
        native.assert_called_once()
        self.assertEqual(native.call_args.args[3:], (None, None))
        self.assertEqual(task["steps_log"][0]["kind"], "observation")
        self.assertIn("已在前台", task["steps_log"][1]["action"])

    def test_ambiguous_window_selection_requires_valid_id(self):
        a, b = Window(234, 3, "Editor.exe"), Window(789, 4, "Editor.exe")
        self.observe_desktop.return_value = Desktop(Window(1, 1, "Other"), [a, b])
        task = self.run_task([
            {"action": "open_app", "app": "Editor"},
            {"action": "focus_window", "window_id": "789"},
            {"action": "focus_window", "window_id": "2"},
            {"action": "done"},
        ], "打开 Editor")
        self.assertEqual(task["state"], "completed")
        self.focus_window.assert_called_once_with(b)
        self.manager._launch_host_app.assert_not_called()
        self.assertEqual([e["step"] for e in task["steps_log"] if e["kind"] == "retry"], [1, 2])

    def test_no_relaunch_after_failed_focus_or_duplicate_request(self):
        self.focus_window.return_value = False
        self.observe_desktop.return_value = Desktop(background=[Window(2, 5, "MailBox.exe")])
        task = self.run_task([
            {"action": "open_app", "app": "MailBox"},
            {"action": "open_app", "app": "Notes"},
            {"action": "open_app", "app": "Notes.exe"},
            {"action": "done", "observation": "Notes 已显示在桌面上"},
        ])
        self.assertEqual(task["state"], "completed")
        self.manager._launch_host_app.assert_called_once_with("Notes")

    def test_step_feedback_and_plan_survive_model_roundtrip(self):
        app = Window(1, 2, "chrome.exe")
        self.observe_desktop.side_effect = [
            Desktop(app, controls=[{"target": "站内搜索"}]), Desktop(app, focus="textbox 搜索")
        ]
        task = self.run_task([
            {"action": "hotkey", "keys": ["ctrl", "f"], "plan": ["定位关键词", "核对结果"],
             "expected": "查找框出现"},
            {"action": "done", "verified_through": 2, "observation": "查找框出现并获得焦点"},
        ], "查找关键词")
        self.assertEqual(task["state"], "completed")
        first = self.model.call_args_list[0].args[2]
        self.assertIn("站内搜索", first)
        self.assertIn("【网页】", first)
        followup = self.model.call_args.args[2]
        for phrase in ("焦点已变化", "核对结果", "查找框出现", "【查找】"):
            self.assertIn(phrase, followup)

    def test_switch_during_inference_discards_stale_action(self):
        self.observe_desktop.return_value = Desktop(Window(1, 5, "Mail"))
        self.foreground_matches.side_effect = [False, True]
        task = self.run_task([{"action": "type", "text": "sensitive"}, {"action": "done"}])
        self.assertEqual(task["state"], "completed")
        self.remote.injector.inject_text.assert_not_called()
        self.assertIn("丢弃", task["steps_log"][1]["action"])

    def test_alternating_jitter_clicks_trigger_replanning_and_stop(self):
        self.config["profiles"][0]["coord_mode"] = "norm_1000"  # Legacy point-only model.
        task = self.run_task([{"action": "click", "x": 230, "y": y}
                              for y in (40, 310, 43, 300, 45, 309)])
        self.assertEqual(task["state"], "stopped")
        self.assertEqual(self.remote.injector.inject_mouse.call_count, 8)
        self.assertIn("拦截重复点击", self.model.call_args.args[2])

    def test_message_submission_requires_confirmation_and_is_not_repeated(self):
        self.observe_desktop.return_value = Desktop(Window(7, 2, "DifferentMessenger.exe"))
        self.manager._confirm_action = Mock(return_value=True)
        task = self.run_task([
            {"action": "type", "purpose": "draft", "recipient": "Alice", "text": "hello", "press_enter": True},
            {"action": "hotkey", "keys": ["enter"]},
            {"action": "hotkey", "keys": ["enter"]},
        ], "回复 Alice")
        self.assertEqual(task["state"], "error")
        self.manager._confirm_action.assert_called_once()
        self.assertIn("Alice", self.manager._confirm_action.call_args.args[1])
        self.remote.injector.inject_combo.assert_called_once_with(["enter"])
        self.assertNotIn("hello", str(task["steps_log"]))

    def test_local_model_controls_thinking_and_only_final_actions_are_parsed(self):
        response = {"choices": [{"message": {"content": "", "reasoning_content": '{"action":"done"}'}}]}
        with patch("ai_agent._open_http_request", return_value=json.dumps(response).encode()) as http:
            raw = ComputerUseAgentManager._call_vision_model(
                self.manager, self.config["profiles"][0], "sys", "task", b"image")
        body = json.loads(http.call_args.args[0].data)
        self.assertNotIn("reasoning_effort", body)
        self.assertNotIn("chat_template_kwargs", body)
        self.assertEqual(raw, "")
        with self.assertRaises(ValueError):
            _parse_agent_response('<think>{"action":"click","x":1,"y":2}')

    def test_message_search_and_draft_are_different_steps(self):
        self.observe_desktop.return_value = Desktop(Window(7, 2, "TeamChat"), focus="textbox Search")
        self.manager._confirm_action = Mock(return_value=True)
        task = self.run_task([
            {"action": "type", "purpose": "search", "text": "Alex", "press_enter": True},
            {"action": "hotkey", "keys": ["enter"]},
            {"action": "type", "purpose": "draft", "text": "This is a draft."},
            {"action": "done"},
            {"action": "done"},
        ], "请回复 Alex")
        self.manager._confirm_action.assert_not_called()
        self.remote.injector.inject_combo.assert_called_once_with(["enter"])
        self.assertEqual(task["state"], "error")
        self.assertIn("草稿", task["error"])

    def test_approval_does_not_survive_window_switch(self):
        self.observe_desktop.side_effect = [
            Desktop(Window(7, 2, "TeamChat")), Desktop(Window(8, 3, "Mail"))]
        task = self.run_task([
            {"action": "type", "purpose": "draft", "text": "Draft"},
            {"action": "hotkey", "keys": ["enter"]},
        ], "回复一下")
        self.assertEqual(task["state"], "error")
        self.remote.injector.inject_combo.assert_not_called()
        self.assertIn("窗口", task["error"])

    def test_uia_lifetime_on_worker_even_on_exception(self):
        calls = []
        guard = Mock()
        guard.Uninitialize.side_effect = lambda: calls.append(("exit", threading.get_ident()))

        def initialize():
            calls.append(("init", threading.get_ident()))
            return guard

        self.uia.UIAutomationInitializerInThread.side_effect = initialize
        task = self.run_task([RuntimeError("模型连接失败")])
        self.assertEqual(task["state"], "error")
        self.assertEqual(task["steps_log"][-1]["action"], "模型连接失败")
        self.assertEqual(calls, [("init", self.manager._worker.ident), ("exit", self.manager._worker.ident)])

    def test_failed_uia_initialization_uses_only_supplied_coordinates(self):
        self.uia.UIAutomationInitializerInThread.side_effect = OSError("COM unavailable")
        self.observe_desktop.side_effect = [Desktop(), Desktop(), Desktop(focus="查找框")]
        with patch("ui_automation.sys.platform", "win32"):
            task = self.run_task([
                {"action": "click", "target": "查找"},
                {"action": "click", "aim": "查找", "x": 250, "y": 700},
                {"found": True, "bbox_2d": [200, 650, 300, 750]},
                {"action": "done"},
            ])
        self.assertEqual(task["state"], "completed")
        self.assertEqual(task["steps_log"][0]["kind"], "retry")
        self.uia.GetForegroundControl.assert_not_called()
        self.assertEqual(self.remote.injector.inject_mouse.call_count, 2)
        click = self.remote.injector.inject_mouse.call_args.args[1]
        self.assertEqual((click["a"], int(click["x"]*100), int(click["y"]*100)), ("click", 25, 70))

    def test_stale_control_properties_do_not_replay_input(self):
        self.config["profiles"][0]["coord_mode"] = "norm_1000"
        class StaleControl:
            ControlTypeName = "ButtonControl"
            Click = Mock()

            @property
            def Name(self):
                raise OSError(-2147220991, "事件无法调用任何订户")

        control = StaleControl()
        self.uia.ControlFromPoint.return_value = control
        with patch("ui_automation.sys.platform", "win32"):
            task = self.run_task([{"action": "click", "x": 100, "y": 120}, {"action": "done"}])
        self.assertEqual(task["state"], "completed")
        control.Click.assert_called_once()
        self.remote.injector.inject_mouse.assert_not_called()

    def test_interrupted_invoke_reobserves_without_clicking_again(self):
        self.config["profiles"][0]["coord_mode"] = "norm_1000"
        control = Mock(ControlTypeName="ButtonControl", Name="确认")
        invoke = control.GetInvokePattern.return_value.Invoke
        invoke.side_effect = OSError(-2147220991, "事件无法调用任何订户")
        self.observe_desktop.side_effect = [Desktop(focus="确认按钮"), Desktop(focus="新窗口")]
        self.uia.ControlFromPoint.return_value = control
        with patch("ui_automation.sys.platform", "win32"):
            task = self.run_task([{"action": "click", "x": 100, "y": 120}, {"action": "done"}])
        self.assertEqual(task["steps_log"][0]["kind"], "retry")
        self.assertEqual(task["state"], "completed")
        invoke.assert_called_once()
        control.Click.assert_not_called()
        self.remote.injector.inject_mouse.assert_not_called()

    def test_value_pattern_keeps_spaces_and_submits_once(self):
        edit = Mock(ControlTypeName="EditControl", Name="搜索", AutomationId="search")
        edit.GetChildren.return_value = []
        self.uia.GetForegroundControl.return_value = edit
        with patch("ui_automation.sys.platform", "win32"):
            task = self.run_task([
                {"action": "type", "target": "搜索", "text": " test ", "press_enter": True},
                {"action": "done"},
            ])
        self.assertEqual(task["state"], "completed")
        edit.GetValuePattern.return_value.SetValue.assert_called_once_with(" test ")
        edit.SetFocus.assert_called_once()
        self.remote.injector.inject_text.assert_not_called()
        self.remote.injector.inject_combo.assert_called_once_with(["enter"])

    def test_stop_during_model_call_blocks_late_input(self):
        started = threading.Event()
        resume = threading.Event()

        def pending(*args):
            started.set()
            resume.wait(3)
            return '{"action":"hotkey","keys":["enter"]}'

        self.model.side_effect = pending
        self.manager.start_task("测试停止")
        try:
            self.assertTrue(started.wait(2))
            self.manager.stop_task()
            with self.assertRaises(RuntimeError):
                self.manager.start_task("另一任务")
        finally:
            resume.set()
            self.manager._worker.join(3)
        self.remote.injector.inject_combo.assert_not_called()
        self.assertEqual(self.manager.get_status()["state"], "stopped")

    def test_log_redaction_and_public_events(self):
        task = self.run_task([{"action": "type", "text": "private-input"}, {"action": "done"}])
        self.assertEqual(task["state"], "completed")
        self.assertNotIn("private-input", str(task["steps_log"]))
        self.assertTrue(self.bus.publish.called)
        for call in self.bus.publish.call_args_list:
            self.assertEqual(call.args, ("ai_task_update", {}))

    def test_public_trace_preserves_proposal_separately_from_selected_control(self):
        front = Window(1, 2, "Orders")
        item = dict(ref="w8-4", role="checkbox", target="Select", scope="Part B", checked=False)
        self.observe_desktop.side_effect = [Desktop(front, controls=[item]),
                                            Desktop(front, controls=[dict(item, ref="w9-1", checked=True)])]
        self.manager.ui_executor.execute = Mock(return_value=UIActionResult(True, "windows-uia", "Select"))
        task = self.run_task([
            {"action": "click", "thought": "选择第二行", "observation": "两行同名",
             "plan": ["查找", "选择"], "expected": "第二项已勾选", "ref": "w8-4", "checked": True,
             "x": 123, "y": 456, "reasoning_content": "provider-private"},
            {"action": "done", "observation": "第二项已勾选", "verified_through": 2},
        ])
        self.assertEqual(task["state"], "completed")
        entry = task["model_log"][0]
        self.assertEqual(entry["step"], 1)
        self.assertEqual(entry["output"]["x"], 123)
        self.assertNotIn("points", entry)
        self.assertNotIn("target", entry["output"])
        self.assertEqual(entry["output"]["thought"], "选择第二行")
        self.assertEqual(entry["control"]["scope"], "Part B")
        self.assertFalse(entry["control"]["checked"])
        self.assertTrue(entry["output"]["checked"])
        self.assertNotIn("provider-private", str(task))
        self.assertIn("windows-uia", task["steps_log"][1]["action"])

    def test_coordinate_trace_matches_injector_and_rejects_non_finite_json(self):
        self.uia.ControlFromPoint.return_value = None
        task = self.run_task([
            {"action": "click", "x": 250, "y": 700, "coord_mode": "norm_1000"},
            {"action": "click", "x": float("nan"), "y": 1},
            {"action": "done"},
        ])
        first, invalid, done = task["model_log"]
        self.assertEqual(first["points"][0]["pixel"], (25, 70))
        self.assertEqual(first["points"][0]["percent"], [25, 70])
        self.assertEqual(first["coord_mode"], "norm_1000")
        self.assertIn("error", invalid)
        self.assertNotIn("points", invalid)
        json.dumps(task, allow_nan=False)

    def test_unlabelled_coordinates_are_visually_checked_before_dispatch(self):
        mon = dict(id=0, x=0, y=0, w=2560, h=1440)
        image = Image.new("RGB", (2560, 1440))
        self.uia.ControlFromPoint.return_value = None
        self.remote.injector.physical_cursor.return_value = (545, 245)
        self.observe_desktop.side_effect = [Desktop(), Desktop(focus="复选框已选中")]
        with patch("ai_agent.list_host_monitors", return_value=[mon]), \
                patch("ai_agent.capture_monitor_pil", return_value=image):
            task = self.run_task([
                dict(action="click", aim="列表顶部复选框", x=545, y=213),
                dict(found=True, x=500, y=813),
                dict(action="done"),
            ])
        self.assertEqual(task["state"], "completed")
        self.assertEqual(len(task["model_log"]), 2)
        self.assertEqual(task["model_log"][0]["points"][0]["pixel"], (1395, 306))
        self.assertIn("按截图像素定位", task["steps_log"][0]["action"])
        self.assertIn("实测 (545, 245)", task["steps_log"][1]["action"])
        click = self.remote.injector.inject_mouse.call_args.args[1]
        self.assertEqual((int(click["x"] * 2560), int(click["y"] * 1440)), (545, 245))

    def test_unverified_target_and_changed_region_cannot_dispatch(self):
        with patch("ai_agent.capture_monitor_pil", side_effect=[
            Image.new("RGB", (100, 100)), Image.new("RGB", (100, 100)),
            Image.new("RGB", (100, 100), "white"), Image.new("RGB", (100, 100)),
        ]):
            task = self.run_task([
                dict(action="click", aim="标签", x=500, y=500), dict(found=False),
                dict(action="click", aim="标签", x=500, y=500),
                dict(found=True, bbox_2d=[400, 400, 600, 600]), dict(found=True, x=500, y=500),
                dict(action="fail"),
            ])
        self.assertIn("未能确认", task["steps_log"][0]["action"])
        self.assertIn("整屏", task["steps_log"][1]["action"])
        self.assertIn("区域已变化", task["steps_log"][2]["action"])
        self.remote.injector.inject_mouse.assert_not_called()
        self.uia.ControlFromPoint.assert_not_called()

    def test_second_attempt_uses_current_full_frame_and_verifies_its_new_crop(self):
        mon = dict(id=1, x=-2560, y=0, w=2560, h=1440)
        self.config["review_profile_id"] = "prof_openai_cloud"
        self.config["profiles"][1]["api_key"] = "synthetic"
        self.uia.ControlFromPoint.return_value = None
        self.remote.injector.physical_cursor.return_value = None
        self.manager.control("watch_off", "", "")
        proposal = dict(action="click", aim="黄色按钮", x=320, y=200, coord_mode="norm_1000")
        self.observe_desktop.side_effect = [Desktop(), Desktop(), Desktop(focus="新窗口")]
        responses = [proposal, dict(found=False), proposal, dict(found=True, bbox_2d=[650, 700, 850, 800]),
                     dict(found=True, bbox_2d=[350, 400, 650, 600]), dict(action="done")]
        self.model.side_effect = [json.dumps(a) for a in responses]
        with patch("ai_agent.list_host_monitors", return_value=[mon]), \
                patch("ai_agent.capture_monitor_pil", return_value=Image.new("RGB", (2560, 1440))):
            self.manager.start_task("查看目标", monitor_id=1)
            self.manager._worker.join(3)
        task = self.manager.get_status()
        self.assertEqual(task["state"], "completed", task["error"])
        self.assertEqual(task["model_log"][0]["monitor_id"], 1)
        self.assertEqual(self.model.call_args_list[2].args[3], self.model.call_args_list[3].args[3])
        self.assertEqual([c.args[0]["model"] for c in self.model.call_args_list],
                         ["qwen4-vl", "gpt-4o", "qwen4-vl", "qwen4-vl", "gpt-4o", "qwen4-vl"])
        clicks = [c.args[1] for c in self.remote.injector.inject_mouse.call_args_list if c.args[1]["a"] == "click"]
        self.assertEqual(len(clicks), 1)
        self.assertEqual((int(clicks[0]["x"]*2560), int(clicks[0]["y"]*1440)), (1920, 1080))

    def test_conflicting_or_missing_evidence_pauses_without_click_and_can_be_corrected(self):
        paused = threading.Event()
        self.bus.publish.side_effect = lambda *_: paused.set() if self.manager.get_status()["state"] == "paused" else None
        click = dict(action="click", aim="目标按钮", x=500, y=500, coord_mode="norm_1000")
        responses = [click, dict(found=False), click, dict(found=True, bbox_2d=[400, 400, 600, 600]),
                     dict(found=True, x=200, y=400), click, dict(found=False), dict(action="done")]
        self.model.side_effect = [json.dumps(a) for a in responses]
        tid = self.manager.start_task("打开目标")["task_id"]
        try:
            self.assertTrue(paused.wait(2))
            task = self.manager.get_status()
            self.assertIn("3 次定位均未点击", task["thought"])
            self.assertIn("不在整屏目标框内", str(task["steps_log"]))
            self.assertEqual(self.model.call_count, 7)
            self.manager.control("steer", "", tid, text="只查看当前窗口")
            self.manager._worker.join(2)
            self.assertEqual(self.manager.get_status()["state"], "completed")
            self.assertIn("只查看当前窗口", self.model.call_args.args[2])
            self.assertFalse(self.remote.injector.mock_calls)
        finally:
            self.manager.stop_task()
            self.manager._worker.join(2)

    def test_physical_cursor_drift_blocks_button_down(self):
        self.config["profiles"][0]["coord_mode"] = "norm_1000"
        self.uia.ControlFromPoint.return_value = None
        self.remote.injector.physical_cursor.return_value = (70, 80)
        task = self.run_task([dict(action="click", x=500, y=500), dict(action="fail")])
        self.assertIn("鼠标未到达", task["steps_log"][0]["action"])
        self.remote.injector.inject_mouse.assert_called_once()
        self.assertEqual(self.remote.injector.inject_mouse.call_args.args[1]["a"], "move")

    def test_role_lookup_does_not_lose_unnamed_checkboxes(self):
        self.run_task([dict(action="find_control", role="checkbox", keyword="全选"), dict(action="done")])
        self.assertEqual(self.observe_desktop.call_args.kwargs["keyword"], "checkbox")

    def test_cold_auto_calibration_and_verified_box_uses_synthetic_then_real_input(self):
        self.manager._calibration.cache.clear()
        owner = "a"*32
        self.observe_desktop.side_effect = [Desktop(), Desktop(), Desktop(focus="已打开详情"), Desktop()]
        self.uia.ControlFromPoint.return_value = None
        task = self.run_task([
            dict(points=[[240,176],[1280,396],[720,704]]),
            dict(action="click", aim="详情", bbox_2d=[30,30,70,70], expected="出现详情",
                 plan=["打开详情"]),
            dict(found=True, bbox_2d=[70,70,130,130]),
            dict(action="done", summary="详情已显示", verified_through=1, observation="详情面板已打开"),
        ], session=owner)
        self.assertEqual(task["state"], "completed", task["error"])
        self.assertEqual(len(task["model_log"]),2)
        self.assertIn("自动校准", task["model_log"][0]["calibration"])
        self.assertEqual(task["model_log"][0]["coord_mode"],"pixel")
        self.assertEqual([round(n) for n in task["model_log"][0]["target_box"]],[30,30,40,40])
        self.assertEqual(Image.open(io.BytesIO(self.model.call_args_list[0].args[3])).size,(1600,880))
        self.assertNotIn("测试任务", self.model.call_args_list[0].args[2])
        self.assertIn("当前截图的像素坐标", self.model.call_args_list[1].args[1])
        jpeg = self.manager.get_frame(owner,task["task_id"],1,"screen",task["frames"]["1"]["screen"])
        self.assertEqual(jpeg,self.model.call_args_list[1].args[3])
        self.assertEqual(self.remote.injector.inject_mouse.call_count,2)
        self.run_task([dict(action="done")])
        self.assertEqual(self.model.call_count,5)

    def test_auto_rejects_unnamed_bare_point_and_never_reuses_a_selector_point(self):
        self.manager.ui_executor.execute = Mock(return_value=UIActionResult(False))
        task = self.run_task([
            dict(action="click", x=250, y=300),
            dict(action="click", target="Missing", x=500, y=500),
            dict(action="fail",summary="无匹配项"),
        ])
        self.assertIn("未提供目标", str(task["steps_log"]))
        self.assertEqual(self.manager.ui_executor.execute.call_args.args[3:5], (None,None))
        self.remote.injector.inject_mouse.assert_not_called()

    def test_changed_checkbox_is_required_even_if_other_parts_change(self):
        item = dict(target="Select", role="checkbox", scope="Entry 17", checked=False, ref="w2-1")
        front = Window(11,7,"ListViewer")
        self.observe_desktop.side_effect = [Desktop(front,controls=[item]),
            Desktop(front,focus="Other item",controls=[dict(item,ref="w3-1")]),
            Desktop(front,controls=[dict(item,ref="w4-1",checked=True)])]
        execute = self.manager.ui_executor.execute = Mock(return_value=UIActionResult(True,"windows-uia"))
        done = dict(action="done",observation="显示已勾选",verified_through=1)
        task = self.run_task([dict(action="click", ref="w2-1", checked=True, plan=["选中目标"]),done,done])
        self.assertEqual(task["state"],"completed",task["error"])
        self.assertIn("勾选状态与目标相反", str(task["steps_log"]))
        self.assertIn("勾选状态已核实", str(task["steps_log"]))
        execute.assert_called_once()

    def test_wrong_box_or_contradictory_manual_unit_never_dispatches(self):
        self.config["profiles"][0]["coord_mode"] = "pixel"
        task = self.run_task([
            dict(action="click",aim="查看",bbox_2d=[15,15,35,35],coord_mode="norm_1000"),
            dict(action="click",aim="查看",bbox_2d=[15,15,35,35]),
            dict(found=True,bbox_2d=[100,100,120,120]),
            dict(action="fail",summary="位置不一致"),
        ])
        self.assertIn("无效坐标", str(task["steps_log"]))
        self.assertIn("不在整屏目标框内", str(task["steps_log"]))
        self.remote.injector.inject_mouse.assert_not_called()

    def test_failed_visual_click_requeries_controls_and_uses_live_reference(self):
        item = dict(target="Archive", role="button", ref="w3-2")
        self.observe_desktop.side_effect = [Desktop(),Desktop(controls=[item]),Desktop(focus="已归档")]
        execute = self.manager.ui_executor.execute = Mock(return_value=UIActionResult(True,"windows-uia"))
        attempt = dict(action="click", aim="Archive",bbox_2d=[350,350,650,650],expected="已归档")
        task = self.run_task([attempt,dict(found=False),attempt,dict(action="done",observation="已归档")])
        self.assertEqual(task["state"],"completed",task["error"])
        self.assertEqual(self.observe_desktop.call_args_list[1].kwargs["keyword"],"Archive")
        self.assertIn("恢复策略",self.model.call_args_list[2].args[2])
        execute.assert_called_once()
        self.assertEqual(execute.call_args.args[1]["ref"],"w3-2")
        self.assertEqual(execute.call_args.args[3:5], (None,None))
        self.remote.injector.inject_mouse.assert_not_called()

    def test_false_success_rechecked_without_clicking_twice(self):
        target = dict(target="打开详情", role="button", ref="w1-1")
        self.observe_desktop.return_value = Desktop(controls=[target])
        execute = self.manager.ui_executor.execute = Mock(return_value=UIActionResult(True,"windows-uia"))
        click = dict(action="click",aim="打开详情",plan=["打开详情"],expected="详情出现")
        done = dict(action="done",summary="已完成",observation="已打开",verified_through=1)
        task = self.run_task([click,click,done,done,done])
        self.assertEqual(task["state"],"error")
        self.assertIn("未观察到预期变化",task["error"])
        self.assertIn("拦截重复动作",str(task["steps_log"]))
        self.assertIn("暂不标记完成",str(task["steps_log"]))
        execute.assert_called_once()
        self.remote.injector.inject_mouse.assert_not_called()

    def test_unfinished_checkpoints_prevent_premature_completion(self):
        task = self.run_task([
            dict(action="wait",plan=["查找","核对"]),
            dict(action="done",observation="已找到",verified_through=1),
            dict(action="done",observation="已找到并核对",verified_through=2),
        ])
        self.assertEqual(task["state"],"completed",task["error"])
        self.assertIn("第 2 个检查点",str(task["steps_log"]))
        self.assertEqual(self.model.call_count,3)

    def test_profile_saves_coordinate_preference(self):
        item = dict(self.config["profiles"][0], coord_mode="pixel")
        self.manager.db.set_kv.side_effect = lambda key, value: self.config.update(json.loads(value))
        self.manager.list_provider_models = Mock(return_value=[])
        pub = self.manager.update_config({"profiles": [item]})
        self.assertEqual(pub["profiles"][0]["coord_mode"], "pixel")
        del item["coord_mode"]
        self.manager.update_config({"profiles": [item]})
        self.assertEqual(self.manager.get_active_profile()["coord_mode"], "pixel")

    def test_trace_incremental_fetch_and_task_reset(self):
        task = self.run_task([{"action": "wait"}] * 35 + [{"action": "done"}])
        self.assertEqual(len(task["model_log"]), 36)
        delta = self.manager.get_status(model_task=task["task_id"], model_after=34)
        self.assertEqual(delta["model_from"], 34)
        self.assertEqual([entry["step"] for entry in delta["model_log"]], [35, 36])
        self.assertFalse(self.manager.get_status(model_task=task["task_id"], model_after=36)["model_log"])
        self.run_task([{"action": "done"}])
        reset = self.manager.get_status(model_task=task["task_id"], model_after=1)
        self.assertEqual(reset["model_from"], 0)
        self.assertEqual(len(reset["model_log"]), 1)

    def test_trace_does_not_log_input_passwords_hidden_reasoning_or_unparsed_messages(self):
        task = self.run_task([
            '<think>hidden-data</think>{"action":"type","text":"typed-data","thought":"输入 typed-data",'
            '"observation":"验证码 123456", "expected":"API_KEY=sample-key"}',
            'partial-output',
            {"action": "done"},
        ])
        self.assertEqual(len(task["model_log"]), 3)
        self.assertIn("error", task["model_log"][1])
        for value in ("typed-data", "hidden-data", "123456", "sample-key", "partial-output"):
            self.assertNotIn(value, str(task["model_log"]))
        self.observe_desktop.return_value = Desktop(focus="密码框")
        task = self.run_task([{"action": "wait", "thought": "secret-detail"}, {"action": "done"}])
        self.assertNotIn("secret-detail", str(task["model_log"]))
        self.assertIn("密码框", task["model_log"][0]["output"]["notice"])

    def test_cloud_length_recovery_discard_even_complete_looking_action(self):
        profile = self.config["profiles"][0]
        profile.update(base_url="https://api.deepseek.com", model="deepseek-flash", api_key="test-key")
        self.manager._call_vision_model = ComputerUseAgentManager._call_vision_model.__get__(self.manager)

        def reply(text, reason="stop"):
            return json.dumps({"choices":[{"finish_reason": reason, "message":{
                "content":text, "reasoning_content": "not-for-logs"}}]}).encode()

        responses = [reply('{"points":[[150,200],[800,450],[450,800]]}'),
                     reply('{"action":"hotkey","keys":["enter"]}', "length"),
                     reply("   "), reply('{"action":"done","summary":"只读检查完成"}')]
        with patch("ai_agent._open_http_request", side_effect=responses) as http:
            task = self.run_task([], "只查看标题")
        self.assertEqual(task["state"], "completed", task["error"])
        self.assertFalse(self.remote.injector.mock_calls)
        self.assertEqual([e["step"] for e in task["model_log"]], [1,2,3])
        self.assertIn("截断",task["model_log"][0]["error"])
        self.assertIn("最终回复为空",task["model_log"][1]["error"])
        self.assertNotIn("not-for-logs", str(task))
        requests = [json.loads(call.args[0].data) for call in http.call_args_list]
        self.assertEqual([req["thinking"]["type"] for req in requests],
                         ["disabled","enabled","disabled","disabled"])
        self.assertTrue(all(req["response_format"] == {"type":"json_object"} for req in requests))
        self.assertEqual(requests[1]["max_tokens"],8192)
        self.assertIn("上轮格式错误",requests[2]["messages"][0]["content"])
        self.assertEqual(self.observe_desktop.call_count,4)

    def test_unparseable_output_has_bounded_specific_safe_diagnostics(self):
        task = self.run_task(["", '{"action":"click","aim":"private-data"', '{"answer":"private-data"}'])
        self.assertEqual(task["state"], "error")
        self.assertIn("缺少有效的 action", task["error"])
        self.assertIn("重试上限",task["error"])
        self.assertEqual(self.model.call_count,3)
        self.assertNotIn("private-data",str(task))
        self.assertFalse(self.remote.injector.mock_calls)

    def test_filtered_or_incomplete_provider_replies_are_not_executable(self):
        for proto, payload in [
            ("openai_chat", {"choices":[{"finish_reason":"content_filter","message":{"content":"{}"}}]}),
            ("openai_chat", {"choices":[{"message":{"refusal":"private refusal"}}]}),
            ("gemini", {"candidates":[{"finishReason":"MAX_TOKENS"}]}),
            ("anthropic", {"stop_reason":"max_tokens","content":[]}),
        ]:
            with self.subTest(proto=proto), patch("ai_agent._open_http_request", return_value=json.dumps(payload).encode()):
                with self.assertRaises(ValueError) as err:
                    ComputerUseAgentManager._call_vision_model(
                        self.manager,dict(self.config["profiles"][0],protocol=proto),"sys","task",b"image")
                self.assertNotIn("private refusal",str(err.exception))
                self.assertEqual(err.exception.retryable,proto != "openai_chat")

    def test_profile_check_validates_an_inert_json_sample_without_desktop_access(self):
        profile = dict(self.config["profiles"][0], base_url="https://api.deepseek.com",model="deepseek-flash")
        for content in ["   ", '{"action":"click"}', '{"action":"wait"}']:
            reply = {"choices":[{"finish_reason":"stop","message":{"content":content}}]}
            with patch("ai_agent._open_http_request",return_value=json.dumps(reply).encode()) as http:
                if content == '{"action":"wait"}':
                    self.assertEqual(self.manager.test_profile_connection(profile)["reply"],"JSON 指令测试通过")
                else:
                    with self.assertRaises(ValueError):
                        self.manager.test_profile_connection(profile)
                body = json.loads(http.call_args.args[0].data)
                self.assertEqual(body["response_format"]["type"],"json_object")
                self.assertNotIn("image_url",str(body))
        self.assertFalse(self.remote.injector.mock_calls)

    def test_controller_requires_a_single_action_not_embedded_examples(self):
        self.assertEqual(_parse_agent_response('  ```JSON\n{"action":"wait"}\n```\n')["action"],"wait")
        self.assertEqual(_parse_agent_response('[{"action":"wait"}]')["action"],"wait")
        self.assertEqual(_parse_agent_response('{"action":"done","summary":"Action: click(500,500)"}')["action"],"done")
        for reply in ('{"action":"wait"}{"action":"click"}', '{"action":"wait","action":"click"}',
                      '[{"action":"wait"},{"action":"done"}]', '例如 {"action":"click"}',
                      '<think>{"action":"type"}</think>', '{"action":"type","text":"hello"',
                      'Action: click(500,500)', '{"action":{"name":"click"}}'):
            with self.assertRaises(ValueError):
                _parse_agent_response(reply)

    def test_only_public_message_blocks_can_reach_the_action_parser(self):
        profile = dict(self.config["profiles"][0], protocol="openai_chat")
        response = {"choices": [{"message": {"content": [
            {"type": "reasoning", "text": "private"}, {"type": "text", "text": "visible"}]}}]}
        with patch("ai_agent._open_http_request", return_value=json.dumps(response).encode()):
            self.assertEqual(ComputerUseAgentManager._call_vision_model(
                self.manager, profile, "sys", "task", b"image"), "visible")
