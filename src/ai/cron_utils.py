"""Zero-dependency standard 5-field Cron parser, next-run calculator, and Chinese formatter."""
from __future__ import annotations

import calendar
import datetime
from typing import List, Optional, Set, Tuple

_MONTH_NAMES = {
    "JAN": 1, "FEB": 2, "MAR": 3, "APR": 4, "MAY": 5, "JUN": 6,
    "JUL": 7, "AUG": 8, "SEP": 9, "OCT": 10, "NOV": 11, "DEC": 12,
}
_DOW_NAMES = {
    "SUN": 0, "MON": 1, "TUE": 2, "WED": 3, "THU": 4, "FRI": 5, "SAT": 6,
}
_DOW_ZH = ["日", "一", "二", "三", "四", "五", "六"]


def _parse_value(token: str, lo: int, hi: int, names: Optional[dict], is_dow: bool) -> int:
    t = token.strip().upper()
    if names and t in names:
        return names[t]
    if not t.isdigit():
        raise ValueError(f"无效的 Cron 数值: {token}")
    v = int(t)
    if is_dow and v == 7:
        return 0
    if v < lo or v > hi:
        raise ValueError(f"Cron 数值超出范围 ({lo}-{hi}): {token}")
    return v


def _parse_field(field: str, lo: int, hi: int, names: Optional[dict] = None, is_dow: bool = False) -> Tuple[Set[int], bool]:
    raw = field.strip()
    if not raw:
        raise ValueError("Cron 字段不能为空")
    is_wildcard = raw == "*"
    out: Set[int] = set()
    for part in raw.split(","):
        part = part.strip()
        if not part:
            raise ValueError(f"无效的 Cron 片段: {field}")
        step = 1
        if "/" in part:
            base, step_s = part.split("/", 1)
            if not step_s.isdigit() or int(step_s) <= 0:
                raise ValueError(f"无效的 Cron 步长: {part}")
            step = int(step_s)
        else:
            base = part
        base_u = base.strip().upper()
        if base_u == "*":
            start, end = lo, hi
            if step == 1 and "," not in raw:
                is_wildcard = True
        elif "-" in base:
            s_tok, e_tok = base.split("-", 1)
            start = _parse_value(s_tok, lo, hi, names, is_dow)
            end = _parse_value(e_tok, lo, hi, names, is_dow)
            if is_dow and int(e_tok) == 7 if e_tok.strip().isdigit() else False:
                end = 7
            if start > end:
                raise ValueError(f"无效的 Cron 区间: {part}")
        else:
            start = _parse_value(base, lo, hi, names, is_dow)
            end = hi if "/" in part else start
        for v in range(start, end + 1, step):
            out.add(0 if (is_dow and v == 7) else v)
    if not out:
        raise ValueError(f"Cron 字段未匹配任何值: {field}")
    return out, is_wildcard


def parse_cron(expr: str) -> Tuple[Set[int], Set[int], Set[int], Set[int], Set[int], bool, bool]:
    """Parse a 5-field cron expression (min hour dom month dow) in local time."""
    if not isinstance(expr, str):
        raise ValueError("Cron 表达式必须是字符串")
    parts = expr.strip().split()
    if len(parts) != 5:
        raise ValueError(f"仅支持标准 5 段 Cron 表达式（分 时 日 月 周），当前为: {expr}")
    mins, _ = _parse_field(parts[0], 0, 59)
    hours, _ = _parse_field(parts[1], 0, 23)
    doms, dom_wild = _parse_field(parts[2], 1, 31)
    months, _ = _parse_field(parts[3], 1, 12, names=_MONTH_NAMES)
    dows, dow_wild = _parse_field(parts[4], 0, 7, names=_DOW_NAMES, is_dow=True)
    return mins, hours, doms, months, dows, dom_wild, dow_wild


def validate_cron(expr: str) -> str:
    """Validate and return normalized single-space 5-field cron expression."""
    parse_cron(expr)
    return " ".join(expr.strip().split())


def _day_matches(dt: datetime.datetime, doms: Set[int], dows: Set[int], dom_wild: bool, dow_wild: bool) -> bool:
    # Python weekday(): Monday=0..Sunday=6 -> Cron dow: Sunday=0..Saturday=6
    cron_dow = (dt.weekday() + 1) % 7
    dom_ok = dt.day in doms
    dow_ok = cron_dow in dows
    if not dom_wild and not dow_wild:
        return dom_ok or dow_ok
    return dom_ok and dow_ok


