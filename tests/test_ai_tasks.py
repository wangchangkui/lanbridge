import json
import threading
import unittest
from unittest.mock import Mock, patch

from PIL import Image

from ai_agent import ComputerUseAgentManager, _build_default_config
from ui_automation import UIActionResult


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
        self.manager._sleep_interruptible = Mock(return_value=True)
        self.model = Mock()
        self.manager._call_vision_model = self.model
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

    def run_task(self, actions):
        self.model.side_effect = [json.dumps(a) if isinstance(a, dict) else a for a in actions]
        self.manager.start_task("测试任务")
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
