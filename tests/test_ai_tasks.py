import io
import json
import tempfile
import threading
import unittest
from unittest.mock import Mock, patch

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
        db = Mock()
        db.get_kv.side_effect = lambda *_: json.dumps(self.config)
        self.remote = Mock(active_count=0)
        self.bus = Mock()
        self.manager = ComputerUseAgentManager(db, self.remote, self.bus)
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

    def run_task(self, actions, instruction="测试任务"):
        self.model.side_effect = [json.dumps(a) if isinstance(a, dict) else a for a in actions]
        self.manager.start_task(instruction)
        self.manager._worker.join(3)
        self.assertFalse(self.manager._worker.is_alive())
        return self.manager.get_status()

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
        self.observe_desktop.side_effect = [Desktop(front), Desktop(front, controls=[item]),
                                            Desktop(front), Desktop(front)]
        execute = self.manager.ui_executor.execute = Mock(return_value=UIActionResult(True, "windows-uia"))
        task = self.run_task([
            {"action": "find_control", "keyword": "Order 72", "offset": 40},
            {"action": "click", "ref": "w7-33", "checked": True, "x": 75, "y": 90},
            {"action": "click", "ref": "w7-33", "x": 75, "y": 90},
            {"action": "done"},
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
        task = self.run_task([
            {"action": "open_app", "app": "Inventory", "expected": "显示库存清单"},
            {"action": "wait", "observation": "看到清单", "finding": "配件库存为 428"},
            {"action": "click", "x": 1001, "y": 0},
        ] + [{"action": "wait"}] * 20 + [{"action": "done"}])
        self.assertEqual(task["state"], "completed")
        prompt = self.model.call_args.args[2]
        for phrase in ("Inventory", "显示库存清单", "看到清单", "配件库存为 428", "已拦截无效坐标", "#23"):
            self.assertIn(phrase, prompt)
        self.assertFalse(any("428" in e["action"] for e in task["steps_log"]))
        self.run_task([{"action": "done"}])
        self.assertNotIn("配件库存", self.model.call_args.args[2])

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

    def test_limit_is_not_completion(self):
        with patch("ai_agent.AI_HARD_STEP_LIMIT", 3):
            task = self.run_task([{"action": "wait"}] * 3)
        self.assertEqual(task["state"], "stopped")
        self.assertEqual(task["steps_log"][-1]["kind"], "stopped")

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
        self.observe_desktop.return_value = Desktop(Window(1, 5, "Weixin.exe"))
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
        self.assertEqual([e["kind"] for e in task["steps_log"]][1:3], ["retry", "retry"])

    def test_no_relaunch_after_failed_focus_or_duplicate_request(self):
        self.focus_window.return_value = False
        self.observe_desktop.return_value = Desktop(background=[Window(2, 5, "MailBox.exe")])
        task = self.run_task([
            {"action": "open_app", "app": "MailBox"},
            {"action": "open_app", "app": "Notes"},
            {"action": "open_app", "app": "Notes.exe"},
            {"action": "done"},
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
            {"action": "done"},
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
        with patch("ui_automation.sys.platform", "win32"):
            task = self.run_task([
                {"action": "click", "target": "查找"},
                {"action": "click", "x": 250, "y": 700},
                {"action": "done"},
            ])
        self.assertEqual(task["state"], "completed")
        self.assertEqual(task["steps_log"][0]["kind"], "retry")
        self.uia.GetForegroundControl.assert_not_called()
        self.assertEqual(self.remote.injector.inject_mouse.call_count, 2)
        click = self.remote.injector.inject_mouse.call_args.args[1]
        self.assertEqual((click["a"], click["x"], click["y"]), ("click", 0.25, 0.7))

    def test_stale_control_properties_do_not_replay_input(self):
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
        control = Mock(ControlTypeName="ButtonControl", Name="确认")
        invoke = control.GetInvokePattern.return_value.Invoke
        invoke.side_effect = OSError(-2147220991, "事件无法调用任何订户")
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
        self.observe_desktop.return_value = Desktop(front, controls=[item])
        self.manager.ui_executor.execute = Mock(return_value=UIActionResult(True, "windows-uia", "Select"))
        task = self.run_task([
            {"action": "click", "thought": "选择第二行", "observation": "两行同名",
             "plan": ["查找", "选择"], "expected": "第二项已勾选", "ref": "w8-4", "checked": True,
             "x": 123, "y": 456, "reasoning_content": "provider-private"},
            {"action": "done", "observation": "第二项已勾选"},
        ])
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
                dict(action="click", aim="标签", x=500, y=500), dict(found=True, x=500, y=500),
                dict(action="fail"),
            ])
        self.assertIn("未能确认", task["steps_log"][0]["action"])
        self.assertIn("区域已变化", task["steps_log"][1]["action"])
        self.remote.injector.inject_mouse.assert_not_called()
        self.uia.ControlFromPoint.assert_not_called()

    def test_physical_cursor_drift_blocks_button_down(self):
        self.uia.ControlFromPoint.return_value = None
        self.remote.injector.physical_cursor.return_value = (70, 80)
        task = self.run_task([dict(action="click", x=500, y=500), dict(action="fail")])
        self.assertIn("鼠标未到达", task["steps_log"][0]["action"])
        self.remote.injector.inject_mouse.assert_called_once()
        self.assertEqual(self.remote.injector.inject_mouse.call_args.args[1]["a"], "move")

    def test_role_lookup_does_not_lose_unnamed_checkboxes(self):
        self.run_task([dict(action="find_control", role="checkbox", keyword="全选"), dict(action="done")])
        self.assertEqual(self.observe_desktop.call_args.kwargs["keyword"], "checkbox")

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

    def test_only_public_message_blocks_can_reach_the_action_parser(self):
        profile = dict(self.config["profiles"][0], protocol="openai_chat")
        response = {"choices": [{"message": {"content": [
            {"type": "reasoning", "text": "private"}, {"type": "text", "text": "visible"}]}}]}
        with patch("ai_agent._open_http_request", return_value=json.dumps(response).encode()):
            self.assertEqual(ComputerUseAgentManager._call_vision_model(
                self.manager, profile, "sys", "task", b"image"), "visible")