def next_run_after(expr: str, after_ts: Optional[float] = None) -> float:
    """Compute the next local-time execution epoch strictly after `after_ts`."""
    mins, hours, doms, months, dows, dom_wild, dow_wild = parse_cron(expr)
    base = datetime.datetime.fromtimestamp(after_ts if after_ts is not None else datetime.datetime.now().timestamp())
    # Start from the next whole minute strictly greater than `base`.
    dt = base.replace(second=0, microsecond=0) + datetime.timedelta(minutes=1)
    max_year = dt.year + 4
    min_sorted = sorted(mins)
    hour_sorted = sorted(hours)

    while dt.year <= max_year:
        if dt.month not in months:
            if dt.month == 12:
                dt = dt.replace(year=dt.year + 1, month=1, day=1, hour=0, minute=0)
            else:
                dt = dt.replace(month=dt.month + 1, day=1, hour=0, minute=0)
            continue

        last_day = calendar.monthrange(dt.year, dt.month)[1]
        if dt.day > last_day or not _day_matches(dt, doms, dows, dom_wild, dow_wild):
            if dt.day >= last_day:
                if dt.month == 12:
                    dt = dt.replace(year=dt.year + 1, month=1, day=1, hour=0, minute=0)
                else:
                    dt = dt.replace(month=dt.month + 1, day=1, hour=0, minute=0)
            else:
                dt = dt.replace(day=dt.day + 1, hour=0, minute=0)
            continue

        if dt.hour not in hours:
            next_h = next((h for h in hour_sorted if h > dt.hour), None)
            if next_h is None:
                dt = (dt + datetime.timedelta(days=1)).replace(hour=0, minute=0)
            else:
                dt = dt.replace(hour=next_h, minute=0)
            continue

        if dt.minute not in mins:
            next_m = next((m for m in min_sorted if m > dt.minute), None)
            if next_m is None:
                dt = (dt + datetime.timedelta(hours=1)).replace(minute=0)
            else:
                dt = dt.replace(minute=next_m)
            continue

        return dt.timestamp()

    raise ValueError(f"Cron 表达式在未来 4 年内没有可触发时间: {expr}")


def _fmt_time(hour: int, minute: int) -> str:
    return f"{hour:02d}:{minute:02d}"


def _format_dow_list(dows: Set[int]) -> str:
    ordered = sorted(dows, key=lambda d: 7 if d == 0 else d)
    if ordered == [1, 2, 3, 4, 5]:
        return "工作日"
    if ordered == [6, 0]:
        return "周末"
    if len(ordered) == 7:
        return "每天"
    return "每周" + "、".join(_DOW_ZH[d] for d in ordered)


def describe_cron_zh(expr: str) -> str:
    """Produce a short, natural Chinese schedule label for a valid 5-field cron expression."""
    norm = validate_cron(expr)
    m_f, h_f, dom_f, mon_f, dow_f = norm.split()
    mins, hours, doms, months, dows, dom_wild, dow_wild = parse_cron(norm)

    if mon_f == "*" and dom_wild and dow_wild:
        # Every N minutes
        if m_f.startswith("*/") and h_f == "*":
            step = m_f[2:]
            return "每分钟" if step == "1" else f"每 {step} 分钟"
        if m_f == "*" and h_f == "*":
            return "每分钟"
        # Every N hours
        if len(mins) == 1 and h_f.startswith("*/"):
            step = int(h_f[2:])
            mm = next(iter(mins))
            suffix = "整点" if mm == 0 else f"第 {mm} 分"
            return f"每小时{suffix}" if step == 1 else f"每 {step} 小时（{suffix}）"
        if len(mins) == 1 and h_f == "*":
            mm = next(iter(mins))
            return "每小时整点" if mm == 0 else f"每小时第 {mm} 分"
        # Daily at specific time(s)
        if len(mins) == 1 and len(hours) <= 3:
            mm = next(iter(mins))
            times = " / ".join(_fmt_time(h, mm) for h in sorted(hours))
            return f"每天 {times}"

    if mon_f == "*" and dom_wild and not dow_wild and len(mins) == 1 and len(hours) <= 3:
        mm = next(iter(mins))
        times = " / ".join(_fmt_time(h, mm) for h in sorted(hours))
        return f"{_format_dow_list(dows)} {times}"

    if mon_f == "*" and not dom_wild and dow_wild and len(mins) == 1 and len(hours) == 1:
        hh, mm = next(iter(hours)), next(iter(mins))
        dom_str = "、".join(f"{d}日" for d in sorted(doms)[:4])
        if len(doms) > 4:
            dom_str += "等"
        return f"每月 {dom_str} {_fmt_time(hh, mm)}"

    if not mon_f == "*" and not dom_wild and dow_wild and len(mins) == 1 and len(hours) == 1 and len(months) == 1 and len(doms) == 1:
        return f"每年 {next(iter(months))}月{next(iter(doms))}日 {_fmt_time(next(iter(hours)), next(iter(mins)))}"

    return f"Cron {norm}"
