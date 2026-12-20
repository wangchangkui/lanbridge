import sys
import unittest
from unittest.mock import Mock

from ai_agent import _normalize_xy, _parse_agent_response
from ui_automation import (
    BrowserDomBridge,
    HybridUIExecutor,
    MacAccessibilityBackend,
    UIActionResult,
    WindowsUIAutomationBackend,
)


class BrowserDomBridgeTests(unittest.TestCase):
    def test_semantic_click_uses_dom_evaluator(self):
        bridge = BrowserDomBridge()
        bridge._evaluate = Mock(return_value={"ok": True, "label": "登录"})

        result = bridge.execute("click", {"target": "登录", "role": "button"})

        self.assertTrue(result.handled)
        self.assertEqual(result.backend, "browser-dom")
        expression = bridge._evaluate.call_args.args[0]
        self.assertIn('"target": "登录"', expression)
        self.assertIn("el.click()", expression)

    def test_coordinate_only_action_leaves_browser_for_fallback(self):
        bridge = BrowserDomBridge()
        bridge._evaluate = Mock()

        result = bridge.execute("click", {"x": 200, "y": 100})

        self.assertFalse(result.handled)
        bridge._evaluate.assert_not_called()

    def test_type_uses_target_separately_from_input_text(self):
        bridge = BrowserDomBridge()
        bridge._evaluate = Mock(return_value={"ok": True, "label": "搜索"})

        result = bridge.execute("type", {"target": "搜索", "text": "LanBridge"})

        self.assertTrue(result.handled)
        expression = bridge._evaluate.call_args.args[0]
        self.assertIn('"target": "搜索"', expression)
        self.assertIn('"value": "LanBridge"', expression)


class CoordinateTests(unittest.TestCase):
    def test_normalized_1000_coordinates(self):
        self.assertEqual(_normalize_xy(500, 250, 1280, 720, "norm_1000"), (0.5, 0.25))

    def test_pixel_coordinates_are_based_on_captured_image(self):
        self.assertEqual(_normalize_xy(640, 360, 1280, 720, "pixel"), (0.5, 0.5))

    def test_agent_parser_keeps_semantic_locator_fields(self):
        parsed = _parse_agent_response(
            '{"action":"click","target":"提交订单","role":"button","thought":"找到提交按钮"}'
        )
        self.assertEqual(parsed["target"], "提交订单")
        self.assertEqual(parsed["role"], "button")


class BackendFallbackTests(unittest.TestCase):
    def test_missing_optional_backends_are_safe(self):
        # The test runner is normally Linux. This also exercises the no-dependency
        # path used on machines where uiautomation/PyObjC is not installed.
        win = WindowsUIAutomationBackend()
        mac = MacAccessibilityBackend()
        if sys.platform != "win32":
            self.assertFalse(win.available)
        if sys.platform != "darwin":
            self.assertFalse(mac.available)
        self.assertFalse(
            win.execute(
                "click",
                {"target": "__lanbridge_control_that_does_not_exist__"},
                {"x": 0, "y": 0, "w": 100, "h": 100},
                0.5,
                0.5,
            ).handled
        )

    def test_hybrid_executor_returns_backend_result(self):
        executor = HybridUIExecutor()
        executor.browser = Mock()
        executor.browser.execute.return_value = UIActionResult(True, "browser-dom", "OK")

        result = executor.execute(
            "click",
            {"target": "OK"},
            {"x": 0, "y": 0, "w": 100, "h": 100},
            0.5,
            0.5,
        )

        self.assertTrue(result.handled)
        self.assertEqual(result.backend, "browser-dom")


if __name__ == "__main__":
    unittest.main()
