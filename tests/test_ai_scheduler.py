"""Unit tests for cron_utils, SQLite schedule persistence, and AiTaskScheduler."""
import _paths  # noqa: F401
import datetime
import json
import tempfile
import unittest
from unittest.mock import MagicMock, patch

from ai_scheduler import AiTaskScheduler, _extract_json_object
from cron_utils import describe_cron_zh, next_run_after, validate_cron
from db import Database


class TestCronUtils(unittest.TestCase):
    def test_validate_and_normalize(self):
        self.assertEqual(validate_cron("*/30   * * * *"), "*/30 * * * *")
        self.assertEqual(validate_cron("0 9 * * MON-FRI"), "0 9 * * MON-FRI")
        for bad in ("", "*/30 * * *", "60 * * * *", "0 24 * * *", "0 0 * * * *", "0 */0 * * *"):
            with self.assertRaises(ValueError):
                validate_cron(bad)

    def test_next_run_every_30_minutes(self):
        base = datetime.datetime(2026, 12, 26, 10, 12, 45).timestamp()
        nxt = datetime.datetime.fromtimestamp(next_run_after("*/30 * * * *", base))
        self.assertEqual((nxt.year, nxt.month, nxt.day, nxt.hour, nxt.minute), (2026, 12, 26, 10, 30))

        base2 = datetime.datetime(2026, 12, 26, 10, 30, 0).timestamp()
        nxt2 = datetime.datetime.fromtimestamp(next_run_after("*/30 * * * *", base2))
        self.assertEqual((nxt2.hour, nxt2.minute), (11, 0))

    def test_next_run_weekdays_skips_weekend(self):
        # 2026-12-26 is Saturday
        sat = datetime.datetime(2026, 12, 26, 10, 0, 0).timestamp()
        nxt = datetime.datetime.fromtimestamp(next_run_after("30 9 * * 1-5", sat))
        self.assertEqual((nxt.year, nxt.month, nxt.day, nxt.hour, nxt.minute), (2026, 12, 28, 9, 30))

    def test_next_run_sunday_7_and_leap_year(self):
        sat = datetime.datetime(2026, 12, 26, 20, 0, 0).timestamp()
        nxt = datetime.datetime.fromtimestamp(next_run_after("0 10 * * 7", sat))
        self.assertEqual((nxt.year, nxt.month, nxt.day, nxt.hour, nxt.minute), (2026, 12, 27, 10, 0))

        after_2026 = datetime.datetime(2026, 1, 1, 0, 0, 0).timestamp()
        leap = datetime.datetime.fromtimestamp(next_run_after("0 8 29 2 *", after_2026))
        self.assertEqual((leap.year, leap.month, leap.day, leap.hour), (2028, 2, 29, 8))

    def test_describe_cron_zh(self):
        self.assertEqual(describe_cron_zh("*/30 * * * *"), "每 30 分钟")
        self.assertEqual(describe_cron_zh("0 * * * *"), "每小时整点")
        self.assertEqual(describe_cron_zh("0 */2 * * *"), "每 2 小时（整点）")
        self.assertEqual(describe_cron_zh("30 9 * * *"), "每天 09:30")
        self.assertEqual(describe_cron_zh("0 9 * * 1-5"), "工作日 09:00")
        self.assertEqual(describe_cron_zh("0 18 * * 1,3,5"), "每周一、三、五 18:00")
        self.assertEqual(describe_cron_zh("0 9 1 * *"), "每月 1日 09:00")


class TestJsonExtraction(unittest.TestCase):
    def test_extracts_from_fences_and_think(self):
        raw = (
            "<think>用户想每30分钟看一次群</think>\n"
            "```json\n"
            '{"title":"查看V2群","instruction":"打开微信查看V2群","cron":"*/30 * * * *"}\n'
            "```"
        )
        obj = _extract_json_object(raw)
        self.assertEqual(obj["cron"], "*/30 * * * *")


