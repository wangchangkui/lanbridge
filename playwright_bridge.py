"""Playwright on a dedicated thread, with no runtime downloads or shared browser profiles."""
from __future__ import annotations

import atexit
import os
import queue
import shutil
import sys
import threading
import time
import urllib.request
from concurrent.futures import Future
from pathlib import Path

from control_tree import ControlTree, UIActionResult, retry
from paths import get_data_dir

try:
    from playwright.sync_api import sync_playwright
except ImportError:
    sync_playwright = None


def installed_browser():
    """Use a locally installed Chromium browser, including offline release installs."""
    names = ["microsoft-edge", "microsoft-edge-stable", "google-chrome", "chromium", "chromium-browser"]
    if sys.platform == "win32":
        roots = [os.environ.get(k) for k in ("PROGRAMFILES(X86)", "PROGRAMFILES", "LOCALAPPDATA")]
        names = [str(Path(root) / name) for name in ("Microsoft/Edge/Application/msedge.exe",
                 "Google/Chrome/Application/chrome.exe", "Chromium/Application/chrome.exe")
                 for root in roots if root]
    elif sys.platform == "darwin":
        names = [str(folder / f"{name}.app/Contents/MacOS/{name}") for name in
                 ("Google Chrome", "Microsoft Edge", "Chromium")
                 for folder in (Path("/Applications"), Path.home() / "Applications")]
    for name in names:
        if path := shutil.which(name):
            return path
    return ""


# Keep exact DOM nodes in a JSHandle owned by the Playwright frame. Neither element
# IDs nor selectors are written into the page. Never collect live input values.
_SNAPSHOT = r"""
() => {
  const clean = v => (v || '').replace(/\s+/g,' ').trim().slice(0,72);
  const describe = el => {
    if (!el.isConnected || el.type === 'password' || el.type === 'hidden' ||
        el.closest('[hidden],[inert],[aria-hidden="true"]')) return null;
    const rect = el.getBoundingClientRect(), css = getComputedStyle(el);
    if (!rect.width || !rect.height || css.visibility !== 'visible' || css.display === 'none' ||
        rect.right <= 0 || rect.bottom <= 0 || rect.left >= innerWidth || rect.top >= innerHeight) return null;
    let role = el.getAttribute('role') || ({A:'link', BUTTON:'button', TEXTAREA:'textbox',
        SELECT:'combobox', SUMMARY:'button'})[el.tagName];
    if (!role && el.tagName === 'INPUT')
      role = ({checkbox:'checkbox',radio:'radio',search:'searchbox',button:'button',
               submit:'button',reset:'button'})[el.type] || 'textbox';
    if (!role) role = el.isContentEditable ? 'textbox' : 'button';
    const root = el.getRootNode();
    const labelled = (el.getAttribute('aria-labelledby') || '').split(/\s+/)
      .map(id => id && root.getElementById(id)?.textContent).filter(Boolean).join(' ');
    const name = clean(el.getAttribute('aria-label') || labelled || el.labels?.[0]?.innerText ||
      el.title || el.placeholder || el.getAttribute('alt') ||
      (el.matches('a,button,summary,[role="button"],[role="menuitem"],[role="tab"],[role="option"]')
        && !el.isContentEditable ? el.innerText : '') || el.getAttribute('data-testid'));
    const group = el.closest('tr,[role="row"],li,[role="listitem"],[role="dialog"],fieldset,[role="group"],[role="toolbar"]');
    const scope = group && clean(group.getAttribute('aria-label') ||
      group.querySelector('legend,[role="rowheader"],th,h1,h2,h3')?.innerText ||
      (group.matches('tr,[role="row"],li,[role="listitem"]') &&
        !group.querySelector('input[type="password"],[contenteditable]') ? group.innerText : ''));
    const item = {role};
    if (name) item.target = name;
    const testId = el.getAttribute('data-testid');
    if (testId && testId.length <= 60) item.automation_id = testId;
    if (scope && scope !== name) item.scope = scope;
    if (el === root.activeElement) item.focused = true;
    if (el.matches(':disabled,[aria-disabled="true"]')) item.disabled = true;
    if (el.matches('input[type="checkbox"],input[type="radio"]'))
      item.checked = el.indeterminate ? 'mixed' : el.checked;
    else if (el.hasAttribute('aria-checked'))
      item.checked = el.getAttribute('aria-checked') === 'mixed' ? 'mixed' : el.getAttribute('aria-checked') === 'true';
    for (const key of ['selected','expanded','pressed']) {
      if (el.hasAttribute('aria-'+key)) item[key] = el.getAttribute('aria-'+key) === 'true';
    }
    return item;
  };
  const nodes = [], items = [];
  const visit = root => {
    const selector = 'button,a[href],input,select,textarea,summary,[contenteditable="true"],[onclick],'+
      '[role="button"],[role="link"],[role="checkbox"],[role="radio"],[role="menuitem"],[role="option"],'+
      '[role="tab"],[role="textbox"],[role="searchbox"],[role="combobox"],[role="switch"],[tabindex="0"]';
    for (const el of root.querySelectorAll(selector)) {
      if (nodes.length >= 600) break;
      const item = describe(el);
      if (item) {nodes.push(el); items.push(item);}
    }
    for (const host of root.querySelectorAll('*')) {
      if (nodes.length >= 600) break;
      if (host.shadowRoot) visit(host.shadowRoot);
    }
  };
  visit(document);
  return {nodes,items,describe, password:document.activeElement?.type === 'password'};
}
"""


