import _paths  # noqa: F401
import unittest
from unittest.mock import patch

from PIL import Image

from agent_context import TaskMemory
from agent_read_progress import ReadProgress
from agent_workflow import Workflow
from desktop_context import Desktop
from freefall_gate import ChangeGate


class ReadProgressTests(unittest.TestCase):
    def setUp(self):
        self.stream = ReadProgress()
        self.im = Image.new("RGB", (512, 256))
        self.stream.observe(Desktop(), self.im)

    def test_rotating_ref_ids_and_reordered_results_do_not_count_as_progress(self):
        first = dict(role="button", target="选择", ref="w2-7", scope="row1")
        second = dict(first, scope="row2",ref="w2-8")
        for i in range(6):
            controls = [dict(first,ref=f"w{i+3}-1"),dict(second,ref=f"w{i+3}-2")]
            self.stream.search(dict(keyword="选择"))
            self.stream.observe(Desktop(controls=controls if i%2 else controls[::-1]), self.im)
        self.assertIn("没有新控件", self.stream.pause_reason)
        self.stream.search(dict(keyword="选择"))
        self.stream.observe(Desktop(controls=[dict(first,scope="row3")]),self.im)
        self.assertEqual(self.stream.stalled,0)

    def test_heartbeat_does_not_unblock_queries_and_animation_is_bounded(self):
        gate = ChangeGate()
        self.assertTrue(gate.check(self.im, 0)[1])
        self.assertEqual(gate.check(self.im, 3)[:2],(True,False))
        with patch("agent_read_progress.time.monotonic", return_value=10000000):
            for _ in range(2):
                self.stream.inspect("")
                self.stream.observe(Desktop(),self.im)
        self.assertEqual(self.stream.stalled,2)
        for i in range(4):
            self.stream.inspect("未确认")
            self.stream.observe(Desktop(),Image.new("RGB",self.im.size,"white" if i%2==0 else "black"))
        self.assertIn("没有新读数", self.stream.pause_reason)

    def test_history_queries_cannot_rediscover_their_own_log_rows(self):
        memory = TaskMemory("测试")
        for n in range(8):
            memory.observe(n+1,Desktop(),None,False)
            memory.recall({})
            self.stream.recall(memory.selected)
            memory.record("查询没有新资料",lookup=True)
        self.assertEqual(memory.selected,[])
        self.assertIn("没有新记录",self.stream.pause_reason)

    def test_filtering_the_tree_is_not_an_application_state_change(self):
        for before,after in ((True,False),(False,True)):
            flow = Workflow("测试")
            flow.expect(1,dict(action="click",expected="创建成功"),Desktop(),self.im,None,filtered=before)
            flow.observe(Desktop(controls=[dict(ref="w1-2",target="item")]),self.im,filtered=after)
            self.assertIn("未观察到",flow.blocker)

    def test_new_search_name_not_overridden_by_preceding_failure(self):
        self.stream.search(dict(keyword="Open",role="button"))
        self.stream.observe(Desktop(),self.im)
        self.assertEqual(self.stream.search(dict(keyword="Save",role="button")),("Save",0))
