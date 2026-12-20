"""Hybrid semantic UI execution for the Computer Use agent.

The vision loop still provides a useful coordinate fallback, but this module tries
to execute actions through a real UI surface first:

* Browser DOM through a Chrome/Edge DevTools Protocol endpoint.
* Windows UI Automation through the optional ``uiautomation`` package.
* macOS Accessibility through the optional PyObjC Accessibility APIs.

All backends are deliberately best-effort.  A missing permission, dependency or
debugging endpoint simply returns ``handled=False`` so the existing native mouse
and keyboard injector can execute the action.
"""

from __future__ import annotations

import json
import os
import sys
import threading
import time
import urllib.error
import urllib.request
from contextlib import contextmanager
from dataclasses import dataclass
from itertools import islice
from typing import Any, Dict, Iterable, List, Optional, Tuple


@dataclass
class UIActionResult:
    handled: bool
    backend: str = ""
    detail: str = ""
    needs_observation: bool = False


def _text(value: Any) -> str:
    return str(value or "").strip()


def _safe_control_attr(control: Any, name: str, default: Any = "") -> Any:
    """Read a UIA property without letting a stale COM provider abort the task."""
    try:
        return getattr(control, name, default)
    except Exception:
        return default


def _semantic_requested(payload: Dict[str, Any]) -> bool:
    return any(
        _text(payload.get(key))
        for key in ("selector", "target", "name", "role", "automation_id", "test_id")
    )


def _screen_point(mon: Dict[str, Any], nx: Optional[float], ny: Optional[float]) -> Optional[Tuple[float, float]]:
    if nx is None or ny is None:
        return None
    try:
        return (
            float(mon.get("x", 0)) + float(nx) * max(1, int(mon.get("w", 1)) - 1),
            float(mon.get("y", 0)) + float(ny) * max(1, int(mon.get("h", 1)) - 1),
        )
    except Exception:
        return None


