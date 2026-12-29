import types
import unittest
from unittest.mock import MagicMock, patch

import _paths  # noqa: F401
import launcher


class _FakeRoot:
    def __init__(self, mapped=True, state="normal", children=()):
        self._mapped = mapped
        self._state = state
        self._children = list(children)
        self.calls = []

    def winfo_ismapped(self):
        return self._mapped

    def state(self):
        return self._state

    def withdraw(self):
        self.calls.append("withdraw")
        self._mapped = False

    def deiconify(self):
        self.calls.append("deiconify")
        self._mapped = True

    def lower(self):
        self.calls.append("lower")

    def winfo_children(self):
        return self._children

    def after(self, _ms, fn):
        fn()


def _stub(root, ctx):
    s = types.SimpleNamespace(
        root=root,
        _mac_shot_ctx=ctx,
        _closing=False,
        _active_screenshot=None,
        _is_mac=True,
        _is_win=False,
        _mac_restore_root_on_show=False,
        _mac_suppress_reopen_until=0.0,
        _ui_cb_queue=MagicMock(),
    )
    for name in (
        "_mac_tuck_main_window",
        "_finish_mac_screenshot_session",
        "_on_screenshot_closed",
        "_mac_on_app_show",
        "_mac_reopen_suppressed",
        "_bring_to_front",
        "schedule_show",
        "_open_screenshot_overlay",
    ):
        setattr(s, name, types.MethodType(getattr(launcher.LanBridgeLauncherApp, name), s))
    return s


class MacScreenshotFocusTests(unittest.TestCase):
    def test_background_hotkey_hides_main_window_and_returns_focus(self):
        root = _FakeRoot(mapped=True)
        s = _stub(root, {"was_active": False, "hid_root": False})
        s._mac_tuck_main_window()
        self.assertEqual(root.calls, ["withdraw"])
        with patch.object(launcher, "macos_hide_app") as hide:
            s._on_screenshot_closed()
            hide.assert_called_once()
        # Main window is restored only when the user brings LanBridge back after cooldown.
        s._mac_suppress_reopen_until = 0.0
        self.assertTrue(s._mac_restore_root_on_show)
        s._mac_on_app_show()
        self.assertEqual(root.calls, ["withdraw", "deiconify"])

    def test_tucks_minimized_window_too(self):
        root = _FakeRoot(mapped=False, state="iconic")
        s = _stub(root, {"was_active": False, "hid_root": False})
        s._mac_tuck_main_window()
        self.assertEqual(root.calls, ["withdraw"])
        self.assertTrue(s._mac_shot_ctx["hid_root"])

    def test_reopen_suppressed_during_screenshot_and_cooldown(self):
        import time

        root = _FakeRoot(mapped=False, state="withdrawn")
        s = _stub(root, None)
        s._active_screenshot = object()
        s.schedule_show()
        s._bring_to_front()
        s._mac_restore_root_on_show = True
        s._mac_on_app_show()
        s._ui_cb_queue.put.assert_not_called()
        self.assertEqual(root.calls, [])

        # Also suppressed during brief cooldown after close
        s._active_screenshot = None
        s._mac_suppress_reopen_until = time.monotonic() + 2.0
        s.schedule_show()
        s._bring_to_front()
        s._ui_cb_queue.put.assert_not_called()
        self.assertEqual(root.calls, [])

    def test_missing_screen_permission_prompts_instead_of_wallpaper_shot(self):
        root = _FakeRoot(mapped=True)
        s = _stub(root, None)
        s._mac_screen_ok = True
        s._refresh_remote_ui_state = MagicMock()
        s.reauthorize_macos_permissions = MagicMock()
        fake_mb = MagicMock()
        fake_mb.askyesno.return_value = True
        with patch.object(launcher, "macos_has_screen_capture_access", return_value=False), \
                patch.object(launcher, "messagebox", fake_mb), \
                patch.object(launcher, "ScreenshotOverlay") as ov:
            s._open_screenshot_overlay()
            ov.assert_not_called()
            fake_mb.askyesno.assert_called_once()
            s.reauthorize_macos_permissions.assert_called_once()

    def test_foreground_use_keeps_main_window_and_focus(self):
        root = _FakeRoot(mapped=True)
        s = _stub(root, {"was_active": True, "hid_root": False})
        s._mac_tuck_main_window()
        with patch.object(launcher, "macos_hide_app") as hide:
            s._on_screenshot_closed()
            hide.assert_not_called()
        self.assertEqual(root.calls, [])

    def test_follow_up_dialog_is_not_hidden(self):
        dialog = MagicMock(spec=launcher.tk.Toplevel)
        dialog.winfo_exists.return_value = True
        dialog.winfo_ismapped.return_value = True
        root = _FakeRoot(mapped=True, children=[dialog])
        s = _stub(root, {"was_active": False, "hid_root": False})
        s._mac_tuck_main_window()
        with patch.object(launcher, "macos_hide_app") as hide:
            s._on_screenshot_closed()
            hide.assert_not_called()
        self.assertEqual(root.calls, ["withdraw", "deiconify", "lower"])


if __name__ == "__main__":
    unittest.main()
