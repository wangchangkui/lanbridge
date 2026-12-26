"""Projection from model screenshots to physical monitor pixels, without sending input."""
import _paths  # noqa: F401
import unittest
from unittest.mock import Mock, patch

from PIL import Image

from ai_agent import _action_points, _infer_coord_mode
from click_grounding import ClickView, same_target, screen_box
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

    def test_wide_button_contains_proposal_beyond_old_distance_limit(self):
        view = ClickView.build(self.image, (1766/2560, 1058/1440), None, "norm_1000")
        raw = '{"found":true,"bbox_2d":[449,307,980,632]}'
        point, unit = view.resolve(raw)
        self.assertEqual(unit, "norm_1000")
        self.assertEqual(monitor_point(self.mon, *point), (1876, 1050))
        # A distant centre without the enclosing rectangle is still rejected.
        self.assertIsNone(view.resolve('{"found":true,"x":715,"y":470}'))

    def test_box_must_be_whole_unique_and_in_one_crop(self):
        view = ClickView.build(self.image, (.25, .3), (.75, .5), "norm_1000")
        for raw in ('{"found":true,"bbox_2d":[450,450,680,630]}',
                    '{"found":true,"bbox_2d":[0,120,1000,300]}',
                    '{"found":true,"bbox_2d":[810,320,920,350]}',
                    '{"found":true,"bbox_2d":[1,310,500,420],"action":"click"}',
                    '{"found":true,"bbox_2d":[true,120,490,260]}',
                    '{"found":true,"bbox_2d":[400,200,350,390]}'):
            self.assertIsNone(view.resolve(raw))
        self.assertIsNone(screen_box('{"found":true,"bbox_2d":[0,0,1000,1000]}'))
        self.assertIsNone(screen_box('{"found":false}'))
        self.assertIsNone(screen_box('{"found":true,"x":500,"y":500}'))
        self.assertIsNone(screen_box('{"found":true,"bbox_2d":[400,430,610,520],"action":"click"}'))
        good = '{"found":true,"bbox_2d":[440,690,560,810]}'
        self.assertEqual(view.resolve(good)[1], "pixel")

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

    def test_primary_and_zoomed_review_use_their_own_coordinate_spaces(self):
        view = ClickView.build(self.image, (.5,.5), None, "pixel")
        self.assertEqual(view.image_size, (1024,512))
        self.assertIn("1024×512",view.prompt("pixel"))
        result,_ = view.assess('{"found":true,"bbox_2d":[384,192,640,320]}',"pixel")
        fraction,_ = view.assess('{"found":true,"bbox_2d":[0.375,0.375,0.625,0.625]}',"norm_1")
        self.assertEqual(result, fraction)
        self.assertEqual(monitor_point(self.mon, *result[0]), (1280,720))
        self.assertEqual(screen_box('{"found":true,"bbox_2d":[960,540,1600,900]}',"pixel",self.image.size),
                         (.375,.375,.625,.625))

    def test_verifier_accepts_decimal_coordinates_and_safe_metadata(self):
        view = ClickView.build(self.image, (.5, .5), None, "norm_1000")
        result = view.resolve('{"found":true,"bbox_2d":[450.0,450.0,550.0,550.0],"confidence":0.91}')
        self.assertIsNotNone(result)
        self.assertIsNone(view.resolve('{"found":true,"bbox_2d":[450.0,450.0,550.0,550.0],"action":"click"}'))

    def test_wide_recovery_crop_and_screen_edge_target(self):
        view = ClickView.build(self.image, (.5, .5), None, "norm_1000", bounds=(.4, .46, .6, .54))
        self.assertEqual(view.size, (768, 256))
        edge = '{"found":true,"bbox_2d":[920,0,1000,115]}'
        self.assertIsNone(view.resolve(edge))
        view = ClickView.build(self.image, (.995, .01), None, "norm_1000")
        self.assertIsNotNone(view.resolve(edge))
