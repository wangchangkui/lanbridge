"""Hybrid semantic UI execution for the Computer Use agent.

The vision loop still provides a useful coordinate fallback, but this module tries
to execute actions through a real UI surface first:

* Browser DOM through Playwright (dedicated profile or CDP).
* Windows UI Automation through the optional ``uiautomation`` package.
* macOS Accessibility through the optional PyObjC Accessibility APIs.

All backends are deliberately best-effort.  A missing permission, dependency or
debugging endpoint simply returns ``handled=False`` so the existing native mouse
and keyboard injector can execute the action.
"""

from __future__ import annotations

import sys
import threading
import time
from contextlib import contextmanager
from control_tree import ControlTree, UIActionResult, retry
from playwright_bridge import PlaywrightBridge
from itertools import islice
from typing import Any, Dict, Iterable, Optional, Tuple

from remote_control import monitor_point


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
        for key in ("ref", "selector", "target", "name", "role", "automation_id", "test_id")
    )


def _screen_point(mon: Dict[str, Any], nx: Optional[float], ny: Optional[float]) -> Optional[Tuple[float, float]]:
    if nx is None or ny is None:
        return None
    try:
        return monitor_point(mon, nx, ny)
    except Exception:
        return None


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
            self._local.tree = self._local.web_root = self._local.group = None
            if guard is not None:
                guard.Uninitialize()

    def probe(self) -> bool:
        """Check the actual provider from a request thread without sending input."""
        try:
            with self.worker_session() as ready:
                return ready and self._uia.GetRootControl() is not None
        except Exception:
            return False

    def request_window_focus(self, window) -> bool:
        """Ask UIA for keyboard focus. The caller verifies actual foreground ownership separately."""
        stop = getattr(self._local, "stop_event", None)
        if (not self.available or getattr(self._local, "disabled", False) or window.higher_integrity
                or window.hidden or window.minimized or not window.activatable or (stop and stop.is_set())):
            return False
        try:
            control = self._uia.ControlFromHandle(window.handle)
            if (not control or control.ProcessId != window.pid or control.NativeWindowHandle != window.handle
                    or control.IsOffscreen or not control.IsEnabled or (stop and stop.is_set())):
                return False
            return bool(control.SetFocus())
        except Exception:
            return False

    def _document(self, root):
        """Jump past browser chrome using UIA's provider-side document search."""
        try:
            from comtypes.automation import VARIANT
            from uiautomation.uiautomation import _AutomationClient
            client = _AutomationClient.instance().IUIAutomation
            kind = client.CreatePropertyCondition(30003, VARIANT(50030))  # DocumentControl
            visible = client.CreatePropertyCondition(30022, VARIANT(False))  # IsOffscreen
            doc = root.Element.FindFirst(4, client.CreateAndCondition(kind, visible))  # Descendants
            return self._uia.Control.CreateControlFromElement(doc) if doc else None
        except Exception:
            return None

    @staticmethod
    def _checked(control):
        try:
            state = control.GetTogglePattern().ToggleState
            return "mixed" if state == 2 else bool(state) if state in (0, 1) else None
        except Exception:
            return None

    def _role_controls(self, root, keyword):
        """Ask the UIA provider directly when a large page buries the requested role."""
        ids = {"checkbox": 50002, "复选框": 50002, "勾选框": 50002, "radio": 50013,
               "button": 50000, "textbox": 50004, "link": 50005, "menuitem": 50011}
        kind = ids.get(keyword.casefold())
        if kind and sys.platform == "win32":
            try:
                from comtypes.automation import VARIANT
                from uiautomation.uiautomation import _AutomationClient
                client = _AutomationClient.instance().IUIAutomation
                condition = client.CreateAndCondition(
                    client.CreatePropertyCondition(30003, VARIANT(kind)),
                    client.CreatePropertyCondition(30022, VARIANT(False)))
                matches = root.Element.FindAll(4, condition)
                count = min(250, matches.Length)
            except Exception:
                count = 0
            if count:
                for i in range(count):
                    control = self._uia.Control.CreateControlFromElement(matches.GetElement(i))
                    self._local.group = None
                    parent = control
                    for _ in range(4):
                        parent = parent.GetParentControl()
                        if not parent or parent.ControlTypeName == "DocumentControl":
                            break
                        if parent.ControlTypeName in ("DataItemControl", "ListItemControl", "GroupControl",
                                                     "ToolBarControl", "TreeItemControl") and parent.Name:
                            self._local.group = parent
                            break
                    yield control
                return
        yield from self._walk(root)

    def observe(self, web=False, keyword="", offset=0, mon=None):
        tree = self._local.tree = ControlTree("w")
        self._local.web_root = None
        self._local.group = None
        if not self.available or getattr(self._local, "disabled", False):
            return "", []
        root = self._uia.GetForegroundControl()
        if web:
            self._local.web_root = self._document(root)
            root = self._local.web_root or root
        focused = self._uia.GetFocusedControl()
        focus = _text(_safe_control_attr(focused, "ControlTypeName"))
        if _safe_control_attr(focused, "IsPassword", False):
            focus = "密码框"
        roles = {"ButtonControl": "button", "EditControl": "textbox", "ComboBoxControl": "combobox",
                 "HyperlinkControl": "link", "MenuItemControl": "menuitem", "ListItemControl": "listitem",
                 "CheckBoxControl": "checkbox", "RadioButtonControl": "radio", "TabItemControl": "tab",
                 "TreeItemControl": "treeitem", "DataItemControl": "row", "SplitButtonControl": "button"}
        deadline = time.monotonic() + (0.85 if keyword or offset else 0.42)
        stop = getattr(self._local, "stop_event", None)
        for control in islice(self._role_controls(root, keyword), 900):
            if time.monotonic() >= deadline or (stop and stop.is_set()):
                break
            role = roles.get(_safe_control_attr(control, "ControlTypeName"))
            if not role or _safe_control_attr(control, "IsPassword", False) or _safe_control_attr(control, "IsOffscreen", False):
                continue
            name = _text(_safe_control_attr(control, "Name"))
            locator = _text(_safe_control_attr(control, "AutomationId"))
            group = self._local.group
            scope = _text(_safe_control_attr(group, "Name")) if group is not None else ""
            item = {"role": role}
            rect = _safe_control_attr(control, "BoundingRectangle", None) if mon else None
            if rect is not None:
                try:
                    x, y = rect.xcenter() - mon["x"], rect.ycenter() - mon["y"]
                    if not (rect.width() > 0 and rect.height() > 0 and 0 <= x < mon["w"] and 0 <= y < mon["h"]):
                        continue
                    item["center_1000"] = [round(1000 * x / mon["w"]), round(1000 * y / mon["h"])]
                except (TypeError, AttributeError, OSError):
                    pass
            if not (name or locator or scope or "center_1000" in item):
                continue
            if name:
                item["target"] = name[:72]
            if locator and len(locator) <= 60:
                item["automation_id"] = locator
            if scope and scope != name:
                item["scope"] = scope[:72]
            if _safe_control_attr(control, "IsEnabled", True) is False:
                item["disabled"] = True
            if role == "checkbox":
                checked = self._checked(control)
                if checked is not None:
                    item["checked"] = checked
            if _safe_control_attr(control, "HasKeyboardFocus", False):
                item["focused"] = True
                focus = f"{role} {name[:48] or locator}"
            tree.add(item, (control, name, group, scope))
        return focus, tree.visible(keyword, offset)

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

    def _walk(self, root: Any, depth: int = 0, limit: int = 900, group=None) -> Iterable[Any]:
        if root is None or depth > 24 or limit <= 0:
            return
        self._local.group = group
        yield root
        if _safe_control_attr(root, "ControlTypeName") in (
            "DataItemControl", "ListItemControl", "TreeItemControl", "GroupControl", "ToolBarControl"
        ) and _text(_safe_control_attr(root, "Name")):
            group = root
        try:
            children = root.GetChildren() or []
        except Exception:
            children = []
        for child in children[:limit]:
            yield from self._walk(child, depth + 1, limit - 1, group)

    def _find(self, payload: Dict[str, Any], point: Optional[Tuple[float, float]]) -> Any:
        if not self.available:
            return None
        uia = self._uia
        if _semantic_requested(payload):
            if not any(_text(payload.get(k)) for k in ("name", "target", "automation_id", "test_id")):
                return None
            try:
                root = getattr(self._local, "web_root", None) or uia.GetForegroundControl()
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
        tree = getattr(self._local, "tree", None)
        entry, error = tree.resolve(payload) if tree else (None, "")
        if error:
            return retry(error)
        if payload.get("ref") and not entry:
            return retry("Windows 控件编号已失效")
        item = None
        if entry:
            item, (control, name, group, scope) = entry
            if (item.get("disabled") or _safe_control_attr(control, "IsEnabled", False) is False
                    or _safe_control_attr(control, "IsOffscreen", True)
                    or _safe_control_attr(control, "IsPassword", True)
                    or (item.get("automation_id") and _text(_safe_control_attr(control, "AutomationId")) != item["automation_id"])
                    or _text(_safe_control_attr(control, "Name")) != name
                    or (group is not None and _text(_safe_control_attr(group, "Name")) != scope)
                    or ("checked" in item and self._checked(control) != item["checked"])):
                return retry("Windows 控件或所属行已变化，未执行旧动作")
            if action == "type" and item["role"] not in ("textbox", "combobox"):
                return retry("目标不是可编辑控件")
        else:
            if tree and _semantic_requested(payload):
                return retry("控件树中未找到唯一目标，请重新查找或根据新截图定位")
            control = self._find(payload, _screen_point(mon, nx, ny))
        stop_event = getattr(self._local, "stop_event", None)
        if control is None or (stop_event is not None and stop_event.is_set()):
            return UIActionResult(False)
        checkbox = action == "click" and item and "checked" in item
        if action == "click" and "checked" in payload and (not checkbox or not isinstance(payload["checked"], bool)):
            return retry("请先查找具有可核对勾选状态的控件")
        if checkbox and payload.get("checked") is item["checked"]:
            return UIActionResult(True, "windows-uia", "选择状态已符合要求")
        if checkbox and item["checked"] == "mixed" and payload.get("checked") is False:
            return retry("列表处于部分选中状态，请逐项核对取消范围")
        fn = control.GetTogglePattern().Toggle if checkbox else self._method(control, action)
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
        if checkbox:
            actual = self._checked(control)
            if actual != (item["checked"] is not True):
                return retry("Windows 控件选择状态未确认，请先核对结果")
            label += " · 已选中" if actual else " · 已取消选择"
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
        self.browser = PlaywrightBridge()
        self.windows = WindowsUIAutomationBackend()
        self.macos = MacAccessibilityBackend()

    def observe_controls(self, *, allow_dom=True, keyword="", offset=0, mon=None):
        self.browser.active = False
        if allow_dom:
            page = self.browser.observe(keyword, offset)
            if page is not None:
                return page
        try:
            if sys.platform == "win32":
                return self.windows.observe(web=allow_dom, keyword=keyword, offset=offset, mon=mon)
            if sys.platform == "darwin":
                focus, controls = self.macos.observe()
                return focus, [item for item in controls if keyword.casefold() in
                               " ".join(item.values()).casefold()][offset:offset + 40]
        except Exception:
            pass  # An unavailable tree must not break screenshot observation.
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
        ref = _text(payload.get("ref"))
        if action == "click" and payload.get("button") == "right":
            action = "right_click"
        if allow_dom and self.browser.active and _semantic_requested(payload):
            return self.browser.execute(action, payload)
        if ref and (sys.platform != "win32" or not ref.startswith("w")):
            return retry("控件所属页面已变化，请重新观察")
        try:
            if sys.platform == "win32":
                result = self.windows.execute(action, payload, mon, nx, ny)
            elif sys.platform == "darwin":
                result = self.macos.execute(action, payload, mon, nx, ny)
            else:
                result = UIActionResult(False)
        except Exception:
            result = UIActionResult(False, detail="原生控件不可用")
        if ref and not (result.handled or result.needs_observation):
            return retry("当前控件不可操作，请核对最新控件树")
        return result

    def navigate(self, url: str) -> bool:
        return self.browser.navigate(url)
