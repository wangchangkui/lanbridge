import _paths  # noqa: F401
import io, threading, unittest
from agent_stream import StreamTurn, ModelOutputError
from agent_workflow import Workflow

class FreefallIntegrationTests(unittest.TestCase):
    def test_openai_stream_is_guarded_and_previewed(self):
        import json
        rows = [
            {"choices":[{"index":0,"delta":{"content":"{\"plan\":["}}]},
            {"choices":[{"index":0,"delta":{"content":"\"open\"]}"}, "finish_reason":"stop"}]},
        ]
        data = b"".join(("data: "+json.dumps(row)+"\n\n").encode() for row in rows) + b"data: [DONE]\n\n"
        turn = StreamTurn(threading.Event())
        self.assertEqual(turn.read(io.BytesIO(data), "openai_chat"), '{"plan":["open"]}')
        self.assertEqual(turn.snapshot()[1], ("open",))
        self.assertEqual(turn.pieces, 2)

    def test_truncated_stream_is_never_a_plan(self):
        turn = StreamTurn(threading.Event())
        with self.assertRaises(ModelOutputError):
            turn.read(io.BytesIO(b'data: {"choices":[{"delta":{"content":"{\\"action\\":\\"click\\"}"}}]}\n\n'), "openai_chat")

    def test_cancelled_stream_stops_before_return(self):
        event = threading.Event(); event.set()
        with self.assertRaises(ModelOutputError):
            StreamTurn(event).read(io.BytesIO(b""), "openai_chat")

    def test_plan_queue_commits_only_verified_workflow(self):
        from agent_decision import plan_queue
        workflow = Workflow("打开浏览器然后搜索文档")
        with plan_queue(workflow) as queue:
            queue.preview(["打开浏览器", "搜索文档"])
            self.assertEqual(queue.current(), "打开浏览器")
            workflow.plan = ["打开浏览器", "搜索文档"]
            queue.sync(workflow)
            self.assertEqual(queue.current(), "打开浏览器")
            workflow.verified.append("浏览器已经打开")
            queue.sync(workflow)
            self.assertEqual(queue.current(), "搜索文档")