class TestAiTaskScheduler(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.db = Database(self.tmp.name)
        self.now = datetime.datetime(2026, 12, 26, 10, 10, 0).timestamp()
        self.agent_status = {"state": "idle", "task_id": ""}
        self.ai_mgr = MagicMock()
        self.ai_mgr.get_active_profile.return_value = {"name": "TestModel", "model": "gpt-test"}
        self.ai_mgr.get_status.side_effect = lambda: dict(self.agent_status)

        def fake_start(instruction, monitor_id=0, session=""):
            self.agent_status = {"state": "thinking", "task_id": "ai_sched_1"}
            return dict(self.agent_status)

        self.ai_mgr.start_task.side_effect = fake_start
        self.bus = MagicMock()

    def tearDown(self):
        self.tmp.cleanup()

    def _make_scheduler(self, llm_reply_fn):
        return AiTaskScheduler(
            self.db,
            self.ai_mgr,
            self.bus,
            text_llm_fn=llm_reply_fn,
            clock_fn=lambda: self.now,
        )

    def test_create_modify_toggle_and_delete(self):
        replies = [
            json.dumps({
                "title": "查看微信 V2 交流群",
                "instruction": "打开微信，进入「V2交流群」查看最近聊天记录并总结要点",
                "cron": "*/30 * * * *",
                "schedule_text": "每 30 分钟",
            }, ensure_ascii=False),
            json.dumps({
                "title": "查看微信 V2 交流群",
                "instruction": "打开微信，进入「V2交流群」查看最近聊天记录并总结要点",
                "cron": "0 * * * *",
                "schedule_text": "每小时整点",
                "change_summary": "已调整为每 1 小时执行一次",
            }, ensure_ascii=False),
        ]
        sched = self._make_scheduler(lambda _p, _s, _u: replies.pop(0))

        created = sched.create_from_nl("帮我每30分钟打开微信看看V2交流群聊了一些什么")
        self.assertEqual(created["title"], "查看微信 V2 交流群")
        self.assertEqual(created["cron_expr"], "*/30 * * * *")
        self.assertEqual(created["schedule_text"], "每 30 分钟")
        nxt1 = datetime.datetime.fromtimestamp(created["next_run_at"])
        self.assertEqual((nxt1.hour, nxt1.minute), (10, 30))

        updated, summary = sched.modify_from_nl(created["id"], "帮我调整至1小时查看一次")
        self.assertEqual(updated["cron_expr"], "0 * * * *")
        self.assertEqual(updated["schedule_text"], "每小时整点")
        self.assertIn("1 小时", summary)
        nxt2 = datetime.datetime.fromtimestamp(updated["next_run_at"])
        self.assertEqual((nxt2.hour, nxt2.minute), (11, 0))

        paused = sched.set_enabled(created["id"], False)
        self.assertFalse(paused["enabled"])
        self.assertIsNone(paused["next_run_at"])

        resumed = sched.set_enabled(created["id"], True)
        self.assertTrue(resumed["enabled"])
        self.assertIsNotNone(resumed["next_run_at"])

        self.assertTrue(sched.delete_task(created["id"]))
        self.assertEqual(sched.list_tasks(), [])

    def test_tick_respects_busy_agent_and_records_summary(self):
        reply = json.dumps({
            "title": "检查 V2 群消息",
            "instruction": "打开微信查看 V2 群",
            "cron": "*/30 * * * *",
            "schedule_text": "每 30 分钟",
        }, ensure_ascii=False)
        sched = self._make_scheduler(lambda _p, _s, _u: reply)
        item = sched.create_from_nl("每30分钟检查V2群")

        # Agent busy: task is queued but not started yet.
        self.agent_status = {"state": "thinking", "task_id": "ai_manual_9"}
        self.now = datetime.datetime(2026, 12, 26, 10, 30, 5).timestamp()
        sched.tick()
        self.ai_mgr.start_task.assert_not_called()
        listed = sched.list_tasks()[0]
        self.assertTrue(listed["is_queued"])
        # next_run_at already advanced to 11:00 so it cannot double-fire
        nxt = datetime.datetime.fromtimestamp(listed["next_run_at"])
        self.assertEqual((nxt.hour, nxt.minute), (11, 0))

        # Agent becomes idle -> scheduled task dispatches
        self.agent_status = {"state": "idle", "task_id": "ai_manual_9"}
        sched.tick()
        self.ai_mgr.start_task.assert_called_once()
        self.assertTrue(sched.list_tasks()[0]["is_running"])

        # Task finishes -> summary saved in both task and run history
        self.agent_status = {
            "state": "completed",
            "task_id": "ai_sched_1",
            "summary": "群内讨论了新版本定时任务方案",
        }
        sched.tick()
        done = sched.list_tasks()[0]
        self.assertFalse(done["is_running"])
        self.assertEqual(done["last_status"], "completed")
        self.assertEqual(done["last_summary"], "群内讨论了新版本定时任务方案")
        self.assertEqual(done["run_count"], 1)
        runs = sched.get_runs(item["id"])
        self.assertEqual(len(runs), 1)
        self.assertEqual(runs[0]["status"], "completed")
        self.assertEqual(runs[0]["trigger"], "cron")

    def test_reconcile_skips_missed_runs(self):
        old_ts = datetime.datetime(2026, 12, 20, 9, 0, 0).timestamp()
        item = self.db.create_ai_schedule(
            schedule_id="sch_old",
            title="旧任务",
            instruction="测试",
            raw_prompt="测试",
            cron_expr="0 9 * * *",
            schedule_text="每天 09:00",
            next_run_at=old_ts,
            enabled=True,
        )
        self.db.update_ai_schedule(item["id"], last_status="running")
        sched = self._make_scheduler(lambda _p, _s, _u: "{}")
        sched._reconcile_next_runs()
        reconciled = self.db.get_ai_schedule(item["id"])
        self.assertEqual(reconciled["last_status"], "stopped")
        self.assertGreater(reconciled["next_run_at"], self.now)

    def test_run_history_caps_at_20(self):
        item = self.db.create_ai_schedule(
            schedule_id="sch_cap",
            title="高频任务",
            instruction="测试",
            raw_prompt="测试",
            cron_expr="*/10 * * * *",
            schedule_text="每 10 分钟",
            next_run_at=self.now + 600,
        )
        for i in range(25):
            self.db.add_ai_schedule_run(
                schedule_id=item["id"],
                task_id=f"t_{i}",
                trigger="cron",
                status="completed",
                summary=f"run {i}",
                started_at=self.now + i,
                finished_at=self.now + i + 0.5,
            )
        runs = self.db.list_ai_schedule_runs(item["id"], limit=50)
        self.assertEqual(len(runs), 20)
        self.assertEqual(runs[0]["summary"], "run 24")

    def test_flask_api_endpoints(self):
        import app as app_mod

        with tempfile.TemporaryDirectory() as tmp_data:
            with patch.object(app_mod, "DATA_DIR", tmp_data):
                flask_app = app_mod.create_app(port=0, start_watcher=False, start_scheduler=False)
                sched = flask_app.extensions["ai_scheduler"]
                sched._text_llm_fn = lambda _p, _s, _u: json.dumps({
                    "title": "定时查看微信群",
                    "instruction": "打开微信查看 V2 交流群",
                    "cron": "*/30 * * * *",
                    "schedule_text": "每 30 分钟",
                }, ensure_ascii=False)
                client = flask_app.test_client()

                res = client.post(
                    "/api/ai/schedules/from-nl",
                    json={"prompt": "每30分钟打开微信看看V2交流群"},
                    environ_base={"REMOTE_ADDR": "127.0.0.1"},
                )
                self.assertEqual(res.status_code, 201)
                sid = res.get_json()["schedule"]["id"]

                lst = client.get("/api/ai/schedules", environ_base={"REMOTE_ADDR": "127.0.0.1"})
                self.assertEqual(lst.status_code, 200)
                self.assertEqual(len(lst.get_json()["schedules"]), 1)

                sched._text_llm_fn = lambda _p, _s, _u: json.dumps({
                    "title": "定时查看微信群",
                    "instruction": "打开微信查看 V2 交流群",
                    "cron": "0 * * * *",
                    "schedule_text": "每小时整点",
                    "change_summary": "已调整至每 1 小时",
                }, ensure_ascii=False)
                mod = client.post(
                    f"/api/ai/schedules/{sid}/modify-nl",
                    json={"instruction": "调整至1小时一次"},
                    environ_base={"REMOTE_ADDR": "127.0.0.1"},
                )
                self.assertEqual(mod.status_code, 200)
                self.assertEqual(mod.get_json()["schedule"]["cron_expr"], "0 * * * *")

                tog = client.post(
                    f"/api/ai/schedules/{sid}/toggle",
                    json={"enabled": False},
                    environ_base={"REMOTE_ADDR": "127.0.0.1"},
                )
                self.assertEqual(tog.status_code, 200)
                self.assertFalse(tog.get_json()["schedule"]["enabled"])

                # Manual edit updates title, content, and cron directly without calling LLM
                manual = client.put(
                    f"/api/ai/schedules/{sid}",
                    json={
                        "title": "查看产品交流群",
                        "instruction": "打开微信进入产品交流群，只总结待办事项",
                        "cron_expr": "0 9 * * 1-5",
                    },
                    environ_base={"REMOTE_ADDR": "127.0.0.1"},
                )
                self.assertEqual(manual.status_code, 200)
                ms = manual.get_json()["schedule"]
                self.assertEqual(ms["title"], "查看产品交流群")
                self.assertIn("待办事项", ms["instruction"])
                self.assertEqual(ms["schedule_text"], "工作日 09:00")

                bad_cron = client.put(
                    f"/api/ai/schedules/{sid}",
                    json={"title": "x", "instruction": "y", "cron_expr": "not a cron"},
                    environ_base={"REMOTE_ADDR": "127.0.0.1"},
                )
                self.assertEqual(bad_cron.status_code, 400)

                # Unauthorized remote device blocked
                unauth = client.get("/api/ai/schedules", environ_base={"REMOTE_ADDR": "192.168.1.99"})
                self.assertEqual(unauth.status_code, 403)

                dele = client.delete(f"/api/ai/schedules/{sid}", environ_base={"REMOTE_ADDR": "127.0.0.1"})
                self.assertEqual(dele.status_code, 200)


if __name__ == "__main__":
    unittest.main()
