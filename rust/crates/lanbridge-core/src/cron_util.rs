use std::collections::BTreeSet;

use chrono::{Datelike, Duration, Local, NaiveDateTime, TimeZone, Timelike};

const DOW_ZH: [&str; 7] = ["日", "一", "二", "三", "四", "五", "六"];

#[derive(Debug, Clone)]
pub struct ParsedCron {
    mins: BTreeSet<u32>,
    hours: BTreeSet<u32>,
    doms: BTreeSet<u32>,
    months: BTreeSet<u32>,
    dows: BTreeSet<u32>,
    dom_wild: bool,
    dow_wild: bool,
}

fn parse_named_value(token: &str, lo: u32, hi: u32, is_month: bool, is_dow: bool) -> Result<u32, String> {
    let u = token.trim().to_ascii_uppercase();
    if is_month {
        let m = match u.as_str() {
            "JAN" => Some(1), "FEB" => Some(2), "MAR" => Some(3), "APR" => Some(4),
            "MAY" => Some(5), "JUN" => Some(6), "JUL" => Some(7), "AUG" => Some(8),
            "SEP" => Some(9), "OCT" => Some(10), "NOV" => Some(11), "DEC" => Some(12),
            _ => None,
        };
        if let Some(v) = m {
            return Ok(v);
        }
    }
    if is_dow {
        let d = match u.as_str() {
            "SUN" => Some(0), "MON" => Some(1), "TUE" => Some(2), "WED" => Some(3),
            "THU" => Some(4), "FRI" => Some(5), "SAT" => Some(6),
            _ => None,
        };
        if let Some(v) = d {
            return Ok(v);
        }
    }
    let v: u32 = u
        .parse()
        .map_err(|_| format!("无效的 Cron 数值: {token}"))?;
    if is_dow && v == 7 {
        return Ok(0);
    }
    if v < lo || v > hi {
        return Err(format!("Cron 数值超出范围 ({lo}-{hi}): {token}"));
    }
    Ok(v)
}

fn parse_field(
    raw: &str,
    lo: u32,
    hi: u32,
    is_month: bool,
    is_dow: bool,
) -> Result<(BTreeSet<u32>, bool), String> {
    let field = raw.trim();
    if field.is_empty() {
        return Err("Cron 字段不能为空".to_string());
    }
    let mut is_wild = field == "*";
    let mut out = BTreeSet::new();
    for part in field.split(',') {
        let p = part.trim();
        if p.is_empty() {
            return Err(format!("无效的 Cron 片段: {field}"));
        }
        let (base, step) = if let Some((b, s)) = p.split_once('/') {
            let st: u32 = s.trim().parse().map_err(|_| format!("无效的 Cron 步长: {p}"))?;
            if st == 0 {
                return Err(format!("Cron 步长必须大于 0: {p}"));
            }
            (b.trim(), st)
        } else {
            (p, 1)
        };

        let (start, end) = if base == "*" {
            if step == 1 && !field.contains(',') {
                is_wild = true;
            }
            (lo, hi)
        } else if let Some((a, b)) = base.split_once('-') {
            let s = parse_named_value(a, lo, hi, is_month, is_dow)?;
            let mut e = parse_named_value(b, lo, hi, is_month, is_dow)?;
            if is_dow && b.trim() == "7" {
                e = 7;
            }
            if s > e {
                return Err(format!("无效的 Cron 区间: {p}"));
            }
            (s, e)
        } else {
            let s = parse_named_value(base, lo, hi, is_month, is_dow)?;
            let e = if p.contains('/') { hi } else { s };
            (s, e)
        };

        let mut v = start;
        while v <= end {
            out.insert(if is_dow && v == 7 { 0 } else { v });
            v += step;
        }
    }
    if out.is_empty() {
        return Err(format!("Cron 字段未匹配任何值: {field}"));
    }
    Ok((out, is_wild))
}

pub fn parse_cron(expr: &str) -> Result<ParsedCron, String> {
    let parts: Vec<&str> = expr.split_whitespace().collect();
    if parts.len() != 5 {
        return Err(format!(
            "仅支持标准 5 段 Cron 表达式（分 时 日 月 周），当前为: {expr}"
        ));
    }
    let (mins, _) = parse_field(parts[0], 0, 59, false, false)?;
    let (hours, _) = parse_field(parts[1], 0, 23, false, false)?;
    let (doms, dom_wild) = parse_field(parts[2], 1, 31, false, false)?;
    let (months, _) = parse_field(parts[3], 1, 12, true, false)?;
    let (dows, dow_wild) = parse_field(parts[4], 0, 7, false, true)?;
    Ok(ParsedCron {
        mins,
        hours,
        doms,
        months,
        dows,
        dom_wild,
        dow_wild,
    })
}

