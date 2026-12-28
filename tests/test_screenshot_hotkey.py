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


if __name__ == "__main__":
    unittest.main()