class BrowserDomBridge:
    """Small CDP client used only when Chrome/Edge exposes a debug endpoint.

    Set ``LANBRIDGE_CDP_URL`` to a browser debugging URL such as
    ``http://127.0.0.1:9222``.  The browser can be started with
    ``--remote-debugging-port=9222``.  Without the optional websocket-client
    dependency or an endpoint, this backend stays disabled and UI Automation or
    coordinate injection takes over.
    """

    def __init__(self) -> None:
        self.http_url = os.environ.get("LANBRIDGE_CDP_URL", "http://127.0.0.1:9222").rstrip("/")
        self._ws = None
        self._next_probe = 0.0
        self._msg_id = 0

    def _connect(self) -> bool:
        if self._ws is not None:
            return True
        if time.monotonic() < self._next_probe:
            return False
        self._next_probe = time.monotonic() + 2.0
        try:
            import websocket  # type: ignore

            req = urllib.request.Request(f"{self.http_url}/json/list", headers={"User-Agent": "LanBridge"})
            with urllib.request.urlopen(req, timeout=0.45) as response:
                targets = json.loads(response.read().decode("utf-8"))
            page = next((item for item in targets if item.get("type") == "page" and item.get("webSocketDebuggerUrl")), None)
            if not page:
                return False
            self._ws = websocket.create_connection(
                page["webSocketDebuggerUrl"], timeout=0.65, origin=self.http_url
            )
            return True
        except Exception:
            self._close()
            return False

    def _close(self) -> None:
        if self._ws is not None:
            try:
                self._ws.close()
            except Exception:
                pass
        self._ws = None

    def _call(self, method: str, params: Optional[Dict[str, Any]] = None) -> Optional[Dict[str, Any]]:
        if not self._connect():
            return None
        try:
            self._msg_id += 1
            wanted = self._msg_id
            self._ws.send(json.dumps({"id": wanted, "method": method, "params": params or {}}))
            deadline = time.monotonic() + 1.0
            while time.monotonic() < deadline:
                item = json.loads(self._ws.recv())
                if item.get("id") == wanted:
                    return item
        except Exception:
            self._close()
        return None

    def _evaluate(self, expression: str) -> Optional[Any]:
        reply = self._call(
            "Runtime.evaluate",
            {
                "expression": expression,
                "returnByValue": True,
                "awaitPromise": True,
            },
        )
        try:
            return reply["result"]["result"].get("value") if reply else None
        except Exception:
            return None

    def observe(self):
        """Only collect short actionable labels from the focused page, never input values."""
        result = self._evaluate("""
(() => {
  if (document.visibilityState !== 'visible' || !document.hasFocus()) return {inactive:true};
  const controls = [];
  const active = document.activeElement;
  let focus = active?.type === 'password' ? '密码框' : active?.tagName || '';
  for (const el of document.querySelectorAll(
    'button, a, input, textarea, [role=button], [role=textbox], [contenteditable=true]'
  )) {
    if (controls.length >= 16) break;
    if (el.type === 'password' || el.disabled || el.closest('[aria-hidden=true]')) continue;
    const r = el.getBoundingClientRect();
    if (!r.width || !r.height || r.bottom < 0 || r.top >= innerHeight ||
        r.right < 0 || r.left >= innerWidth || getComputedStyle(el).visibility === 'hidden') continue;
    const label = (el.getAttribute('aria-label') || el.title || el.placeholder ||
                  (el.matches('button,a,[role=button]') ? el.innerText : '') || '').trim();
    if (!label || label.length > 40) continue;
    const item = {target:label};
    if (el.id && el.id.length < 60) item.selector = '#' + CSS.escape(el.id);
    if (el === active) focus += ' ' + label;
    controls.push(item);
  }
  return {focus,controls};
})()
""")
        if not isinstance(result, dict):
            return None
        if result.get("inactive"):
            self._close()
            return None
        return result.get("focus", ""), result.get("controls", [])

    @staticmethod
    def _candidate_script(payload: Dict[str, Any], action: str) -> str:
        # JSON encoding keeps model-provided text and selectors out of JavaScript
        # string syntax. The script only searches visible, interactive elements.
        values = {
            "selector": _text(payload.get("selector")),
            "target": _text(payload.get("target") or payload.get("name")),
            "role": _text(payload.get("role")),
            "action": action,
            "value": str(payload.get("text") or ""),
            "clear": bool(payload.get("clear_first", False)),
        }
        encoded = json.dumps(values, ensure_ascii=False)
        return f"""
(() => {{
  const q = {encoded};
  if (document.visibilityState !== 'visible' || !document.hasFocus()) return {{ok:false}};
  const norm = v => String(v || '').replace(/\\s+/g, ' ').trim().toLowerCase();
  const visible = el => {{
    if (!el || !(el instanceof Element)) return false;
    const r = el.getBoundingClientRect();
    const s = getComputedStyle(el);
    return r.width > 0 && r.height > 0 && s.visibility !== 'hidden' && s.display !== 'none';
  }};
  let nodes = [];
  if (q.selector) {{ try {{ nodes = Array.from(document.querySelectorAll(q.selector)); }} catch (_) {{ nodes = []; }} }}
  if (q.selector && !nodes.length) return {{ok:false}};
  if (!nodes.length) nodes = Array.from(document.querySelectorAll(
    'button,a,input,textarea,select,[role],[aria-label],[title],[data-testid],[contenteditable="true"]'
  ));
  const target = norm(q.target);
  const role = norm(q.role);
  const score = el => {{
    if (!visible(el)) return -1;
    const label = norm(el.getAttribute('aria-label') || el.getAttribute('title') || el.getAttribute('data-testid'));
    const text = norm(el.innerText || el.value || el.getAttribute('placeholder'));
    const r = norm(el.getAttribute('role') || el.tagName);
    if (q.selector) return el.matches(q.selector) ? 100 : -1;
    const roleAliases = {{
      button: ['button', 'a'], link: ['a'], textbox: ['input', 'textarea', 'select'],
      checkbox: ['input'], menuitem: ['menuitem', 'li']
    }};
    const roleMatch = role && (r === role || (roleAliases[role] || []).includes(r));
    if (role && !roleMatch) return -1;
    if (target && (label === target || text === target)) return 90;
    if (target && (label.includes(target) || text.includes(target))) return 60;
    return 0;
  }};
  nodes = nodes.map(el => [score(el), el]).filter(x => x[0] >= 0).sort((a,b) => b[0]-a[0]);
  if (!nodes.length || nodes[0][0] <= 0 || (nodes[1] && nodes[1][0] === nodes[0][0])) return {{ok:false}};
  const el = nodes[0][1];
  if (q.action === 'type') {{
    if (!el.isContentEditable && !el.matches('input,textarea')) return {{ok:false}};
    el.focus();
    if (q.clear) {{ if ('value' in el) el.value = ''; else el.textContent = ''; }}
    if ('value' in el) el.value = q.value; else el.textContent = q.value;
    el.dispatchEvent(new InputEvent('input', {{bubbles:true, inputType:'insertText', data:q.value}}));
    el.dispatchEvent(new Event('change', {{bubbles:true}}));
  }} else if (q.action === 'right_click') {{
    el.dispatchEvent(new MouseEvent('contextmenu', {{bubbles:true, cancelable:true, view:window}}));
  }} else if (q.action === 'double_click') {{
    el.dispatchEvent(new MouseEvent('dblclick', {{bubbles:true, cancelable:true, view:window}}));
  }} else {{ el.click(); }}
  return {{ok:true, tag:el.tagName, label:el.getAttribute('aria-label') || el.innerText || ''}};
}})()
"""

    def execute(self, action: str, payload: Dict[str, Any]) -> UIActionResult:
        if action not in ("click", "double_click", "right_click", "type") or not _semantic_requested(payload):
            return UIActionResult(False)
        result = self._evaluate(self._candidate_script(payload, action))
        if isinstance(result, dict) and result.get("ok"):
            return UIActionResult(True, "browser-dom", _text(result.get("label")))
        return UIActionResult(False)

    def navigate(self, url: str) -> bool:
        if not url or not self._connect():
            return False
        return bool(self._call("Page.navigate", {"url": url}))