pub fn validate_cron(expr: &str) -> Result<String, String> {
    parse_cron(expr)?;
    Ok(expr.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn day_matches(dt: &NaiveDateTime, p: &ParsedCron) -> bool {
    let cron_dow = (dt.weekday().num_days_from_sunday()) % 7;
    let dom_ok = p.doms.contains(&dt.day());
    let dow_ok = p.dows.contains(&cron_dow);
    if !p.dom_wild && !p.dow_wild {
        dom_ok || dow_ok
    } else {
        dom_ok && dow_ok
    }
}

fn last_day_of_month(year: i32, month: u32) -> u32 {
    let (ny, nm) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    chrono::NaiveDate::from_ymd_opt(ny, nm, 1)
        .and_then(|d| d.pred_opt())
        .map(|d| d.day())
        .unwrap_or(28)
}

/// Compute the next local-time UNIX epoch strictly after `after_ts`.
pub fn next_run_after(expr: &str, after_ts: f64) -> Result<f64, String> {
    let p = parse_cron(expr)?;
    let base_secs = after_ts.floor() as i64;
    let base_dt = Local
        .timestamp_opt(base_secs, 0)
        .single()
        .unwrap_or_else(Local::now)
        .naive_local();
    let mut dt = base_dt
        .with_second(0)
        .and_then(|d| d.with_nanosecond(0))
        .unwrap_or(base_dt)
        + Duration::minutes(1);
    let max_year = dt.year() + 4;

    while dt.year() <= max_year {
        if !p.months.contains(&dt.month()) {
            let (ny, nm) = if dt.month() == 12 {
                (dt.year() + 1, 1)
            } else {
                (dt.year(), dt.month() + 1)
            };
            dt = chrono::NaiveDate::from_ymd_opt(ny, nm, 1)
                .unwrap()
                .and_hms_opt(0, 0, 0)
                .unwrap();
            continue;
        }
        let last_day = last_day_of_month(dt.year(), dt.month());
        if dt.day() > last_day || !day_matches(&dt, &p) {
            if dt.day() >= last_day {
                let (ny, nm) = if dt.month() == 12 {
                    (dt.year() + 1, 1)
                } else {
                    (dt.year(), dt.month() + 1)
                };
                dt = chrono::NaiveDate::from_ymd_opt(ny, nm, 1)
                    .unwrap()
                    .and_hms_opt(0, 0, 0)
                    .unwrap();
            } else {
                dt = dt
                    .date()
                    .succ_opt()
                    .unwrap()
                    .and_hms_opt(0, 0, 0)
                    .unwrap();
            }
            continue;
        }
        if !p.hours.contains(&dt.hour()) {
            if let Some(&nh) = p.hours.iter().find(|&&h| h > dt.hour()) {
                dt = dt.date().and_hms_opt(nh, 0, 0).unwrap();
            } else {
                dt = dt
                    .date()
                    .succ_opt()
                    .unwrap()
                    .and_hms_opt(0, 0, 0)
                    .unwrap();
            }
            continue;
        }
        if !p.mins.contains(&dt.minute()) {
            if let Some(&nm) = p.mins.iter().find(|&&m| m > dt.minute()) {
                dt = dt.date().and_hms_opt(dt.hour(), nm, 0).unwrap();
            } else {
                dt = (dt + Duration::hours(1))
                    .with_minute(0)
                    .unwrap_or(dt + Duration::hours(1));
            }
            continue;
        }

        let local_res = Local.from_local_datetime(&dt);
        if let Some(resolved) = local_res.earliest().or_else(|| local_res.latest()) {
            return Ok(resolved.timestamp() as f64);
        }
        dt += Duration::minutes(1);
    }

    Err(format!("Cron 表达式在未来 4 年内没有可触发时间: {expr}"))
}

pub fn describe_cron_zh(expr: &str) -> String {
    let parts: Vec<&str> = expr.split_whitespace().collect();
    if parts.len() != 5 {
        return expr.to_string();
    }
    let (m, h, dom, mon, dow) = (parts[0], parts[1], parts[2], parts[3], parts[4]);
    if m.starts_with("*/") && h == "*" && dom == "*" && mon == "*" && dow == "*" {
        return format!("每 {} 分钟", &m[2..]);
    }
    if m == "0" && h == "*" && dom == "*" && mon == "*" && dow == "*" {
        return "每 1 小时".to_string();
    }
    if m == "0" && h.starts_with("*/") && dom == "*" && mon == "*" && dow == "*" {
        return format!("每 {} 小时", &h[2..]);
    }
    if let (Ok(mv), Ok(hv)) = (m.parse::<u32>(), h.parse::<u32>()) {
        let tm = format!("{hv:02}:{mv:02}");
        if dom == "*" && mon == "*" && dow == "*" {
            return format!("每天 {tm}");
        }
        if dom == "*" && mon == "*" && dow == "1-5" {
            return format!("工作日 {tm}");
        }
        if let Ok(parsed) = parse_cron(expr) {
            if dom == "*" && mon == "*" && !parsed.dow_wild {
                let mut ordered: Vec<u32> = parsed.dows.into_iter().collect();
                ordered.sort_by_key(|&d| if d == 0 { 7 } else { d });
                let lbl = ordered
                    .into_iter()
                    .map(|d| format!("周{}", DOW_ZH[d as usize]))
                    .collect::<Vec<_>>()
                    .join("、");
                return format!("每{lbl} {tm}");
            }
        }
    }
    expr.to_string()
}
