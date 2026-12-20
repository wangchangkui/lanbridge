"""Projection from model screenshots to physical monitor pixels, without sending input."""
import unittest
from unittest.mock import Mock, patch

from PIL import Image

from ai_agent import _action_points, _infer_coord_mode
from click_grounding import ClickView, same_target
from remote_control import monitor_point
from ui_automation import WindowsUIAutomationBackend


class TargetingTests(unittest.TestCase):
    def setUp(self):
        self.image = Image.new("RGB", (2560, 1440))
        self.mon = dict(x=0, y=0, w=2560, h=1440)

    def test_pixel_and_normalized_proposals_remain_separate(self):
        payload = dict(action="click", x=545, y=213)
        norm = _action_points(payload, 2560, 1440, "norm_1000")[0]
        pixel = _action_points(payload, 2560, 1440, "pixel")[0]
        self.assertEqual(monitor_point(self.mon, *norm), (1395, 306))
        self.assertEqual(monitor_point(self.mon, *pixel), (545, 213))
        view = ClickView.build(self.image, norm, pixel, "norm_1000")
        for y, mode, expected in [(250, "norm_1000", (1395, 307)), (750, "pixel", (545, 213)),
                                  (813, "pixel", (545, 245))]:
            point, unit = view.resolve('{"found":true,"x":500,"y":%d}' % y)
            self.assertEqual(unit, mode)
            self.assertEqual(monitor_point(self.mon, *point), expected)

    def test_edge_crops_dpi_independent_negative_desktop_origin(self):
        view = ClickView.build(self.image, (1, 1), None, "pixel")
        point, unit = view.resolve('{"found":true,"x":1000,"y":1000}')
        self.assertEqual(unit, "pixel")
        self.assertEqual(monitor_point(dict(self.mon, x=-2560, y=200), *point), (-1, 1639))
        view = ClickView.build(self.image, (0, 0), None, "pixel")
        point, _ = view.resolve('{"found":true,"x":0,"y":0}')
        self.assertEqual(monitor_point(self.mon, *point), (0, 0))

    def test_projection_preserves_integer_pixels(self):
        for n in (1366, 1440, 1920, 2560, 3840):
            for px in range(n):
                self.assertEqual(monitor_point(dict(self.mon, w=n), px / n, 0)[0], px)

    def test_invalid_verifier_replies_and_large_corrections_are_not_actions(self):
        view = ClickView.build(self.image, (.5, .5), None, "norm_1000")
        for raw in ('{"action":"click","x":500,"y":500}', '{"found":false}',
                    '{"found":true,"x":0,"y":0}', '{"found":true,"x":1.2,"y":0}',
                    '{"found":true,"x":501,"y":499,"action":"done"}',
                    '<think>{"found":true,"x":500,"y":500}', '{"found":true,"x":1001,"y":100}',
                    'not JSON'):
            self.assertIsNone(view.resolve(raw))

    def test_target_change_is_local_to_click(self):
        fresh = self.image.copy()
        fresh.paste("white", (100, 40, 120, 60))
        self.assertTrue(same_target(self.image, fresh, (.5, .5)))
        fresh.paste("white", (1272, 712, 1288, 728))
        self.assertFalse(same_target(self.image, fresh, (.5, .5)))
        self.assertFalse(same_target(self.image, fresh.resize((960, 540)), (.5, .5)))

    def test_monitor_relative_uia_centres_include_unnamed_checkbox(self):
        win = WindowsUIAutomationBackend()
        win._uia = Mock()
        win._uia.GetFocusedControl.return_value = None
        node = Mock(ControlTypeName="CheckBoxControl", Name="", AutomationId="", HasKeyboardFocus=False,
                    IsOffscreen=False, IsPassword=False, IsEnabled=True)
        rect = node.BoundingRectangle
        rect.xcenter.return_value, rect.ycenter.return_value = -2015, 445
        rect.width.return_value, rect.height.return_value = 18, 18
        node.GetTogglePattern.return_value.ToggleState = 0
        with patch.object(win, "_role_controls", return_value=[node]):
            _, controls = win.observe(keyword="checkbox", mon=dict(self.mon, x=-2560, y=200))
            self.assertEqual(controls[0]["center_1000"], [213, 170])
            self.assertEqual(controls[0]["checked"], False)
            self.assertEqual(win.observe(mon=self.mon)[1], [])

    def test_explicit_setting_overrides_auto_detection(self):
        self.assertEqual(_infer_coord_mode(dict(model="qwen", coord_mode="pixel")), "pixel")
        self.assertEqual(_infer_coord_mode(dict(model="qwen", coord_mode="auto")), "norm_1000")
