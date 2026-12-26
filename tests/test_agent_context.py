import _paths  # noqa: F401
import io
import unittest

from PIL import Image

from agent_context import TaskMemory, detail_frame, full_frame, read_detail
from desktop_context import Desktop, Window


class ScreenContextTests(unittest.TestCase):
    def test_entire_display_and_all_four_corners_survive_encoding(self):
        im = Image.new("RGB", (2560, 1440))
        for x, y in ((0, 0), (2500, 0), (0, 1380), (2500, 1380)):
            im.paste("white", (x, y, x + 60, y + 60))
        for model, limit, expected in (("other", 3840, (2560, 1440)), ("qwen", 3840, (2560, 1440)),
                                       ("qwen", 960, (960, 540))):
            data, size = full_frame(im, {"model": model}, limit)
            self.assertEqual(size, expected)
            with Image.open(io.BytesIO(data)) as encoded:
                self.assertEqual(encoded.size, expected)
                for x in (2, encoded.width - 3):
                    for y in (2, encoded.height - 3):
                        self.assertGreater(encoded.getpixel((x, y))[0], 245)

    def test_portrait_and_edge_inspection(self):
        im = Image.new("RGB", (1080, 1920))
        im.paste("white", (1040, 1880, 1080, 1920))
        self.assertEqual(full_frame(im, {}, 3840)[1], (1080, 1920))
        with Image.open(io.BytesIO(detail_frame(im, 1, 1))) as detail:
            self.assertEqual(detail.size, (1280, 800))
            self.assertGreater(detail.getpixel((1279, 799))[0], 245)
        self.assertEqual(read_detail('{"reading":"42","action":"click"}'), "")
        self.assertEqual(read_detail('<think>hidden</think>{"reading":"42"}'), "42")


class TaskMemoryTests(unittest.TestCase):
    def test_long_task_can_recall_an_omitted_step_by_number_and_keyword(self):
        memory = TaskMemory("查找库存")
        desktop = Desktop(Window(3, 4, "Inventory"))
        for number in range(1, 201):
            memory.observe(number, desktop, desktop, True)
            if number == 3:
                memory.remember_finding("库存 428")
            memory.record("拣货编号 BLUE-42" if number == 17 else "等待界面刷新，继续核对库存和价格")
        self.assertNotIn("BLUE-42", memory.prompt(900))
        self.assertIn("库存 428", memory.findings_prompt())
        for request in ({"from_step": 17}, {"keyword": "blue-42"}):
            memory.recall(request)
            query = memory.prompt(900)
            self.assertIn("#17 Inventory 拣货编号 BLUE-42", query)
            self.assertIn("#200", query)
            self.assertLess(len(query), 1024)
        self.assertEqual(len(memory.steps), 200)

    def test_sensitive_fields_and_other_tasks_are_excluded(self):
        memory = TaskMemory("搜索蓝色")
        memory.observe(1, Desktop(), None, False)
        memory.record("输入", {"action": "type", "text": "蓝色", "purpose": "search"})
        memory.observe(2, Desktop(focus="密码框"), Desktop(), True)
        memory.evidence({"finding": "never-repeat", "observation": "never-repeat"})
        memory.record("输入", {"action": "type", "text": "never-repeat"})
        self.assertIn("搜索词 蓝色", memory.prompt())
        self.assertNotIn("never-repeat", memory.prompt() + memory.findings_prompt())
        self.assertNotIn("蓝色", TaskMemory("另一个任务").prompt())