class PageControls:
    """Read a bounded snapshot and dispatch only to the observed, still-matching node."""

    def __init__(self):
        self.tree = ControlTree("p")
        self.page = None
        self.handles = []

    def clear(self):
        for handle in self.handles:
            try:
                handle.dispose()
            except Exception:
                pass
        self.handles.clear()
        self.tree = ControlTree("p")
        self.page = None

    @staticmethod
    def focused(page):
        return not page.is_closed() and page.evaluate(
            "() => document.visibilityState === 'visible' && document.hasFocus()")

    def observe(self, page, keyword="", offset=0):
        self.clear()
        self.page = page
        focus = ""
        for frame in page.frames[:20]:
            if frame != page.main_frame:
                try:
                    owner = frame.frame_element()
                    visible = owner.evaluate("""el => {
                        const r=el.getBoundingClientRect();
                        return r.width>0 && r.height>0 && r.left<innerWidth && r.top<innerHeight &&
                               r.right>0 && r.bottom>0 && getComputedStyle(el).visibility==='visible';
                    }""")
                    owner.dispose()
                    if not visible:
                        continue
                except Exception:
                    continue
            try:
                handle = frame.evaluate_handle(_SNAPSHOT)
                self.handles.append(handle)
                view = handle.evaluate("s => ({items:s.items,password:s.password})")
            except Exception:
                continue  # frame navigated mid-observation
            if view["password"]:
                focus = "密码框"
            for index, item in enumerate(view["items"]):
                if item.get("focused") and focus != "密码框":
                    focus = f"{item['role']} {item.get('target', '')}"
                self.tree.add(item, (handle, index))
        return focus, self.tree.visible(keyword, offset)

    def execute(self, action, payload, stopped):
        if self.page is None or not self.focused(self.page):
            return retry("网页已失去焦点，取消旧操作")
        entry, error = self.tree.resolve(payload)
        if error:
            return retry(error)
        if not entry and payload.get("selector") and not any(payload.get(k) for k in (
                "ref", "target", "name", "role", "test_id", "automation_id", "scope")):
            # A CSS selector may narrow a snapshot, never reach an unobserved node.
            matches = []
            for handle in self.handles:
                indices = handle.evaluate(
                    "(s,q) => s.nodes.flatMap((el,i) => el.matches(q) ? [i] : [])", str(payload["selector"]))
                matches.extend((item, backing) for item, backing in self.tree.items.values()
                               if backing[0] is handle and backing[1] in indices)
            if len(matches) != 1:
                return retry("网页选择器没有唯一匹配，请重新查找控件")
            entry = matches[0]
        if not entry:
            return retry("网页没有唯一匹配的控件，请用 find_control 搜索或重新观察")
        item, (handle, index) = entry
        if item.get("disabled"):
            return retry("网页控件当前不可用")
        element = handle.evaluate_handle("(s,i) => s.nodes[i]", index).as_element()
        if not element:
            return retry("网页控件已失效")
        try:
            current = handle.evaluate("(s,i) => s.describe(s.nodes[i])", index)
            if not current or {**current, "ref": item["ref"]} != item:
                return retry("网页控件或所属行已改变，未执行旧动作")
            if payload.get("selector") and not element.evaluate("(el,s) => el.matches(s)", payload["selector"]):
                return retry("网页选择器与指定控件不符")
            if stopped.is_set() or not self.focused(self.page):
                return retry("任务已停止或网页已失去焦点")
            label = item.get("target") or item["role"]
            if action == "type":
                text = str(payload.get("text") or "")
                element.fill(text, timeout=1600)
                if not element.evaluate("(el,t) => ('value' in el ? el.value : el.innerText) === t", text):
                    return retry("网页输入后未能核实结果，请核对内容")
                if payload.get("press_enter"):
                    if (stopped.is_set() or not self.focused(self.page)
                            or not element.evaluate("el => el.isConnected && el.matches(':focus')")):
                        return retry("输入焦点已变化，没有提交")
                    element.press("Enter", timeout=1600)
            elif action == "double_click":
                element.dblclick(timeout=1600)
            elif action in ("click", "right_click"):
                right = action == "right_click" or payload.get("button") == "right"
                if not right and "checked" in payload:
                    if "checked" not in item or not isinstance(payload["checked"], bool):
                        return retry("目标没有可核对的勾选状态，请核对控件和 checked 字段")
                    if item["checked"] is payload["checked"]:
                        return UIActionResult(True, "playwright", "选择状态已符合要求")
                    if item["checked"] == "mixed" and not payload["checked"]:
                        return retry("列表处于部分选中状态，请逐项核对取消范围")
                if (not right and "checked" in payload and item["checked"] != "mixed"
                        and element.evaluate("el => el.matches('input[type=checkbox]')")):
                    element.set_checked(payload["checked"], timeout=1600)
                else:
                    element.click(button="right" if right else "left", timeout=1600)
                if not right and "checked" in item:
                    after = handle.evaluate("(s,i) => s.describe(s.nodes[i])", index)
                    expected = payload.get("checked", item["checked"] is not True)
                    if not after or after.get("checked") != expected:
                        return retry("网页选择状态未确认，请检查该行，勿重复点击")
                    label += " · 已选中" if expected else " · 已取消选择"
            else:
                return retry("该控件不支持此动作")
            return UIActionResult(True, "playwright", label)
        finally:
            element.dispose()


