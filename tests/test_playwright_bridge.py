"""Offline integration tests. No personal profiles, external sites or host input."""
import socket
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
