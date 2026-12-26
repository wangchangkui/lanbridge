"""Windows desktop tests never launch software, request elevation or send input."""
import _paths  # noqa: F401
import os
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

from desktop_context import Desktop, Window
from windows_apps import AppEntry, _stem, destination_visible, parse_launch, resolve_app


class AppTests(unittest.TestCase):
    def test_launch_phrasing(self):
        for text in ("打开桌面上的WeGame 启动三角洲", "使用 WeGame 启动三角洲", "操作桌面上的WeGame，然后打开三角洲"):
            req = parse_launch(text)
            self.assertEqual((req.app, req.destination), ("WeGame", "三角洲"))
        for text in ("不要打开软件", "怎么打开 Arcade", "帮我回复用户", "打开浏览器搜索 Arcade", "打开 https://example.test"):
            self.assertIsNone(parse_launch(text))

    def test_shortcut_names_and_helper(self):
        self.assertEqual(_stem("WeGame.exe - 快捷方式.lnk"), "wegame")
        self.assertNotEqual(_stem("英雄联盟WeGame版.lnk"), "wegame")
        front = Window(1, 2, "browser.exe", product="Arcade WebHelper")
        self.assertEqual(Desktop(front).matches("arcade"), [front])
        self.assertTrue(front.mentioned("打开Arcade 启动游戏"))
        self.assertTrue(Desktop(front).native)
        self.assertFalse(Desktop(Window(3, 4, "browser.exe")).native)
        entry = AppEntry("arcade", "Arcade.exe")
        self.assertFalse(destination_visible("Arcade", front, entry))
        self.assertTrue(destination_visible("目标", Window(3, 4, "Game.exe", product="目标行动"), entry))

    def test_primary_helper_wins_over_tray_splash_and_disabled_windows(self):
        app = AppEntry("example", "example.exe")
        hidden = Window(11, 12, "example.exe", main=True, hidden=True)
        splash = Window(13, 12, "example.exe")
        disabled = Window(14, 12, "example.exe", main=True, activatable=False)
        empty = Window(16, 12, "example.exe", main=True, rect=(0, 0, 0, 0))
        helper = Window(17, 18, "browser.exe", product="Example WebHelper", main=True)
        desktop = Desktop(splash, [hidden, disabled, empty, helper])
        self.assertEqual(app.candidates(desktop), [helper])
        self.assertFalse(app.candidates(Desktop(None, [hidden, disabled, empty])))

    def test_uia_focus_validates_ownership_and_level(self):
        from ui_automation import WindowsUIAutomationBackend
        backend = WindowsUIAutomationBackend()
        backend._uia = Mock()
        control = backend._uia.ControlFromHandle.return_value
        control.NativeWindowHandle, control.ProcessId = 22, 10
        control.IsOffscreen, control.IsEnabled = False, True
        self.assertFalse(backend.request_window_focus(Window(22, 10, "App", higher_integrity=True)))
        self.assertFalse(backend.request_window_focus(Window(22, 99, "App")))
        self.assertFalse(backend.request_window_focus(Window(21, 10, "App")))
        control.SetFocus.assert_not_called()
        self.assertTrue(backend.request_window_focus(Window(22, 10, "App")))
        control.SetFocus.assert_called_once_with()

    def test_conflicting_targets_and_arguments_are_not_auto_launched(self):
        link = AppEntry("desk", r"D:\Desk.exe", "Desk.lnk")
        reg = AppEntry("desk", r"d:\DESK.exe")
        different = AppEntry("desk", r"D:\Desk.exe", "Desk.lnk", "--other")
        with patch("windows_apps.sys.platform", "win32"), patch("windows_apps._candidates") as entries:
            entries.return_value = [link, reg]
            self.assertEqual(resolve_app("Desk.exe"), link)
            for second in (different, AppEntry("desk", r"E:\Other.exe")):
                entries.return_value = [link, second]
                with self.assertRaisesRegex(ValueError, "同名"):
                    resolve_app("Desk")


@unittest.skipUnless(sys.platform == "win32", "Windows only")
class WindowsTests(unittest.TestCase):
    def test_real_shell_link(self):
        from win32com.shell import shell
        import pythoncom
        with tempfile.TemporaryDirectory() as folder:
            link = os.path.join(folder, "FixtureApp.exe - 快捷方式.lnk")
            shortcut = pythoncom.CoCreateInstance(shell.CLSID_ShellLink, None,
                                                  pythoncom.CLSCTX_INPROC_SERVER, shell.IID_IShellLink)
            shortcut.SetPath(sys.executable)
            shortcut.QueryInterface(pythoncom.IID_IPersistFile).Save(link, 1)
            with patch("windows_apps._shortcut_files", return_value=[link]), \
                    patch("windows_apps._registered_paths", return_value=[]):
                self.assertIsNone(resolve_app("Fixture"))
                selected = resolve_app("FixtureApp")
                self.assertEqual(selected.shortcut, link)
                self.assertTrue(os.path.samefile(selected.exe, sys.executable))

    def test_own_process_is_readable(self):
        from desktop_context import _windows_process
        name, _, higher = _windows_process(os.getpid())
        self.assertEqual(name.lower(), os.path.basename(sys.executable).lower())
        self.assertFalse(higher)

    def test_unaccepted_input_reported(self):
        import remote_control as rc
        with patch.object(rc, "user32", Mock()) as api:
            api.SendInput.return_value = 0
            with self.assertRaisesRegex(PermissionError, "0/2"):
                rc._send_windows_input((rc.INPUT * 2)(), 2)

    def test_cancelled_admin_prompt_keeps_original_service(self):
        import launcher
        app = Mock(port=8787, _closing=False, _svc_transitioning=False, ai_mgr=None)
        with patch("launcher.windows_admin", return_value=False), patch("launcher.messagebox") as dialog, \
                patch("launcher.request_admin_restart", return_value=False) as restart:
            dialog.askyesno.return_value = True
            launcher.LanBridgeLauncherApp.restart_as_admin(app)
            app.quit_app.assert_not_called()
            restart.assert_called_once_with(8787)
            restart.return_value = True
            launcher.LanBridgeLauncherApp.restart_as_admin(app)
            app.quit_app.assert_called_once_with()