class PlaywrightBridge:
    """Playwright's sync API is thread-affine. All handles stay on a single owner."""

    def __init__(self):
        self.endpoint = os.getenv("LANBRIDGE_CDP_URL", "http://127.0.0.1:9222").rstrip("/")
        self._lock = threading.Lock()
        self._jobs = queue.Queue()
        self._thread = None
        self._next_probe = 0.0
        self._pw = self._browser = self._context = None
        self._controls = PageControls()
        self._connected = False
        self._driver_ready = None
        self.active = False
        self._stop = threading.Event()

    def _run(self):
        while True:
            job = self._jobs.get()
            if job is None:
                return
            future, fn, args = job
            if not future.set_running_or_notify_cancel():
                continue
            try:
                future.set_result(fn(*args))
            except Exception as exc:
                future.set_exception(exc)

    def _call(self, fn, *args, timeout=6):
        with self._lock:
            if self._thread is None:
                self._thread = threading.Thread(target=self._run, name="LanBridge-Playwright", daemon=True)
                self._thread.start()
                atexit.register(self.close)
        job = Future()
        self._jobs.put((job, fn, args))
        try:
            return job.result(timeout=timeout)
        except TimeoutError:
            job.cancel()
            raise

    def _shutdown(self):
        self._controls.clear()
        try:
            if self._context:
                self._context.close()
        finally:
            if self._pw:
                self._pw.stop()
                self._pw = None
            self._disconnected()

    def close(self):
        if not self._thread:
            return
        atexit.unregister(self.close)
        try:
            self._call(self._shutdown, timeout=3)
        except Exception:
            pass
        self.active = False
        self._jobs.put(None)
        self._thread.join(timeout=1)
        self._thread = None

    def _start(self):
        if not self._pw:
            self._pw = sync_playwright().start()
        self._driver_ready = True
        return True

    def _endpoint_available(self):
        if self._connected:
            return True
        if time.monotonic() < self._next_probe:
            return False
        self._next_probe = time.monotonic() + 4
        if self.endpoint.startswith(("ws://", "wss://")):
            return True
        try:
            opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
            with opener.open(self.endpoint + "/json/version", timeout=0.25) as response:
                return b"webSocketDebuggerUrl" in response.read(8192)
        except Exception:
            return False

    def _connect(self):
        if self._connected:
            return True
        self._start()
        self._browser = self._pw.chromium.connect_over_cdp(self.endpoint, timeout=2500, no_defaults=True)
        self._browser.on("disconnected", self._disconnected)
        self._connected = True
        return True

    def _disconnected(self, *_):
        self._connected = False
        self._context = self._browser = None

    def _pages(self):
        if self._context is not None:
            return self._context.pages
        if self._browser:
            return [p for ctx in self._browser.contexts for p in ctx.pages]
        return []

    def _focused_page(self):
        for page in reversed(self._pages()):
            try:
                if self._controls.focused(page):
                    return page
            except Exception:
                continue
        return None

    def _status(self):
        self._start()
        if not self._connected and self._endpoint_available():
            try:
                self._connect()
            except Exception:
                pass
        if self._connected:
            # Pump any close events on the driver thread.
            self._focused_page()
        return self._connected

    def capabilities(self):
        connected = self._connected
        if sync_playwright:
            try:
                connected = self._call(self._status, timeout=5)
            except Exception:
                if self._driver_ready is None:
                    self._driver_ready = False
        return {"installed": bool(sync_playwright), "driver": bool(self._driver_ready),
                "browser": bool(installed_browser()), "connected": connected,
                "managed": bool(self._context and connected)}

    def _open(self, executable):
        self._start()
        if self._connected:
            pages = self._pages()
            if pages:
                if not self._focused_page():
                    pages[-1].bring_to_front()
                return
            if self._connected:
                raise RuntimeError("浏览器已连接，请先打开普通网页标签")
        # Playwright uses an anonymous pipe here, no public debugging port.
        profile = Path(get_data_dir()).resolve() / "ai-browser"
        profile.mkdir(parents=True, exist_ok=True)
        self._context = self._pw.chromium.launch_persistent_context(
            str(profile), executable_path=executable, headless=False, no_viewport=True,
            chromium_sandbox=True, timeout=12000, accept_downloads=False)
        self._context.on("close", self._disconnected)
        # Browser automation normally emulates focus even in background tabs.
        # Match the real foreground document before including a page in observations.
        self._context.on("page", self._use_real_focus)
        for page in self._context.pages:
            self._use_real_focus(page)
        self._connected = True
        if not self._context.pages:
            self._context.new_page()
        self._context.pages[-1].bring_to_front()

    @staticmethod
    def _use_real_focus(page):
        try:
            session = page.context.new_cdp_session(page)
            session.send("Emulation.setFocusEmulationEnabled", {"enabled": False})
            session.detach()
        except Exception:
            pass  # The tab may already be closing.

    def open_browser(self):
        executable = installed_browser()
        if not sync_playwright or (not executable and not self._connected):
            raise RuntimeError("未检测到 Playwright 驱动或本机 Edge、Chrome、Chromium")
        try:
            self._call(self._open, executable, timeout=16)
        except Exception as exc:
            raise RuntimeError("AI 浏览器启动失败，请检查浏览器安装、桌面权限和独立资料目录") from exc

    def begin_task(self, stop_event):
        self._stop = stop_event
        self.active = False

    def end_task(self):
        self.active = False
        if self._thread:
            try:
                self._call(self._controls.clear)
            except Exception:
                pass

    def _observe(self, keyword, offset):
        if not self._connected:
            self._connect()
        page = self._focused_page()
        if not page:
            self._controls.clear()
            return None
        return self._controls.observe(page, keyword, offset)

    def observe(self, keyword="", offset=0):
        self.active = False
        if not sync_playwright or not self._endpoint_available():
            return None
        try:
            snapshot = self._call(self._observe, keyword, offset)
            self.active = snapshot is not None
            return snapshot
        except Exception:
            return None

    def execute(self, action, payload):
        if not self.active:
            return retry("网页快照已过期，请重新定位")
        try:
            return self._call(self._controls.execute, action, payload, self._stop)
        except Exception:
            return retry("网页控件已变化、被遮挡或未响应，请核对新画面，未重复点击")

    def _navigate(self, url):
        page = self._focused_page()
        if not page or self._stop.is_set():
            return False
        page.goto(url, wait_until="commit", timeout=8000)
        return True

    def navigate(self, url):
        if not self._connected:
            return False
        try:
            return self._call(self._navigate, url, timeout=10)
        except Exception:
            # A failed wait can still mean navigation started. Don't open a second tab.
            raise RuntimeError("浏览器未确认导航结果，请核对当前页面") from None
