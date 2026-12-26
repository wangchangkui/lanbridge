"""Synthetic calibration and decision checks. No provider, desktop input or credentials."""
import _paths  # noqa: F401
import io
import json
import unittest
from unittest.mock import Mock, patch

from PIL import Image, ImageDraw

from agent_workflow import Workflow, control_for, nearby_control
from ai_agent import _action_points
from coordinate_calibration import CoordinateCalibration, measure, chart, MARKS, SIZE
from desktop_context import Desktop, Window


class CalibrationTests(unittest.TestCase):
    def test_chart_measurement_is_independent_of_model_name_and_claimed_unit(self):
        im = Image.open(io.BytesIO(chart()))
        self.assertEqual(im.size, SIZE)
        self.assertEqual([max(range(3), key=im.getpixel(point).__getitem__) for point in MARKS], [0, 2, 1])
        for mode, points in (("pixel", MARKS), ("norm_1", [[.15,.2],[.8,.45],[.45,.8]]),
                             ("norm_1000", [[151,201],[802,450],[450,798]])):
            result = measure(json.dumps({"points": points, "coord_mode": "invalid"}))
            self.assertEqual(result.mode, mode)
            self.assertLess(result.error, .003)

    def test_invalid_or_inconsistent_probe_never_becomes_an_action(self):
        for reply in ('{"action":"click","x":500,"y":500}', 'null', 'garbage',
                      '{"points":[[150,200],[800,450],[720,704]]}',
                      '{"points":[[150,200],[800,450],[false,800]]}',
                      '{"points":[[NaN,200],[800,450],[450,800]]}'):
            self.assertIsNone(measure(reply))

    def test_cache_by_endpoint_and_manual_override(self):
        probe = Mock(return_value=json.dumps(dict(points=MARKS)))
        calibration = CoordinateCalibration()
        profile = dict(model="any-model", base_url="http://localhost:1234")
        for _ in range(2):
            self.assertEqual(calibration.resolve(profile, probe).mode, "pixel")
        self.assertEqual(probe.call_count, 1)
        self.assertEqual(calibration.resolve(dict(profile, coord_mode="norm_1"), probe).mode, "norm_1")
        self.assertEqual(probe.call_count, 1)
        calibration.resolve(dict(profile, base_url="http://localhost:5678"), probe)
        calibration.resolve(dict(profile, model="new"), probe)
        self.assertEqual(probe.call_count, 3)

    def test_failed_probe_is_temporary(self):
        cal = CoordinateCalibration()
        probe = Mock(side_effect=[TimeoutError(), json.dumps(dict(points=MARKS))])
        with patch("coordinate_calibration.time.monotonic", return_value=100):
            self.assertEqual(cal.resolve({}, probe).mode, "norm_1000")
            self.assertIsNone(cal.resolve({}, probe).error)
        with patch("coordinate_calibration.time.monotonic", return_value=401):
            self.assertEqual(cal.resolve({}, probe).mode, "pixel")

    def test_box_overrides_stray_point_and_uses_the_actual_input_size(self):
        for unit, box in [("pixel", [480,270,800,450]), ("norm_1", [.375,.375,.625,.625]),
                          ("norm_1000", [375,375,625,625])]:
            point, _ = _action_points(dict(action="click", bbox_2d=box, x=0, y=0), 1280, 720, unit)
            self.assertEqual(point, (.5, .5))
        for box in ([0,0,1000,1000], [250,500,220,550], [-10,0,1,3], [0,0,True,20],
                    [1,2,3,float("nan")], [1,2,3], "0123"):
            with self.assertRaises(ValueError):
                _action_points(dict(action="click", bbox_2d=box), 1280, 720, "norm_1000")


class ProgressTests(unittest.TestCase):
    def test_nearby_control_binds_unique_visible_target(self):
        controls = [{"ref": "w1-1", "target": "启动", "role": "button", "center_1000": [500, 500]},
                    {"ref": "w1-2", "target": "设置", "role": "button", "center_1000": [800, 500]}]
        self.assertEqual(nearby_control({"action": "click", "aim": "启动按钮"}, controls, (.51, .49))["ref"], "w1-1")
        self.assertIsNone(nearby_control({"action": "click", "aim": "未知"}, controls, (.5, .5)))

    def test_name_binding_requires_unique_live_non_disabled_control(self):
        c = dict(role="button", target="Open", ref="p8", scope="Invoice")
        data = dict(action="click", aim=" Open ", x=4, y=3)
        self.assertEqual(control_for(data, [c])[0], c)
        self.assertTrue(control_for(data, [c,dict(c,scope="Report")])[1])
        self.assertTrue(control_for(data, [dict(c,disabled=True)])[1])
        self.assertIsNone(control_for(dict(data, aim="Op"), [c])[0])
        self.assertIsNone(control_for(dict(data, ref="stale"), [c])[0])
        self.assertIsNone(control_for(dict(data, action="type"), [c])[0])

    def test_local_change_is_seen_despite_stable_desktop_and_old_failure_is_retained(self):
        flow = Workflow("测试")
        flow.update(dict(plan=["找记录","打开详情"]))
        flow.fail(1, "原位置不可用", "查控件")
        im = Image.new("RGB", (1600, 900))
        flow.expect(2, dict(action="click",expected="显示状态"), Desktop(), im, (.5,.5))
        self.assertIn("未观察到", flow.observe(Desktop(), im))
        self.assertTrue(flow.repeated(dict(action="click"), (.5,.5)))
        ImageDraw.Draw(im).rectangle((790,440,810,460), fill="white")
        self.assertIn("目标区域变化", flow.observe(Desktop(), im))
        self.assertFalse(flow.blocker)
        flow.update(dict(verified_through=1,observation="已找到记录"))
        flow.update(dict(plan=["篡改首项"],replan=True))
        self.assertTrue(flow.completion_issue({}))
        for i in range(3,50):
            flow.expect(i,dict(action="wait"),Desktop(),im,None)
        for text in ("已找到记录","原位置不可用","打开详情"):
            self.assertIn(text,flow.prompt())
        flow.update(dict(verified_through=2,observation="详情已打开"))
        self.assertFalse(flow.completion_issue({}))

    def test_checkbox_verification_uses_stable_identity_and_rejects_disagreement(self):
        item = dict(target="Star",role="checkbox",scope="Row 5",checked=False,ref="w1-1")
        desktop = Desktop(Window(2,1,"Example"),controls=[item])
        flow = Workflow("勾选")
        image = Image.new("RGB",(200,120))
        flow.expect(1,dict(item,action="click",checked=True),desktop,image,None)
        desktop.controls = [dict(item,ref="w2-1")]
        flow.observe(desktop,image)
        self.assertIn("相反",flow.completion_issue(dict(observation="已勾选")))
        desktop.controls = [dict(item,ref="w3-1",checked=True)]
        self.assertIn("已核实",flow.observe(desktop,image))
        self.assertFalse(flow.completion_issue({}))

    def test_plan_is_monotonic_and_private_evidence_is_excluded(self):
        flow = Workflow("先定位然后核对")
        flow.update(dict(plan=["查找","勾选"],verified_through=5,observation="测试"))
        flow.update(dict(verified_through=1,observation="尚未确认"))
        flow.update(dict(verified_through=1,observation="密码 1234"))
        self.assertEqual(flow.verified,[])
        self.assertNotIn("1234",flow.prompt())
        flow.update(dict(verified_through=1,observation="查到目标"))
        flow.update(dict(plan=["查找","核实","勾选"],replan=True))
        self.assertEqual(flow.plan,["查找","核实","勾选"])
        self.assertEqual(len(flow.verified),1)