class WindowsUIAutomationBackend:
    """Best-effort Windows UI Automation backend using the open-source uiautomation package."""

    def __init__(self) -> None:
        self._uia = None
        self._local = threading.local()
        if sys.platform == "win32":
            try:
                import uiautomation as uia  # type: ignore

                self._uia = uia
            except Exception:
                self._uia = None

    @property
    def available(self) -> bool:
        return self._uia is not None

    @contextmanager
    def worker_session(self, stop_event=None):
        """Balance COM initialization on the thread that owns the controls."""
        guard = None
        if self.available:
            try:
                guard = self._uia.UIAutomationInitializerInThread()
            except Exception:
                # Keep DOM and coordinate input usable if this thread cannot use COM.
                pass
        self._local.disabled = guard is None
        self._local.stop_event = stop_event
        try:
            yield guard is not None
        finally:
            self._local.disabled = False
            self._local.stop_event = None
            if guard is not None:
                guard.Uninitialize()

    def probe(self) -> bool:
        """Check the actual provider from a request thread without sending input."""
        try:
            with self.worker_session() as ready:
                return ready and self._uia.GetRootControl() is not None
        except Exception:
            return False

    def observe(self):
        if not self.available or getattr(self._local, "disabled", False):
            return "", []
        root = self._uia.GetForegroundControl()
        focused = self._uia.GetFocusedControl()
        focus = _text(_safe_control_attr(focused, "ControlTypeName"))
        if _safe_control_attr(focused, "IsPassword", False):
            focus = "密码框"
        roles = {"ButtonControl": "button", "EditControl": "textbox",
                 "HyperlinkControl": "link", "MenuItemControl": "menuitem",
                 "CheckBoxControl": "checkbox"}
        controls = []
        deadline = time.monotonic() + 0.18
        for control in islice(self._walk(root), 140):
            if time.monotonic() >= deadline or len(controls) >= 16:
                break
            role = roles.get(_safe_control_attr(control, "ControlTypeName"))
            if not role or _safe_control_attr(control, "IsPassword", False) or _safe_control_attr(control, "IsOffscreen", False):
                continue
            name = _text(_safe_control_attr(control, "Name"))
            locator = _text(_safe_control_attr(control, "AutomationId"))
            if not name and not locator:
                continue
            item = {"role": role}
            if name and len(name) <= 40:
                item["target"] = name
            if locator and len(locator) <= 60:
                item["automation_id"] = locator
            if len(item) > 1:
                controls.append(item)
                if _safe_control_attr(control, "HasKeyboardFocus", False):
                    focus = f"{role} {item.get('target') or item.get('automation_id')}"
        return focus, controls

    @staticmethod
    def _matches(control: Any, payload: Dict[str, Any]) -> bool:
        name = _text(payload.get("target") or payload.get("name"))
        role = _text(payload.get("role")).lower()
        automation_id = _text(payload.get("automation_id") or payload.get("test_id"))
        control_name = _text(_safe_control_attr(control, "Name"))
        control_id = _text(_safe_control_attr(control, "AutomationId"))
        control_role = _text(_safe_control_attr(control, "ControlTypeName")).lower()
        if automation_id and control_id != automation_id:
            return False
        if role:
            aliases = {
                "button": ("button",),
                "link": ("hyperlink", "link"),
                "textbox": ("edit", "document", "textbox"),
                "checkbox": ("checkbox",),
                "menuitem": ("menuitem",),
            }
            role_terms = aliases.get(role, (role,))
            if not any(term in control_role for term in role_terms):
                return False
        if not name:
            return bool(automation_id)
        needle = " ".join(name.lower().split())
        haystack = " ".join(control_name.lower().split())
        return haystack == needle or needle in haystack

    def _walk(self, root: Any, depth: int = 0, limit: int = 500) -> Iterable[Any]:
        if root is None or depth > 8 or limit <= 0:
            return
        yield root
        try:
            children = root.GetChildren() or []
        except Exception:
            children = []
        for child in children[:limit]:
            yield from self._walk(child, depth + 1, limit - 1)

    def _find(self, payload: Dict[str, Any], point: Optional[Tuple[float, float]]) -> Any:
        if not self.available:
            return None
        uia = self._uia
        if _semantic_requested(payload):
            if not any(_text(payload.get(k)) for k in ("name", "target", "automation_id", "test_id")):
                return None
            try:
                root = uia.GetForegroundControl()
            except Exception:
                root = None
            match = None
            stop_event = getattr(self._local, "stop_event", None)
            for control in islice(self._walk(root), 500):
                if stop_event is not None and stop_event.is_set():
                    return None
                if self._matches(control, payload):
                    if match is not None:
                        return None
                    match = control
            return match
        # A semantic request must never silently click a different control at the
        # supplied point. Coordinate hit-testing is reserved for coordinate-only
        # actions, where UIA can still identify a native button or edit control
        # before the raw SendInput fallback is used.
        if point is not None and not _semantic_requested(payload):
            try:
                control = uia.ControlFromPoint(int(point[0]), int(point[1]))
                role = _text(getattr(control, "ControlTypeName", "")).lower()
                if role in ("buttoncontrol", "checkboxcontrol", "hyperlinkcontrol", "menuitemcontrol", "radiobuttoncontrol"):
                    return control
            except Exception:
                pass
        return None

    @staticmethod
    def _method(control: Any, action: str):
        # The Python UIA package exposes Invoke and SetValue on *patterns*.
        # Resolve a method before dispatch so a failed lookup can safely fall back.
        if action == "double_click":
            return getattr(control, "DoubleClick", None)
        if action == "right_click":
            return getattr(control, "RightClick", None)
        is_type = action == "type"
        pattern = getattr(control, "GetValuePattern" if is_type else "GetInvokePattern", None)
        method = "SetValue" if is_type else "Invoke"
        if pattern:
            try:
                fn = getattr(pattern(), method, None)
                if fn:
                    return fn
            except Exception:
                pass
        return getattr(control, method, None) or (None if is_type else getattr(control, "Click", None))

    def execute(
        self,
        action: str,
        payload: Dict[str, Any],
        mon: Dict[str, Any],
        nx: Optional[float],
        ny: Optional[float],
    ) -> UIActionResult:
        if not self.available or action not in ("click", "double_click", "right_click", "type"):
            return UIActionResult(False)
        if getattr(self._local, "disabled", False):
            return UIActionResult(False, detail="UI Automation 初始化失败")
        control = self._find(payload, _screen_point(mon, nx, ny))
        stop_event = getattr(self._local, "stop_event", None)
        if control is None or (stop_event is not None and stop_event.is_set()):
            return UIActionResult(False)
        fn = self._method(control, action)
        if not fn:
            return UIActionResult(False)
        label = _text(_safe_control_attr(control, "Name"))
        if action == "type" and payload.get("press_enter"):
            focus = getattr(control, "SetFocus", None)
            if not focus or focus() is False:
                return UIActionResult(False)
        if stop_event is not None and stop_event.is_set():
            return UIActionResult(False)
        try:
            ok = fn(str(payload.get("text") or "")) if action == "type" else fn()
        except Exception:
            # The provider can disappear *because* the click closed its window.
            # A second input at the same position would target whatever is behind it.
            return UIActionResult(False, "windows-uia", "控件响应中断，正在核对画面", needs_observation=True)
        if ok is False:
            return UIActionResult(False)
        return UIActionResult(True, "windows-uia", label)


