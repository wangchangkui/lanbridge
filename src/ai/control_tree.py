"""Shared, task-local references for visible desktop and browser controls."""
from __future__ import annotations

from dataclasses import dataclass
from itertools import count


@dataclass
class UIActionResult:
    handled: bool
    backend: str = ""
    detail: str = ""
    needs_observation: bool = False


def retry(detail):
    # Once dispatch is uncertain, never replay at the old screen coordinate.
    return UIActionResult(False, detail=detail, needs_observation=True)


def norm(value):
    return " ".join(str(value or "").split()).casefold()


class ControlTree:
    """A ref is valid only for one observation. Backing objects never leave the host."""

    _serial = count(1)

    def __init__(self, prefix):
        self.prefix = f"{prefix}{next(self._serial)}-"
        self.items = {}

    def add(self, info, backing):
        ref = self.prefix + str(len(self.items) + 1)
        self.items[ref] = (dict(info, ref=ref), backing)

    def visible(self, keyword="", offset=0, limit=40):
        """Expose a compact, searchable page. Favour focused fields and page content."""
        query = norm(keyword)
        query = {"复选框": "checkbox", "勾选框": "checkbox", "单选框": "radio",
                 "按钮": "button", "输入框": "textbox"}.get(query, query)
        candidates = []
        for item, _ in self.items.values():
            fields = [norm(item.get(k)) for k in ("target", "role", "scope", "automation_id")]
            if query and not any(query in field for field in fields):
                continue
            score = (4 if query and query in fields else 0) + (3 if item.get("focused") else 0)
            score += 2 if item.get("role") in ("searchbox", "textbox", "combobox") else 0
            score += 2 if item.get("role") == "checkbox" and not item.get("scope") else 0
            score += 1 if item.get("scope") else 0
            candidates.append((score, item))
        candidates.sort(key=lambda t: -t[0])
        return [item for _, item in candidates[offset:offset + limit]]

    def resolve(self, payload):
        ref = str(payload.get("ref") or "").strip()
        name = norm(payload.get("target") or payload.get("name"))
        role = norm(payload.get("role"))
        scope = norm(payload.get("scope"))
        auto_id = str(payload.get("automation_id") or payload.get("test_id") or "")
        if ref and ref not in self.items:
            return None, "控件编号已过期，请使用新快照里的编号"
        if not ref and not (name or auto_id or (role and scope)):
            return None, ""
        found = []
        for key, (item, backing) in self.items.items():
            if ref and ref != key:
                continue
            if role and role != item.get("role") and {role, item.get("role")} != {"textbox", "searchbox"}:
                continue
            if auto_id and auto_id != item.get("automation_id"):
                continue
            if name and name != norm(item.get("target")):
                continue
            if scope and scope not in norm(item.get("scope")):
                continue
            found.append((item, backing))
        if len(found) > 1:
            return None, "匹配到多个控件，请按所属行或分组核对后指定 ref"
        if not found:
            return None, "控件与编号或分组不符，请重新定位" if ref or scope else ""
        return found[0], ""


def comparable_controls(controls):
    # Observation IDs expire even when the user interface didn't change.
    return [{k: v for k, v in item.items() if k != "ref"} for item in controls]
