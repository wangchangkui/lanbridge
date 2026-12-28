"""Offline integration tests. No personal profiles, external sites or host input."""
import _paths  # noqa: F401
import socket
from pathlib import Path
import threading
import unittest
from unittest.mock import Mock, patch

from control_tree import comparable_controls
from playwright_bridge import PageControls, PlaywrightBridge, installed_browser, sync_playwright
from ui_automation import HybridUIExecutor


@unittest.skipUnless(sync_playwright, "Playwright not installed")
class BrowserTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.pw = sync_playwright().start()
        cls.addClassCleanup(cls.pw.stop)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            cls.endpoint = f"http://127.0.0.1:{sock.getsockname()[1]}"
            args = [f"--remote-debugging-port={sock.getsockname()[1]}"]
        try:
            cls.browser = cls.pw.chromium.launch(headless=True, args=args)
        except Exception:
            if not installed_browser():
                raise unittest.SkipTest("No local Chromium browser")
            cls.browser = cls.pw.chromium.launch(executable_path=installed_browser(), headless=True, args=args)
        cls.addClassCleanup(cls.browser.close)

    def setUp(self):
        self.page = self.browser.new_page()
        self.addCleanup(self.page.close)
        self.page.set_content("""
            <input type=search aria-label="Search" value="private value">
            <input type=password aria-label="password label" value="private password">
            <button hidden>Invisible</button>
            <table>
              <tr><th>Alpha</th><td><input type=checkbox aria-label="Select"></td></tr>
              <tr><th>Beta</th><td><input type=checkbox aria-label="Select"></td></tr>
            </table>
            <button disabled>Disabled</button>
            <button id=mark onclick="this.textContent='OK'">Mark</button>
        """)
        self.snapshot = PageControls()
        self.addCleanup(self.snapshot.clear)
        self.stop = threading.Event()

    def test_phone_chat_controls_preserve_viewport_and_never_stop_on_submit(self):
        # Load the shipped drawer, but no network, physical input, or remote desktop.
        root = Path(__file__).resolve().parents[1]
        html = (root / "web/templates/index.html").read_text(encoding="utf-8")
        page = self.page
        errors = []
        page.on("pageerror", lambda err: errors.append(str(err)))
        page.set_default_timeout(4000)
        page.set_viewport_size(dict(width=375, height=812))
        page.set_content(html[html.index('<section id="remoteSection"'):].split("<script")[0])
        page.add_style_tag(path=str(root / "web/static/css/style.css"))
        page.evaluate("""() => {
            document.body.replaceChildren(document.getElementById('remoteSection'));
            remoteSection.hidden = false;
            remoteGate.hidden = true;
            document.body.className = "remote-connected";
            remoteStageWrap.hidden = false;
            window.LanBridgeRemote = {isConnected: () => true};
            window.calls = [];
            const task = {task_id:"", state:"idle", step:0, updated_at:1, allow_all:false, messages:[], model_log:[], steps_log:[]};
            window.fetch = async (url, opts) => {
                const data = JSON.parse(opts.body || "{}");
                if (url === "/api/ai/permission" && opts.method === "POST") {
                    task.allow_all = data.allow_all;
                    task.updated_at++;
                    return new Response(JSON.stringify({ok:true, task}));
                }
                if (opts.method === "POST") {
                    calls.push([url, data, opts.headers["X-LanBridge-Conversation"]]);
                    task.updated_at++;
                    task.task_id = "one";
                    task.state = data.action === "pause" ? "paused" : url.endsWith("/stop") ? "stopped" : "thinking";
                    task.messages.push({role:"user",text:data.text || data.instruction || data.action});
                    task.steps_log = Array.from({length:60}, (_,i) => ({step:i+1,action:"测试步骤"}));
                }
                return new Response(JSON.stringify({ok:true,task,capabilities:{}}));
            };
        }""")
        page.add_script_tag(path=str(root / "web/static/js/ai_control.js"))
        page.click("#ctrlModeAiBtn")
        height = page.locator("#remoteViewport").evaluate("e => e.clientHeight")
        self.assertEqual(page.locator("#aiEngineSummary, #aiOpenBrowser, #aiBackendStatus").count(), 0)
        page.fill("#aiPromptInput", "查日历")
        for mode, label in [("all", "全部允许"), ("ask", "逐次确认")]:
            page.click("#aiPermissionBtn")
            page.click(f'#aiPermissionDialog [data-permission="{mode}"]')
            page.wait_for_function("label => !aiPermissionDialog.open && aiPermissionLabel.textContent === label", arg=label)
            self.assertEqual(page.input_value("#aiPromptInput"), "查日历")
        for width, viewport_height in [(320, 640), (844, 390), (1280, 800), (375, 812)]:
            page.set_viewport_size(dict(width=width, height=viewport_height))
            row = page.locator(".ai-command-row")
            self.assertTrue(row.evaluate("e => e.scrollWidth <= e.clientWidth"))
            self.assertEqual(row.locator("input, button").evaluate_all("els => els.map(e => e.id)"),
                             ["aiHoldTalkBtn", "aiPromptInput", "aiPermissionBtn", "aiRunBtn"])
            self.assertGreaterEqual(page.locator("#aiPromptInput").bounding_box()["width"], 110)
        page.click("#aiRunBtn")
        page.click("#aiPauseBtn")
        page.wait_for_function("aiPauseBtn.textContent === '继续'")
        page.fill("#aiPromptInput", "只查周五")
        page.press("#aiPromptInput", "Enter")
        page.wait_for_function("aiMessages.innerText.includes('只查周五')")
        page.click("#aiLogTab")
        self.assertEqual(page.locator("#remoteViewport").evaluate("e => e.clientHeight"), height)
        self.assertTrue(page.locator("#aiOperationLogList").evaluate("e => e.clientHeight < e.scrollHeight"))
        page.set_viewport_size(dict(width=844, height=390))
        desktop = page.locator("#remoteViewport").bounding_box()
        drawer = page.locator("#remoteAiDrawer").bounding_box()
        self.assertLessEqual(desktop["x"] + desktop["width"], drawer["x"] + 1)
        page.click("#aiChatTab")
        page.click("#aiStopBtn")
        page.wait_for_function("aiStopBtn.hidden")
        calls = page.evaluate("calls")
        self.assertEqual([c[0] for c in calls], ["/api/ai/start", "/api/ai/control", "/api/ai/control", "/api/ai/stop"])
        self.assertEqual(calls[2][1], dict(action="steer", task_id="one", text="只查周五"))
        self.assertRegex(calls[0][2], "^[a-f0-9]{32}$")
        self.assertEqual(len({c[2] for c in calls}), 1)
        self.assertEqual(errors, [])

    def test_replay_confirms_selected_instruction_and_never_steers_a_live_task(self):
        root = Path(__file__).resolve().parents[1]
        html = (root / "web/templates/index.html").read_text(encoding="utf-8")
        page = self.page
        errors = []
        page.on("pageerror", lambda err: errors.append(str(err)))
        page.set_default_timeout(4000)
        page.set_viewport_size(dict(width=320, height=640))
        page.set_content(html[html.index('<section id="remoteSection"'):].split("<script")[0])
        page.add_style_tag(path=str(root / "web/static/css/style.css"))
        page.evaluate("""() => {
            document.body.replaceChildren(remoteSection);
            document.body.className = "remote-connected";
            remoteSection.hidden = remoteStageWrap.hidden = false;
            remoteGate.hidden = true;
            window.LanBridgeRemote = {isConnected: () => true, getActiveMonitor: () => 2};
            window.calls = [];
            window.task = {task_id:"b", state:"completed", updated_at:1, model_log:[], steps_log:[],
                messages:[
                    {role:"user", text:"查找 <文件>  A", task_id:"a", replayable:true},
                    {role:"assistant", text:"已完成", task_id:"a"},
                    {role:"user", text:"（敏感内容已隐藏）", task_id:"b", replayable:false},
                    {role:"user", text:"打开日历", task_id:"b", replayable:true},
                    {role:"assistant", text:"已打开", task_id:"b"}
                ]};
            window.fetch = async (url, opts) => {
                if (opts.method === "POST") {
                    calls.push([url, JSON.parse(opts.body)]);
                    Object.assign(task, {task_id:"c", state:"thinking", updated_at:task.updated_at+1});
                }
                return new Response(JSON.stringify({ok:true,task,capabilities:{}}));
            };
        }""")
        page.add_script_tag(path=str(root / "web/static/js/ai_control.js"))
        page.click("#ctrlModeAiBtn")
        page.fill("#aiPromptInput", "还未发送的草稿")
        buttons = page.locator("#aiMessages .ai-replay")
        buttons.first.wait_for()
        self.assertEqual(buttons.count(), 2)
        buttons.last.click()
        self.assertEqual(page.text_content("#aiReplayText"), "打开日历")
        page.click("#aiReplayCancel")
        self.assertEqual(page.evaluate("calls"), [])
        page.click("#aiHistoryBtn")
        page.locator("#aiHistoryList .ai-replay").first.click()
        self.assertEqual(page.text_content("#aiReplayText"), "查找 <文件>  A")
        page.press("#aiReplayCancel", "Escape")
        self.assertFalse(page.is_visible("#aiReplayDialog"))
        self.assertEqual(page.evaluate("calls"), [])
        page.locator("#aiHistoryList .ai-replay").first.click()
        page.evaluate("() => { aiReplayConfirm.click(); aiReplayConfirm.click(); }")
        page.wait_for_function("aiRunBtn.textContent === '补充'")
        self.assertEqual(page.evaluate("calls"), [["/api/ai/start", {
            "instruction": "查找 <文件>  A", "monitor": 2, "guide_id": ""}]])
        self.assertEqual(page.input_value("#aiPromptInput"), "还未发送的草稿")
        self.assertTrue(buttons.first.is_disabled())
        self.assertFalse(page.is_visible("#aiToolsDialog"))
        page.evaluate("() => { task.state = 'completed'; task.updated_at++; LanBridgeAI.refreshTask(); }")
        buttons.first.click()
        page.evaluate("LanBridgeAI.onRemoteDisconnected()")
        self.assertFalse(page.is_visible("#aiReplayDialog"))
        self.assertEqual(page.text_content("#aiReplayText"), "")
        self.assertEqual(buttons.count(), 0)
        self.assertEqual(len(page.evaluate("calls")), 1)
        self.assertEqual(errors, [])

    def test_phone_frame_viewer_is_lazy_step_specific_and_clears_on_disconnect(self):
        root = Path(__file__).resolve().parents[1]
        html = (root / "web/templates/index.html").read_text(encoding="utf-8")
        page = self.page
        errors = []
        page.on("pageerror", lambda err: errors.append(str(err)))
        page.set_default_timeout(4000)
        page.set_viewport_size(dict(width=375, height=812))
        page.set_content(html[html.index('<div id="remoteStageWrap"'):].split("<script")[0])
        page.add_style_tag(path=str(root / "web/static/css/style.css"))
        page.evaluate("""() => {
            document.body.replaceChildren(document.getElementById('remoteStageWrap'));
            document.body.className = "remote-connected";
            remoteStageWrap.hidden = false;
            window.LanBridgeRemote = {isConnected: () => true, getToken: () => "test"};
            window.calls = [];
            const entry = {step:3, monitor_id:1, image:[960,540], screen:[1920,1080],elapsed_ms:8300,
                output:{action:"click",aim:"启动游戏"}, points:[{percent:[75,70],pixel:[1440,756]}],
                calibration:"自动校准 · 0–1000", target_box:[67,65,16,10], progress:[1,3]};
            window.task = {task_id:"test", state:"paused", step:3, updated_at:3, messages:[],
                model_log:[entry], steps_log:[
                    {step:1, kind:"observation", x:.52, y:.7, action:"局部复核通过"},
                    {step:3, kind:"retry", action:"未能确认唯一完整目标，未点击"}],
                frames:{1:{screen:1}, 3:{screen:2, review:3, monitor_id:1,
                    areas:[[65,60,20,20],[10,20,20,20]]}}};
            window.fetch = async (url, opts) => {
                if (!url.includes("/frame/")) return new Response(JSON.stringify({ok:true, task, capabilities:{}}));
                calls.push([url, opts.cache, opts.headers.Authorization, opts.headers['X-LanBridge-Conversation']]);
                const crop = url.includes('/review/');
                const canvas = document.createElement("canvas");
                canvas.width = crop ? 384 : 960;
                canvas.height = crop ? 432 : 540;
                const ctx = canvas.getContext("2d");
                ctx.fillStyle = "#b7c8db";
                ctx.fillRect(0,0,960,540);
                ctx.fillStyle = "#ffffff";
                ctx.fillRect(50,40,860,460);
                ctx.fillStyle = "#243954";
                ctx.font = "32px sans-serif";
                ctx.fillText("测试画面",100,100);
                ctx.fillStyle = "#146465";
                ctx.fillRect(640,350,160,56);
                ctx.fillStyle = "white";
                ctx.fillText("启动游戏",655,390);
                return new Response(await new Promise(resolve => canvas.toBlob(resolve, "image/jpeg")));
            };
        }""")
        page.add_script_tag(path=str(root / "web/static/js/ai_control.js"))
        page.click("#ctrlModeAiBtn")
        page.click("#aiLogTab")
        page.wait_for_selector("#aiFramesOpen")
        self.assertEqual(page.evaluate("calls"), [])
        page.click("#aiOperationLogList [data-step='3'] .ai-step-frame")
        page.wait_for_selector("#aiFrameImage")
        self.assertIn("未点击", page.inner_text("#aiFrameInfo"))
        self.assertIn("显示器 2 · 960×540", page.inner_text("#aiFrameSize"))
        self.assertEqual(page.locator("#aiFrameOverlay .frame-area").count(), 2)
        self.assertEqual(page.eval_on_selector("#aiFrameOverlay .frame-bound", "e=>e.style.width"), "16%")
        self.assertEqual(page.eval_on_selector("#aiFrameOverlay .frame-proposal", "e=>e.style.left"), "75%")
        page.click("#aiFramePlus")
        self.assertTrue(page.eval_on_selector("#aiFrameStage", "e=>e.scrollWidth>e.clientWidth"))
        page.click("#aiFrameMarks")
        self.assertFalse(page.is_visible("#aiFrameOverlay"))
        self.assertEqual(len(page.evaluate("calls")), 1)
        page.click("#aiFrameCrop")
        page.wait_for_function("aiFrameSize.innerText.includes('384×432')")
        self.assertEqual(page.evaluate("calls[1].slice(0,3)"), ["/api/ai/frame/test/3/review/3","no-store","Bearer test"])
        self.assertRegex(page.evaluate("calls[1][3]"), "^[a-f0-9]{32}$")
        page.click("#aiFramePrev")
        page.wait_for_function("aiFrameStep.value === '1' && !aiFrameSheet.hidden")
        self.assertTrue(page.is_hidden("#aiFrameCrop"))
        self.assertEqual(page.locator("#aiFrameOverlay .frame-checked").count(), 1)
        page.click("#aiFrameNext")
        page.click("#aiFrameMarks")
        for width, height in [(320, 640), (844, 390)]:
            page.set_viewport_size(dict(width=width, height=height))
            page.wait_for_selector("#aiFrameImage", timeout=12000)
            self.assertTrue(page.eval_on_selector("#aiFrameDialog",
                "e=>e.scrollWidth<=e.clientWidth && e.scrollHeight<=e.clientHeight"))
        page.click("#aiFrameClose")
        page.click("#aiModelOpen")
        self.assertIn("自动校准",page.inner_text("#aiModelBody"))
        self.assertIn("已核实 1 / 3",page.inner_text("#aiModelBody"))
        page.click("#aiModelFrame")
        page.wait_for_selector("#aiFrameImage", timeout=12000)
        page.evaluate("LanBridgeAI.onRemoteDisconnected()")
        self.assertFalse(page.is_visible("#aiFrameDialog"))
        self.assertIsNone(page.get_attribute("#aiFrameImage", "src"))
        self.assertEqual(errors, [])

    def test_identical_controls_by_row_and_desired_state(self):
        _, controls = self.snapshot.observe(self.page)
        self.assertNotIn("private", str(controls))
        self.assertNotIn("password", str(controls))
        self.assertNotIn("Invisible", str(controls))
        self.assertTrue(self.snapshot.execute("click", {"target": "Select"}, self.stop).needs_observation)
        item = next(c for c in controls if c.get("scope") == "Beta")
        result = self.snapshot.execute("click", {"ref": item["ref"], "checked": True}, self.stop)
        self.assertTrue(result.handled)
        self.assertTrue(self.snapshot.execute("click", {"ref": item["ref"]}, self.stop).needs_observation)
        _, controls = self.snapshot.observe(self.page, "beta")
        self.assertEqual(len(controls), 1)
        item = controls[0]
        self.assertTrue(item["checked"])
        self.assertTrue(self.snapshot.execute("click", {"ref": item["ref"], "checked": True}, self.stop).handled)
        self.assertEqual(self.page.locator("input[type=checkbox]").evaluate_all("els => els.map(el=>el.checked)"),
                         [False, True])

    def test_stale_ref_and_virtualized_row_are_rejected(self):
        _, first = self.snapshot.observe(self.page, "alpha")
        _, current = self.snapshot.observe(self.page, "alpha")
        self.assertEqual(comparable_controls(first), comparable_controls(current))
        self.assertNotEqual(first, current)
        self.assertTrue(self.snapshot.execute("click", first[0], self.stop).needs_observation)
        self.page.locator("th").first.evaluate("el => el.textContent='Gamma'")
        self.assertTrue(self.snapshot.execute("click", current[0], self.stop).needs_observation)
        self.assertEqual(self.page.locator(":checked").count(), 0)

    def test_mixed_selection_and_wrong_roles_do_not_trigger_unrelated_buttons(self):
        self.page.locator("input[type=checkbox]").first.evaluate("el => el.indeterminate=true")
        _, controls = self.snapshot.observe(self.page, "Alpha")
        self.assertEqual(controls[0]["checked"], "mixed")
        request = dict(ref=controls[0]["ref"], checked=False)
        self.assertTrue(self.snapshot.execute("click", request, self.stop).needs_observation)
        self.assertTrue(self.snapshot.execute("click", {"target": "Mark", "checked": True}, self.stop).needs_observation)
        self.assertEqual(self.page.locator("#mark").inner_text(), "Mark")
        self.assertEqual(self.page.locator(":checked").count(), 0)

    def test_type_and_enter_once_without_collecting_values(self):
        self.page.evaluate("() => {window.submits=0; document.onkeydown=e=>{if(e.key==='Enter') ++submits}}")
        self.snapshot.observe(self.page)
        request = dict(target="Search", text=" A 词 ", press_enter=True)
        result = self.snapshot.execute("type", request, self.stop)
        self.assertEqual(result.backend, "playwright")
        self.assertEqual(self.page.locator("[type=search]").input_value(), request["text"])
        self.assertEqual(self.page.evaluate("submits"), 1)
        self.page.locator("[type=password]").focus()
        focus, controls = self.snapshot.observe(self.page)
        self.assertEqual(focus, "密码框")
        self.assertNotIn(request["text"], str(controls))

    def test_disabled_removed_and_cancelled_actions(self):
        self.snapshot.observe(self.page)
        self.assertTrue(self.snapshot.execute("click", {"target": "Disabled"}, self.stop).needs_observation)
        self.assertTrue(self.snapshot.execute("click", {"target": "Mark", "selector": "input"}, self.stop).needs_observation)
        self.stop.set()
        self.assertTrue(self.snapshot.execute("click", {"selector": "#mark"}, self.stop).needs_observation)
        self.stop.clear()
        self.page.evaluate("document.querySelector('#mark').outerHTML='<button id=mark>Mark</button>'")
        self.assertTrue(self.snapshot.execute("click", {"target": "Mark"}, self.stop).needs_observation)

    def test_frame_shadow_and_paging(self):
        self.page.set_content("""
            <iframe srcdoc="<button>Frame</button>"></iframe>
            <div id=host></div><script>
            host.attachShadow({mode:'open'}).innerHTML='<button>Shadow</button>';
            for(let i=0;i<50;i++) document.body.insertAdjacentHTML('beforeend','<button>Test '+i+'</button>');
            </script>""")
        _, controls = self.snapshot.observe(self.page, "Test", 40)
        self.assertEqual(len(controls), 10)
        for name in ("Frame", "Shadow"):
            _, controls = self.snapshot.observe(self.page, name)
            self.assertEqual(len(controls), 1)
            self.assertTrue(self.snapshot.execute("click", controls[0], self.stop).handled)

    def test_cdp_driver_on_worker_thread(self):
        # The driver used by this test only attaches to the disposable browser above.
        bridge = PlaywrightBridge()
        bridge.endpoint = self.endpoint
        bridge.begin_task(self.stop)
        try:
            self.assertTrue(bridge.capabilities()["connected"])
            focus, controls = bridge.observe("Mark")
            self.assertEqual(len(controls), 1)
            result = bridge.execute("click", {"ref": controls[0]["ref"]})
            self.assertTrue(result.handled, result.detail)
            self.assertEqual(self.page.locator("#mark").inner_text(), "OK")
        finally:
            bridge.end_task()
            bridge.close()
        self.assertTrue(bridge.execute("click", {"target": "Mark"}).needs_observation)


class RoutingTests(unittest.TestCase):
    def test_ref_never_falls_through_to_another_backend(self):
        executor = HybridUIExecutor()
        executor.windows.execute = Mock()
        with patch("ui_automation.sys.platform", "win32"):
            result = executor.execute("click", {"ref": "p1-3"}, {}, .5, .5)
        self.assertTrue(result.needs_observation)
        executor.windows.execute.assert_not_called()

    def test_unavailable_driver_keeps_native_fallback(self):
        executor = HybridUIExecutor()
        executor.windows.observe = Mock(return_value=("button", []))
        with patch("playwright_bridge.sync_playwright", None), patch("ui_automation.sys.platform", "win32"):
            self.assertFalse(executor.browser.capabilities()["driver"])
            self.assertEqual(executor.observe_controls(keyword="Test"), ("button", []))
            executor.windows.observe.assert_called_once_with(web=True, keyword="Test", offset=0, mon=None)
