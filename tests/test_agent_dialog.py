import _paths  # noqa: F401
import tempfile
import unittest
from unittest.mock import Mock, patch

from PIL import Image

from agent_dialog import Conversation, control_word, guide_step, instant, shortcut_keys, watch_screen
from remote_control import HostInputInjector


class DialogHelperTests(unittest.TestCase):
    def test_frame_budget_evicts_whole_steps_and_invalidates_replaced_images(self):
        from agent_context import FrameHistory
        history = FrameHistory(limit=10)
        history.put(1, "screen", b"12345")
        history.put(1, "review", b"12", screen=(800, 400), regions=[(80, 100, 400, 200)])
        self.assertEqual(history.manifest()["1"]["areas"], ((10, 25, 50, 50),))
        history.put(2, "screen", b"abc")
        prior = history.manifest()["2"]["screen"]
        history.put(2, "screen", b"abcd")
        self.assertNotIn("1", history.manifest())
        self.assertIsNone(history.get(2, "screen", prior))
        history.put(3, "screen", b"x"*11)
        self.assertEqual(history.manifest(), {})

    def test_bounded_history_masks_private_turns(self):
        chat = Conversation()
        for n in range(16):
            chat.append("user", f"问题 {n}", "task")
        chat.append("assistant", "验证码 12345", "task")
        self.assertEqual(len(chat.turns), 12)
        self.assertEqual(chat.turns[0]["text"], "问题 5")
        self.assertNotIn("12345", chat.prompt())
        self.assertNotIn("private", guide_step("type", {"text": "private"}))
        self.assertNotIn("12345", guide_step("click", {"target": "验证码 12345"}))

    def test_replay_only_uses_complete_visible_user_instructions(self):
        chat = Conversation()
        text = "输入以下文字\n第一行  第二列"
        chat.append("user", text, "task")
        self.assertTrue(chat.turns[-1]["replayable"])
        self.assertEqual(chat.turns[-1]["text"], text)
        chat.append("assistant", "已完成", "task")
        self.assertNotIn("replayable", chat.turns[-1])
        for command in ["验证码 12345", "API   key 12345", "长" * 1200 + "12345"]:
            chat.append("user", command, "task")
            self.assertFalse(chat.turns[-1]["replayable"])
            self.assertNotIn("12345", str(chat.turns[-1]))
        chat.full_text = True
        chat.append("user", "长" * 6000, "task")
        self.assertTrue(chat.turns[-1]["replayable"])
        chat.append("user", "长" * 6001, "task")
        self.assertFalse(chat.turns[-1]["replayable"])

    def test_local_commands_use_whole_utterance(self):
        self.assertIsNone(instant("不要刷新网页"))
        self.assertIsNone(instant("往下滚并找到第六行"))
        self.assertEqual(instant("请向上滑动半页。"), ("scroll", "上", 3))
        self.assertEqual(instant("再来一点", (5, "右", 3), now=21)[0], "missing")
        self.assertEqual(control_word("暂停一下！"), "pause")
        self.assertEqual(control_word("继续"), "resume")
        self.assertEqual(control_word("停止任务"), "stop")
        self.assertFalse(control_word("继续看下一封邮件"))
        self.assertEqual(shortcut_keys("new", True), ["cmd", "t"])

    def test_screen_watch_settles_on_change_and_cancels(self):
        old, new = (Image.new("RGB", (240, 144), color) for color in ("black", "white"))
        sample = Mock(side_effect=[old, new, new])
        self.assertEqual(watch_screen(old, sample, 5, lambda _: True), (3, True))
        self.assertIsNone(watch_screen(old, sample, 1, lambda _: False))
        self.assertEqual(sample.call_count, 3)

    def test_linux_shortcuts_use_existing_x11_input_backend(self):
        with patch("remote_control.sys.platform", "linux"), patch("remote_control.subprocess.run") as run:
            injector = HostInputInjector()
            injector.inject_combo(shortcut_keys("previous", False))
            run.assert_called_once_with(["xdotool", "key", "ctrl+shift+Tab"], check=True, timeout=2)
            with self.assertRaises(ValueError):
                injector.inject_combo(["ctrl", "not-a-key"])


class DialogApiTests(unittest.TestCase):
    def setUp(self):
        import app
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        with patch.object(app, "DATA_DIR", directory.name):
            server = app.create_app(start_watcher=False, start_scheduler=False)
        self.manager = server.extensions["ai_mgr"]
        self.client = server.test_client()
        self.headers = {"X-LanBridge-Conversation": "a" * 32}

    def test_remote_auth_and_session_preferences(self):
        url = "/api/ai/control"
        body = {"action": "watch_off"}
        response = self.client.post(url, headers=self.headers, json=body,
                                    environ_overrides={"REMOTE_ADDR": "192.0.2.4"})
        self.assertEqual(response.status_code, 403)
        self.assertEqual(self.client.post(url, json={**body, "allow_all": True}).status_code, 400)
        self.assertEqual(self.client.post(url, json={"action": "review_on"}).status_code, 400)
        self.assertEqual(self.client.post(url, headers=self.headers, json=body).status_code, 200)
        self.assertFalse(self.client.get("/api/ai/status", headers=self.headers).json["task"]["watch_enabled"])
        self.assertTrue(self.client.get("/api/ai/status").json["task"]["watch_enabled"])

    def test_frame_requires_authorized_owner_and_expires_with_dialog(self):
        mgr = self.manager
        mgr._owner = "a" * 32
        mgr._task_state.update(task_id="t", state="error")
        mgr._frames.put(1, "screen", b"example")
        rev = mgr.get_status()["frames"]["1"]["screen"]
        url = f"/api/ai/frame/t/1/screen/{rev}"
        self.assertEqual(self.client.get(url).status_code, 403)
        self.assertEqual(self.client.get(url, headers=self.headers,
                                         environ_overrides={"REMOTE_ADDR": "192.0.2.4"}).status_code, 403)
        other = {"X-LanBridge-Conversation": "b" * 32}
        self.assertEqual(self.client.get(url, headers=other).status_code, 404)
        response = self.client.get(url, headers=self.headers)
        self.assertEqual((response.mimetype, response.data), ("image/jpeg", b"example"))
        self.assertIn("no-store", response.headers["Cache-Control"])
        with patch.object(mgr.db, "get_settings", return_value={"remote_control_enabled": False}):
            self.assertEqual(self.client.get(url, headers=self.headers).status_code, 403)
        mgr._chat(mgr._owner).updated -= 1801
        self.assertEqual(self.client.get(url, headers=self.headers).status_code, 404)

    def test_pause_from_speech_requires_current_task(self):
        with patch.object(self.manager, "control", return_value={}) as control:
            self.client.post("/api/ai/control", headers=self.headers,
                             json={"action": "steer", "text": "暂停一下", "task_id": "task1"})
            control.assert_called_once_with("pause", "a" * 32, "task1", text="暂停一下", name="", guide_id="")

    def test_inactive_chat_expires(self):
        self.manager._chat("test").append("user", "前次提问", "example")
        self.manager._chat("test").updated -= 1801
        self.assertFalse(self.manager.get_status(session="test")["messages"])
