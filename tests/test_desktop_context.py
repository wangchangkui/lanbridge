import _paths  # noqa: F401
import unittest
from unittest.mock import Mock, patch

from agent_skills import TaskSkills
from desktop_context import Desktop, Window, focus_window, observe_desktop


class DesktopContextTests(unittest.TestCase):
    mon = {"x": 0, "y": 0, "w": 1920, "h": 1080}

    def test_cloud_prompt_only_has_named_background_apps_and_ephemeral_ids(self):
        editor = Window(62600, 8181, "host.exe", product="My Sketchbook")
        snapshot = Desktop(Window(1, 1, "Mail"), [Window(2, 2, "OtherApp"), editor])
        executor = Mock()
        executor.observe_controls.return_value = ("textbox", [])
        with patch("desktop_context.read_desktop", return_value=snapshot):
            desktop = observe_desktop(executor, "打开 My Sketchbook", self.mon)
        self.assertEqual(desktop.matches("My Sketchbook"), [editor])
        self.assertEqual(desktop.resolve("1"), editor)
        self.assertIsNone(desktop.resolve("62600"))
        observation = str(desktop.describe(self.mon))
        for private in ("OtherApp", "62600", "8181"):
            self.assertNotIn(private, observation)

    def test_local_window_list_prefers_named_app_and_filters_hidden_duplicates(self):
        visible = Window(123, 99, "Desk.exe", minimized=True)
        hidden = Window(124, 99, "Desk.exe", hidden=True)
        others = [Window(i, i, f"OtherApp{i}") for i in range(1, 30)]
        executor = Mock()
        executor.observe_controls.return_value = ("", [])
        with patch("desktop_context.read_desktop", return_value=Desktop(background=others + [hidden, visible])):
            desktop = observe_desktop(executor, "打开 Desk", self.mon, local=True)
        self.assertEqual(len(desktop.background), 16)
        self.assertEqual(desktop.resolve("1"), visible)
        self.assertNotIn(hidden, desktop.background)

    def test_no_automatic_focus_for_multiapp_negative_or_ambiguous_goals(self):
        a, b = Window(1, 1, "Sketch"), Window(2, 2, "Writer")
        desktop = Desktop(background=[a, b])
        for instruction in ("从 Sketch 复制到 Writer", "不要打开 Writer", "打开 Sketch 然后打开 Writer"):
            self.assertIsNone(TaskSkills(instruction).target(desktop))
        self.assertIsNone(TaskSkills("打开 Sketch").target(Desktop(background=[a, Window(3, 3, "Sketch")])))
        self.assertEqual(TaskSkills("打开 Sketch").target(desktop), a)

    def test_off_monitor_and_hidden_windows_do_not_get_implicit_input(self):
        executor = Mock()
        window = Window(5, 6, "Notes", rect=(2000, 10, 2500, 500))
        with patch("desktop_context.read_desktop", return_value=Desktop(window)):
            desktop = observe_desktop(executor, "当前窗口", self.mon)
        executor.observe_controls.assert_not_called()
        self.assertIn("提示", desktop.describe(self.mon))
        self.assertFalse(focus_window(Window(5, 6, "Notes", hidden=True)))

    def test_linux_activation_rechecks_owner_and_foreground(self):
        with patch("desktop_context.sys.platform", "linux"), patch("desktop_context._xdotool") as tool:
            tool.return_value = "888"
            self.assertFalse(focus_window(Window(5, 6, "Notes")))
            tool.assert_called_once_with("getwindowpid", "5")
            tool.side_effect = ["6", "", "5"]
            self.assertTrue(focus_window(Window(5, 6, "Notes")))
            tool.assert_any_call("windowactivate", "5")
