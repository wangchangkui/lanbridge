import sys
import types
import unittest
from unittest.mock import MagicMock, patch

import _paths  # noqa: F401
import screenshot_tool


class ScreenshotHotkeyMacOSTests(unittest.TestCase):
    def test_is_macos_control_one_event_exact_modifiers(self):
        fake_q = types.SimpleNamespace(
            kCGEventFlagMaskControl=0x00040000,
            kCGEventFlagMaskCommand=0x00100000,
            kCGEventFlagMaskAlternate=0x00080000,
            kCGEventFlagMaskShift=0x00020000,
        )
        # Exact Control+1
        self.assertTrue(screenshot_tool._is_macos_control_one_event(18, 0x00040000, fake_q))
        # Wrong key
        self.assertFalse(screenshot_tool._is_macos_control_one_event(19, 0x00040000, fake_q))
        # Missing Control
        self.assertFalse(screenshot_tool._is_macos_control_one_event(18, 0, fake_q))
        # Extra Command / Option / Shift
        self.assertFalse(
            screenshot_tool._is_macos_control_one_event(18, 0x00040000 | 0x00100000, fake_q)
        )
        self.assertFalse(
            screenshot_tool._is_macos_control_one_event(18, 0x00040000 | 0x00080000, fake_q)
        )
        self.assertFalse(
            screenshot_tool._is_macos_control_one_event(18, 0x00040000 | 0x00020000, fake_q)
        )

    def test_macos_carbon_poll_register_consume_and_stop(self):
        fired = []
        pending = [0]
        unreg_called = []

        def _reg():
            return 0

        def _consume():
            val = pending[0]
            pending[0] = 0
            return val

        def _unreg():
            unreg_called.append(True)

        fake_lib = types.SimpleNamespace(
            lb_mac_hotkey_register_poll=_reg,
            lb_mac_hotkey_consume=_consume,
            lb_mac_hotkey_unregister=_unreg,
        )
        fake_rc = types.SimpleNamespace(load_macos_sck_dylib=lambda: fake_lib)
        mgr = screenshot_tool.GlobalHotkeyManager(on_trigger=lambda: fired.append(True))
        with patch.object(sys, "platform", "darwin"), patch.dict(
            sys.modules, {"remote_control": fake_rc}
        ):
            ok = mgr.start()
            self.assertTrue(ok)
            self.assertTrue(mgr.is_registered)
            self.assertEqual(mgr.backend, "mac-carbon")
            self.assertEqual(mgr.poll(), 0)
            self.assertEqual(fired, [])
            pending[0] = 1
            self.assertEqual(mgr.poll(), 1)
            self.assertEqual(fired, [True])
            self.assertEqual(mgr.poll(), 0)
            mgr.stop()
            self.assertFalse(mgr.is_registered)
            self.assertEqual(unreg_called, [True])

    def test_macos_falls_back_when_carbon_fails_and_no_quartz(self):
        def _fail():
            return -9878

        fake_lib = types.SimpleNamespace(
            lb_mac_hotkey_register_poll=_fail,
            lb_mac_hotkey_consume=lambda: 0,
        )
        fake_rc = types.SimpleNamespace(load_macos_sck_dylib=lambda: fake_lib)
        mgr = screenshot_tool.GlobalHotkeyManager(on_trigger=lambda: None)
        with patch.object(sys, "platform", "darwin"), patch.dict(
            sys.modules, {"remote_control": fake_rc, "Quartz": None}
        ):
            ok = mgr.start()
            self.assertFalse(ok)
            self.assertFalse(mgr.is_registered)
            self.assertIn("-9878", mgr.last_error)

    def test_macos_quartz_fallback_starts_when_carbon_unavailable(self):
        fake_rc = types.SimpleNamespace(load_macos_sck_dylib=lambda: None)
        fake_quartz = MagicMock()
        fake_quartz.kCGEventKeyDown = 10
        fake_quartz.CGEventMaskBit.return_value = 1 << 10
        fake_quartz.CGEventTapCreate.return_value = None  # Simulates missing permission cleanly

        mgr = screenshot_tool.GlobalHotkeyManager(on_trigger=lambda: None)
        with patch.object(sys, "platform", "darwin"), patch.dict(
            sys.modules, {"remote_control": fake_rc, "Quartz": fake_quartz}
        ):
            ok = mgr.start()
            self.assertFalse(ok)
            self.assertIn("Quartz", mgr.last_error)
            self.assertTrue(fake_quartz.CGEventTapCreate.called)

    def test_get_virtual_screen_rect_uses_logical_points_on_macos(self):
        fake_parent = types.SimpleNamespace(
            winfo_screenwidth=lambda: 1512,
            winfo_screenheight=lambda: 982,
        )
        with patch.object(sys, "platform", "darwin"):
            rect = screenshot_tool.get_virtual_screen_rect(fake_parent)
        self.assertEqual(rect, (0, 0, 1512, 982))

    def test_screenshot_overlay_uses_chip_btn_and_no_fullscreen_white_hover(self):
        # macOS/Linux fallback snap list has only "全屏"; must keep screen dimmed instead of bright full-screen box.
        overlay = object.__new__(screenshot_tool.ScreenshotOverlay)
        overlay._has_window_snap = False
        overlay.sel = (0, 0, 100, 100)
        overlay.hover_win_title = "全屏"
        overlay.canvas = MagicMock()
        overlay.vw = 1512
        overlay.vh = 982
        overlay._ui_font = "PingFang SC"
        overlay.canvas.bbox.return_value = (100, 20, 300, 40)
        overlay._update_hover_snap(200, 200)
        self.assertIsNone(overlay.sel)
        self.assertEqual(overlay.hover_win_title, "")
        self.assertTrue(overlay.canvas.create_text.called)
        self.assertTrue(hasattr(screenshot_tool, "_ChipBtn"))

    def test_filter_macos_window_info_zorder_and_exclusions(self):
        win_list = [
            # Own PID (LanBridge) -> excluded
            {"kCGWindowOwnerPID": 999, "kCGWindowLayer": 0, "kCGWindowAlpha": 1.0, "kCGWindowOwnerName": "LanBridge", "kCGWindowBounds": {"X": 0, "Y": 0, "Width": 500, "Height": 400}},
            # Menu bar / Dock / non-zero layers -> excluded
            {"kCGWindowOwnerPID": 10, "kCGWindowLayer": 25, "kCGWindowAlpha": 1.0, "kCGWindowOwnerName": "SystemUIServer", "kCGWindowBounds": {"X": 0, "Y": 0, "Width": 1512, "Height": 38}},
            {"kCGWindowOwnerPID": 11, "kCGWindowLayer": 3, "kCGWindowAlpha": 1.0, "kCGWindowOwnerName": "Helper", "kCGWindowBounds": {"X": 100, "Y": 100, "Width": 400, "Height": 300}},
            {"kCGWindowOwnerPID": 12, "kCGWindowLayer": -2147483623, "kCGWindowAlpha": 1.0, "kCGWindowOwnerName": "Finder", "kCGWindowBounds": {"X": 0, "Y": 0, "Width": 1512, "Height": 982}},
            # Transparent / offscreen -> excluded
            {"kCGWindowOwnerPID": 20, "kCGWindowLayer": 0, "kCGWindowAlpha": 0.0, "kCGWindowOwnerName": "Ghost", "kCGWindowBounds": {"X": 50, "Y": 50, "Width": 500, "Height": 500}},
            {"kCGWindowOwnerPID": 21, "kCGWindowLayer": 0, "kCGWindowAlpha": 1.0, "kCGWindowIsOnscreen": False, "kCGWindowOwnerName": "Hidden", "kCGWindowBounds": {"X": 50, "Y": 50, "Width": 500, "Height": 500}},
            # System owner / ignored title / tiny strip -> excluded
            {"kCGWindowOwnerPID": 30, "kCGWindowLayer": 0, "kCGWindowAlpha": 1.0, "kCGWindowOwnerName": "WindowManager", "kCGWindowBounds": {"X": 0, "Y": 0, "Width": 1512, "Height": 982}},
            {"kCGWindowOwnerPID": 31, "kCGWindowLayer": 0, "kCGWindowAlpha": 1.0, "kCGWindowOwnerName": "App", "kCGWindowName": "Fullscreen Backdrop", "kCGWindowBounds": {"X": 0, "Y": 0, "Width": 1512, "Height": 982}},
            {"kCGWindowOwnerPID": 32, "kCGWindowLayer": 0, "kCGWindowAlpha": 1.0, "kCGWindowOwnerName": "Tiny", "kCGWindowBounds": {"X": 100, "Y": 100, "Width": 30, "Height": 30}},
            # Untitled full-screen Finder desktop layer -> excluded
            {"kCGWindowOwnerPID": 33, "kCGWindowLayer": 0, "kCGWindowAlpha": 1.0, "kCGWindowOwnerName": "Finder", "kCGWindowName": "", "kCGWindowBounds": {"X": 0, "Y": 0, "Width": 1512, "Height": 982}},
            # Valid frontmost window
            {"kCGWindowOwnerPID": 100, "kCGWindowLayer": 0, "kCGWindowAlpha": 1.0, "kCGWindowOwnerName": "WeChat", "kCGWindowName": "工作群", "kCGWindowBounds": {"X": 200, "Y": 100, "Width": 800, "Height": 600}},
            # Duplicate exact rect behind WeChat -> deduplicated (frontmost wins)
            {"kCGWindowOwnerPID": 101, "kCGWindowLayer": 0, "kCGWindowAlpha": 1.0, "kCGWindowOwnerName": "Shadow", "kCGWindowName": "", "kCGWindowBounds": {"X": 200, "Y": 100, "Width": 800, "Height": 600}},
            # Valid second window partially off right/bottom edge -> clipped to viewport
            {"kCGWindowOwnerPID": 102, "kCGWindowLayer": 0, "kCGWindowAlpha": 1.0, "kCGWindowOwnerName": "Google Chrome", "kCGWindowName": "Google Chrome", "kCGWindowBounds": {"X": 1000, "Y": 600, "Width": 700, "Height": 500}},
        ]
        res = screenshot_tool._filter_macos_window_info(win_list, 0, 0, 1512, 982, own_pid=999)
        self.assertEqual(
            res,
            [
                {"rect": (200, 100, 1000, 700), "title": "WeChat · 工作群"},
                {"rect": (1000, 600, 1512, 982), "title": "Google Chrome"},
            ],
        )

    def test_enumerate_snappable_windows_macos_uses_quartz_and_fallback(self):
        fake_q = types.SimpleNamespace(
            kCGWindowListOptionOnScreenOnly=1,
            kCGWindowListExcludeDesktopElements=16,
            kCGNullWindowID=0,
            CGWindowListCopyWindowInfo=lambda opts, _wid: [
                {
                    "kCGWindowOwnerPID": 42,
                    "kCGWindowLayer": 0,
                    "kCGWindowAlpha": 1.0,
                    "kCGWindowOwnerName": "Safari",
                    "kCGWindowName": "Docs",
                    "kCGWindowBounds": {"X": 10, "Y": 40, "Width": 800, "Height": 600},
                }
            ]
            if opts == 17
            else [],
        )
        with patch.object(sys, "platform", "darwin"), patch.dict(sys.modules, {"Quartz": fake_q}):
            wins = screenshot_tool.enumerate_snappable_windows(0, 0, 1512, 982)
        self.assertEqual(wins[0], {"rect": (10, 40, 810, 640), "title": "Safari · Docs"})
        self.assertEqual(wins[-1], {"rect": (0, 0, 1512, 982), "title": "全屏"})

        with patch.object(sys, "platform", "darwin"), patch.dict(sys.modules, {"Quartz": None}):
            fb = screenshot_tool.enumerate_snappable_windows(0, 0, 1512, 982)
        self.assertEqual(fb, [{"rect": (0, 0, 1512, 982), "title": "全屏"}])

    def test_macos_hover_snap_dedups_and_keeps_empty_desktop_dimmed(self):
        overlay = object.__new__(screenshot_tool.ScreenshotOverlay)
        overlay._has_window_snap = True
        overlay.snap_windows = [
            {"rect": (100, 100, 500, 400), "title": "Safari"},
            {"rect": (0, 0, 1512, 982), "title": "全屏"},
        ]
        overlay.sel = None
        overlay.hover_win_title = ""
        overlay.vw, overlay.vh = 1512, 982
        overlay._ui_font = "PingFang SC"
        overlay.canvas = MagicMock()
        overlay.canvas.bbox.return_value = (100, 20, 300, 40)
        overlay._bright_cv = MagicMock()
        scheduled = []
        overlay._schedule_drag_render = lambda **kw: scheduled.append(kw)

        with patch.object(sys, "platform", "darwin"):
            overlay._update_hover_snap(200, 200)
            overlay._update_hover_snap(250, 250)  # same window -> no extra redraw
            self.assertEqual(overlay.sel, (100, 100, 500, 400))
            self.assertEqual(overlay.hover_win_title, "Safari")
            self.assertEqual(len(scheduled), 1)

            overlay._update_hover_snap(1200, 800)  # empty desktop -> stay dimmed
            self.assertIsNone(overlay.sel)
            self.assertEqual(overlay.hover_win_title, "")
            self.assertTrue(overlay._bright_cv.place_forget.called)

    def test_macos_fast_viewport_draws_inner_border_and_unoccluded_badge(self):
        overlay = object.__new__(screenshot_tool.ScreenshotOverlay)
        overlay.phase = "hover"
        overlay.annotations = []
        overlay.current_tool = None
        overlay.sel = (0, 24, 1512, 982)  # y1 < 34 (edge-touching maximized window)
        overlay.hover_win_title = "微信"
        overlay._scale_x = 2.0
        overlay._scale_y = 2.0
        overlay._ui_font = "PingFang SC"
        overlay._drag_mode = None
        overlay._crop_img_item = 1
        overlay._bright_img_id = 2
        overlay.canvas = MagicMock()
        overlay._bright_cv = MagicMock()

        with patch.object(sys, "platform", "darwin"):
            overlay._render_selection_box(is_hover=True, cursor_pt=(400, 400))

        # Inner 2px border + unoccluded badge drawn on _bright_cv; magnifier skipped (would be hidden)
        self.assertTrue(overlay._bright_cv.create_rectangle.called)
        self.assertTrue(overlay._bright_cv.create_text.called)
        badge_text = overlay._bright_cv.create_text.call_args.kwargs["text"]
        self.assertIn("微信", badge_text)
        self.assertIn("3024 × 1916", badge_text)
        self.assertEqual(overlay.canvas.create_text.call_count, 0)


if __name__ == "__main__":
    unittest.main()
