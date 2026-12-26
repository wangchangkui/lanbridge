import _paths  # noqa: F401
import sys
import unittest
from unittest.mock import Mock, patch

from ai_agent import _action_points, _normalize_xy, _parse_agent_response
from remote_control import HostInputInjector, _win_absolute, capture_monitor_pil, monitor_point
from ui_automation import (
    HybridUIExecutor,
    MacAccessibilityBackend,
    UIActionResult,
    WindowsUIAutomationBackend,
    _screen_point,
)


class CoordinateTests(unittest.TestCase):
    def test_capture_alignment_keeps_entire_secondary_monitor(self):
        mon = {"x": -1920, "y": 296, "w": 1920, "h": 1080}
        with patch("remote_control.sys.platform", "win32"), patch("remote_control.user32", Mock()), \
                patch("remote_control.gdi32", Mock()), patch("remote_control._Win32DibCapturer") as grabber:
            grab = grabber.return_value.grab_frame
            grab.return_value = (Mock(), None)
            capture_monitor_pil(mon, max_width=960)
            grab.assert_called_with(-1920, 296, 1920, 1080, 960, 540, None)
            capture_monitor_pil(mon, max_width=960, alignment=32)
            grab.assert_called_with(-1920, 296, 1920, 1080, 960, 544, None)

    def test_windows_virtual_desktop_maps_every_pixel_including_negative_origin(self):
        for origin, span in ((-1920, 4480), (0, 1440), (-1080, 3240)):
            for pixel in range(origin, origin + span):
                value = _win_absolute(pixel, origin, span)
                self.assertEqual(origin + (value * span // 65536), pixel)

    def test_uia_and_mouse_point_are_identical_on_secondary_monitor(self):
        mon = {"x": -1920, "y": 296, "w": 1920, "h": 1080}
        injector = HostInputInjector()
        injector._win_mouse = Mock()
        with patch("remote_control.sys.platform", "win32"), patch("remote_control.user32", Mock()):
            for x, y in [(0, 0), (1, 1), (0.131, 0.076), (0.783, 0.834), (0.5, 0.5)]:
                injector.inject_mouse(mon, {"a": "click", "x": x, "y": y})
                self.assertEqual(injector._win_mouse.call_args.args[1:3], _screen_point(mon, x, y))
        self.assertEqual(monitor_point(mon, 0, 0), (-1920, 296))
        self.assertEqual(monitor_point(mon, 1, 1), (-1, 1375))
        self.assertEqual(monitor_point(mon, .5, .5), (-960, 836))

    def test_invalid_and_fractional_coordinates(self):
        for x, y in [(-1, 500), (0, float("inf")), (float("nan"), 3), (1010, 10)]:
            with self.assertRaises(ValueError):
                _normalize_xy(x, y, 1280, 720, "norm_1000")
        self.assertEqual(_normalize_xy(1, 1, 960, 544, "norm_1000"), (.001, .001))
        self.assertEqual(_normalize_xy(0, .5, 960, 544, "norm_1000"), (0, .5))
        self.assertEqual(_normalize_xy(1, 1, 960, 544, "norm_1"), (1, 1))

    def test_coordinate_units_for_drag_scroll_and_click(self):
        drag = dict(action="drag", x=240, y=136, to_x=720, to_y=408, coord_mode="pixel")
        self.assertEqual(_action_points(drag, 960, 544, "norm_1000"), ((.25, .25), (.75, .75)))
        self.assertEqual(_action_points({"action": "scroll"}, 960, 544, "norm_1"), ((.5, .5), None))
        click = _parse_agent_response('{"action":"click","bbox_2d":[100,200,300,600]}')
        self.assertEqual(_action_points(click, 960, 544, "norm_1000"), ((.2, .4), None))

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
    def test_browser_document_tree_paging_and_stale_rows(self):
        def control(kind, text, children=()):
            node = Mock(ControlTypeName=kind + "Control", Name=text, AutomationId="",
                        IsEnabled=True, IsOffscreen=False, IsPassword=False, HasKeyboardFocus=False)
            node.GetChildren.return_value = list(children)
            return node

        exe = HybridUIExecutor()
        exe.browser.observe = Mock(return_value=None)
        uia = exe.windows._uia = Mock()
        uia.GetForegroundControl.return_value = control("Window", "Browser", [control("Edit", "Address")])
        uia.GetFocusedControl.return_value = None
        check = control("CheckBox", "Select")
        check2 = control("CheckBox", "Select")
        group = control("DataItem", "Order 72", [check])
        for node in (check, check2):
            toggle = node.GetTogglePattern.return_value
            toggle.ToggleState = 0
            toggle.Toggle.side_effect = lambda t=toggle: setattr(t, "ToggleState", 1)
        doc = control("Document", "", [control("Button", f"Test {i}") for i in range(46)] +
                      [control("DataItem", "Order 70", [check2]), group])
        exe.windows._document = Mock(return_value=doc)
        with patch("ui_automation.sys.platform", "win32"):
            _, items = exe.observe_controls(keyword="Test", offset=40)
            self.assertEqual(len(items), 6)
            _, items = exe.observe_controls(keyword="Order 72")
            uia.GetForegroundControl.return_value.GetChildren.assert_not_called()
            item = next(i for i in items if i["role"] == "checkbox")
            self.assertEqual(item["scope"], "Order 72")
            self.assertTrue(exe.execute("click", dict(target="Select"), {}).needs_observation)
            request = dict(ref=item["ref"], checked=True)
            self.assertTrue(exe.execute("click", request, {}).handled)
            self.assertTrue(exe.execute("click", request, {}).needs_observation)
            _, items = exe.observe_controls(keyword="Order 72")
            self.assertTrue(exe.execute("click", request, {}).needs_observation)
            group.Name = "Order 99"
            current = next(i for i in items if i["role"] == "checkbox")
            self.assertTrue(exe.execute("click", current, {}).needs_observation)
            check.GetTogglePattern.return_value.Toggle.assert_called_once()
            check2.GetTogglePattern.return_value.Toggle.assert_not_called()

    def test_native_observation_excludes_password_and_offscreen_controls(self):
        exe = HybridUIExecutor()
        exe.browser.observe = Mock()
        button = Mock(ControlTypeName="ButtonControl", Name="查找", AutomationId="find",
                      IsPassword=False, IsOffscreen=False, HasKeyboardFocus=True)
        password = Mock(ControlTypeName="EditControl", Name="hidden", IsPassword=True)
        hidden = Mock(ControlTypeName="ButtonControl", Name="hidden", IsPassword=False, IsOffscreen=True)
        exe.windows._uia = Mock()
        exe.windows._uia.GetFocusedControl.return_value = button
        exe.windows._walk = Mock(return_value=[password, button, hidden])
        with patch("ui_automation.sys.platform", "win32"):
            focus, items = exe.observe_controls(allow_dom=False)
        exe.browser.observe.assert_not_called()
        self.assertIn("查找", focus)
        self.assertRegex(items[0].pop("ref"), r"^w\d+-1$")
        self.assertEqual(items, [{"target": "查找", "role": "button", "automation_id": "find", "focused": True}])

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
        executor.browser.execute.return_value = UIActionResult(True, "playwright", "OK")

        result = executor.execute(
            "click",
            {"target": "OK"},
            {"x": 0, "y": 0, "w": 100, "h": 100},
            0.5,
            0.5,
        )

        self.assertTrue(result.handled)
        self.assertEqual(result.backend, "playwright")


if __name__ == "__main__":
    unittest.main()