class MacAccessibilityBackend:
    """Best-effort macOS Accessibility backend using PyObjC AXUIElement APIs."""

    def __init__(self) -> None:
        self._q = None
        if sys.platform == "darwin":
            try:
                import Quartz  # type: ignore

                self._q = Quartz
            except Exception:
                self._q = None

    @property
    def available(self) -> bool:
        return self._q is not None

    def _attr(self, element: Any, name: str) -> Any:
        try:
            result = self._q.AXUIElementCopyAttributeValue(element, name, None)
            return result[1] if isinstance(result, tuple) and len(result) > 1 else result
        except Exception:
            return None

    def _walk(self, root: Any, depth: int = 0) -> Iterable[Any]:
        if root is None or depth > 8:
            return
        yield root
        children = self._attr(root, self._q.kAXChildrenAttribute) or []
        for child in list(children)[:300]:
            yield from self._walk(child, depth + 1)

    def _front_window(self):
        q = self._q
        app = self._attr(q.AXUIElementCreateSystemWide(), q.kAXFocusedApplicationAttribute)
        return self._attr(app, q.kAXFocusedWindowAttribute) if app else None

    def observe(self):
        q = self._q
        if not q:
            return "", []
        focused = self._attr(q.AXUIElementCreateSystemWide(), q.kAXFocusedUIElementAttribute)
        focus = _text(self._attr(focused, q.kAXRoleAttribute))
        roles = {"AXButton": "button", "AXTextField": "textbox", "AXTextArea": "textbox",
                 "AXLink": "link", "AXCheckBox": "checkbox", "AXMenuItem": "menuitem"}
        controls = []
        deadline = time.monotonic() + 0.18
        for element in islice(self._walk(self._front_window()), 140):
            if time.monotonic() >= deadline or len(controls) >= 16:
                break
            role = roles.get(self._attr(element, q.kAXRoleAttribute))
            if not role or self._attr(element, q.kAXSubroleAttribute) == "AXSecureTextField":
                continue
            title = _text(self._attr(element, q.kAXTitleAttribute) or self._attr(element, q.kAXDescriptionAttribute))
            if title and len(title) <= 40:
                controls.append({"role": role, "target": title})
        return focus, controls

    def _matches(self, element: Any, payload: Dict[str, Any]) -> bool:
        name = _text(payload.get("target") or payload.get("name"))
        role = _text(payload.get("role")).lower()
        title = _text(self._attr(element, self._q.kAXTitleAttribute))
        desc = _text(self._attr(element, self._q.kAXDescriptionAttribute))
        ax_role = _text(self._attr(element, self._q.kAXRoleAttribute)).lower()
        if role:
            aliases = {
                "button": ("axbutton",),
                "link": ("axlink",),
                "textbox": ("axtextfield", "axtextarea", "axcombobox"),
                "checkbox": ("axcheckbox",),
                "menuitem": ("axmenuitem",),
            }
            role_terms = aliases.get(role, (role,))
            if not any(term in ax_role for term in role_terms):
                return False
        if not name:
            return False
        needle = " ".join(name.lower().split())
        return needle == " ".join(title.lower().split()) or needle in " ".join(desc.lower().split())

    def _find(self, payload: Dict[str, Any], point: Optional[Tuple[float, float]]) -> Any:
        if not self.available:
            return None
        q = self._q
        if _semantic_requested(payload):
            try:
                window = self._front_window()
                match = None
                for element in islice(self._walk(window), 500):
                    if self._matches(element, payload):
                        if match is not None:
                            return None
                        match = element
                return match
            except Exception:
                return None
        if point is not None:
            try:
                result = q.AXUIElementCopyElementAtPosition(q.AXUIElementCreateSystemWide(), point[0], point[1], None)
                return result[1] if isinstance(result, tuple) and len(result) > 1 else result
            except Exception:
                pass
        return None

    def execute(
        self,
        action: str,
        payload: Dict[str, Any],
        mon: Dict[str, Any],
        nx: Optional[float],
        ny: Optional[float],
    ) -> UIActionResult:
        if not self.available or action not in ("click", "double_click", "right_click", "type"):
            return UIActionResult(False)
        element = self._find(payload, _screen_point(mon, nx, ny))
        if element is None:
            return UIActionResult(False)
        q = self._q
        try:
            if action == "type":
                error = q.AXUIElementSetAttributeValue(element, q.kAXValueAttribute, str(payload.get("text") or ""))
            else:
                error = q.AXUIElementPerformAction(element, q.kAXPressAction)
            if error:
                return UIActionResult(False)
            return UIActionResult(True, "macos-accessibility", _text(self._attr(element, q.kAXTitleAttribute)))
        except Exception:
            return UIActionResult(False)


