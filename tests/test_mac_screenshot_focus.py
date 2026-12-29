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
    s = types.SimpleNamespace(root=root, _mac_shot_ctx=ctx, _closing=False,
                              _active_screenshot=None, _is_mac=True,
                              _mac_restore_root_on_show=False)
    for name in ("_mac_tuck_main_window", "_finish_mac_screenshot_session",
                 "_on_screenshot_closed", "_mac_on_app_show"):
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
        # Main window is restored only when the user brings LanBridge back.
        self.assertTrue(s._mac_restore_root_on_show)
        s._mac_on_app_show()
        self.assertEqual(root.calls, ["withdraw", "deiconify"])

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