class HybridUIExecutor:
    """Try semantic backends in order, returning false for coordinate fallback."""

    def __init__(self) -> None:
        self.browser = BrowserDomBridge()
        self.windows = WindowsUIAutomationBackend()
        self.macos = MacAccessibilityBackend()

    def observe_controls(self, *, allow_dom=True):
        if allow_dom:
            try:
                page = self.browser.observe()
                if page is not None:
                    return page
            except Exception:
                pass
        try:
            if sys.platform == "win32":
                return self.windows.observe()
            if sys.platform == "darwin":
                return self.macos.observe()
        except Exception:
            pass  # A partial or unavailable tree must not break screenshot observation.
        return "", []

    def execute(
        self,
        action: str,
        payload: Dict[str, Any],
        mon: Dict[str, Any],
        nx: Optional[float] = None,
        ny: Optional[float] = None,
        *,
        allow_dom: bool = True,
    ) -> UIActionResult:
        # DOM gets the first opportunity whenever the model supplied a semantic
        # target. Coordinate-only browser actions intentionally fall through.
        try:
            result = self.browser.execute(action, payload) if allow_dom else UIActionResult(False)
        except Exception:
            # DOM/CDP providers are optional. A stale page or closed debugging
            # socket must fall through to the next backend.
            result = UIActionResult(False, detail="网页 DOM 不可用，已回退")
        if result.handled:
            return result
        if sys.platform == "win32":
            try:
                return self.windows.execute(action, payload, mon, nx, ny)
            except Exception:
                # UIA providers occasionally raise COM errors such as
                # "事件无法调用任何订户" while a window is rebuilding. The
                # caller will now use screenshot-coordinate injection instead.
                return UIActionResult(False, detail="Windows UI Automation 异常，已回退坐标")
        if sys.platform == "darwin":
            try:
                return self.macos.execute(action, payload, mon, nx, ny)
            except Exception:
                return UIActionResult(False, detail="macOS Accessibility 异常，已回退坐标")
        return UIActionResult(False)

    def navigate(self, url: str) -> bool:
        return self.browser.navigate(url)

