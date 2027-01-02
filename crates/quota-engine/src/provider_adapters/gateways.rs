use super::{
    list, pool, scaled, scaled_amount, AdapterError, Draft, InvalidResponse, Parsed,
};
use crate::resource_contract::{amount, instant, javascript_iso};
use regex::Regex;
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::OnceLock};
use usage_engine::amount::amount_str;

fn double_decimal(normalized: &str) -> Option<String> {
    let (whole, frac) = normalized.split_once('.').unwrap_or((normalized, ""));
    let mut digits: Vec<u8> = whole
        .bytes()
        .chain(frac.bytes())
        .map(|b| b.wrapping_sub(b'0'))
        .collect();
    if digits.iter().any(|&d| d > 9) {
        return None;
    }
    let mut carry = 0u8;
    for d in digits.iter_mut().rev() {
        let v = (*d) * 2 + carry;
        *d = v % 10;
        carry = v / 10;
    }
    let mut out = String::with_capacity(digits.len() + 2);
    if carry > 0 {
        out.push((b'0' + carry) as char);
    }
    let split = digits.len() - frac.len();
    for (i, d) in digits.iter().enumerate() {
        if i == split && !frac.is_empty() {
            out.push('.');
        }
        out.push((b'0' + *d) as char);
    }
    amount_str(&out)
}

/// Converts NewAPI / OneAPI internal integer quota units (500,000 = $1 USD) to exact USD decimal.
/// Exact math: x / 500_000 == (x * 2) / 1_000_000.
fn quota_units_to_usd(raw: &Value) -> Result<String, AdapterError> {
    let normalized = amount(raw).ok_or(InvalidResponse)?;
    let doubled = double_decimal(&normalized).ok_or(InvalidResponse)?;
    scaled_amount(&doubled, 6).ok_or(InvalidResponse)
}

fn add_decimals(values: &[String]) -> Option<String> {
    if values.is_empty() {
        return Some("0".to_owned());
    }
    let mut max_frac = 0usize;
    let mut parts: Vec<(&str, &str)> = Vec::with_capacity(values.len());
    for v in values {
        let (w, f) = v.split_once('.').unwrap_or((v.as_str(), ""));
        max_frac = max_frac.max(f.len());
        parts.push((w, f));
    }
    let mut acc: Vec<u8> = vec![0];
    for (w, f) in parts {
        let mut num = String::with_capacity(w.len() + max_frac);
        num.push_str(w);
        num.push_str(f);
        for _ in f.len()..max_frac {
            num.push('0');
        }
        let bytes: Vec<u8> = num.bytes().rev().map(|b| b.wrapping_sub(b'0')).collect();
        if bytes.iter().any(|&d| d > 9) {
            return None;
        }
        if acc.len() < bytes.len() {
            acc.resize(bytes.len(), 0);
        }
        let mut carry = 0u8;
        for i in 0..acc.len() {
            let b = bytes.get(i).copied().unwrap_or(0);
            let sum = acc[i] + b + carry;
            acc[i] = sum % 10;
            carry = sum / 10;
        }
        if carry > 0 {
            acc.push(carry);
        }
    }
    while acc.len() > max_frac + 1 && *acc.last().unwrap_or(&0) == 0 {
        acc.pop();
    }
    let mut out = String::with_capacity(acc.len() + 2);
    for (rev_idx, d) in acc.iter().rev().enumerate() {
        let pos_from_right = acc.len() - rev_idx;
        if max_frac > 0 && pos_from_right == max_frac {
            if out.is_empty() {
                out.push('0');
            }
            out.push('.');
        }
        out.push((b'0' + *d) as char);
    }
    amount_str(&out)
}

fn parse_percent_flex(value: &Value) -> Option<f64> {
    if let Some(n) = value.as_f64() {
        return (n.is_finite() && (0.0..=100.0).contains(&n)).then_some(n);
    }
    let text = value.as_str()?.trim().trim_end_matches('%').trim();
    let n = text.parse::<f64>().ok()?;
    (n.is_finite() && (0.0..=100.0).contains(&n)).then_some(n)
}

fn parse_epoch_iso(value: &Value) -> Option<String> {
    if value.is_null() {
        return None;
    }
    if let Some(s) = value.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(iso) = instant(&Value::String(trimmed.to_owned())) {
            return Some(iso);
        }
        if (10..=13).contains(&trimmed.len()) && trimmed.bytes().all(|b| b.is_ascii_digit()) {
            let n = trimmed.parse::<i64>().ok()?;
            let ms = if trimmed.len() <= 10 { n * 1000 } else { n };
            return (ms > 0 && ms <= 8_640_000_000_000_000).then(|| javascript_iso(ms));
        }
        return None;
    }
    if let Some(n) = value.as_f64().filter(|n| n.is_finite() && *n > 0.0) {
        let ms = if n < 1e11 { (n * 1000.0) as i64 } else { n as i64 };
        return (ms > 0 && ms <= 8_640_000_000_000_000).then(|| javascript_iso(ms));
    }
    None
}

fn currency_code(value: &Value, default: &str) -> String {
    value
        .as_str()
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| s.len() == 3 && s.bytes().all(|b| b.is_ascii_uppercase()))
        .unwrap_or_else(|| default.to_owned())
}

pub(super) fn droid_api(raw: &Value) -> Parsed<'_> {
    let mut draft = Draft::new(Vec::new(), false);
    if raw["hasActiveSubscription"] == json!(true) {
        draft.entitlement_state = "active";
    }
    let Some(limits) = raw.get("limits").and_then(Value::as_object) else {
        return Err(AdapterError::QuotaUnavailable);
    };
    for (pool_key, pool_label) in [("standard", "标准池"), ("droidCore", "Droid Core")] {
        let Some(bucket) = limits.get(pool_key).and_then(Value::as_object) else {
            continue;
        };
        let mut windows = Vec::new();
        for (win_key, win_label, duration, role) in [
            ("fiveHour", "5 小时", Some(300), "primary"),
            ("sevenDay", "7 天", Some(10080), "secondary"),
            ("thirtyDay", "30 天", Some(43200), "secondary"),
        ] {
            let Some(meter) = bucket.get(win_key).and_then(Value::as_object) else {
                continue;
            };
            let used = parse_percent_flex(meter.get("usedPercent").unwrap_or(&Value::Null))
                .ok_or(InvalidResponse)?;
            let resets_at = meter
                .get("windowEnd")
                .and_then(parse_epoch_iso)
                .map(Value::String)
                .unwrap_or(Value::Null);
            windows.push(json!({
                "id": win_key,
                "label": win_label,
                "role": role,
                "cadence": "rolling",
                "durationMins": duration,
                "unit": "percent",
                "usedPercent": used,
                "resetsAt": resets_at,
            }));
        }
        if !windows.is_empty() {
            draft.pools.push(pool(pool_key, pool_label, "account", windows, vec![]));
        }
    }
    Ok(draft)
}

pub(super) fn openrouter_credits(raw: &Value) -> Parsed<'_> {
    let data = raw["data"].as_object().ok_or(InvalidResponse)?;
    let total = amount(data.get("total_credits").unwrap_or(&Value::Null)).ok_or(InvalidResponse)?;
    let used = amount(data.get("total_usage").unwrap_or(&Value::Null)).ok_or(InvalidResponse)?;
    let balance = json!({
        "id": "credits",
        "label": "账户余额",
        "kind": "purchased",
        "unit": "currency",
        "currency": "USD",
        "total": total,
        "used": used,
        "remainingMode": "total-minus-used",
    });
    Ok(Draft::new(
        vec![pool("openrouter-credits", "OpenRouter 账户余额", "account", vec![], vec![balance])],
        false,
    ))
}

pub(super) fn openrouter_key(raw: &Value) -> Parsed<'_> {
    let data = raw["data"].as_object().ok_or(InvalidResponse)?;
    let mut windows = Vec::new();
    let mut balances = Vec::new();
    let resets_at = data
        .get("limit_reset")
        .and_then(parse_epoch_iso)
        .map(Value::String)
        .unwrap_or(Value::Null);
    if let Some(limit_val) = data.get("limit").filter(|v| !v.is_null()) {
        let total = amount(limit_val).ok_or(InvalidResponse)?;
        let used = data.get("usage").and_then(amount);
        let rem = data.get("limit_remaining").and_then(amount);
        let mut win = json!({
            "id": "key-limit",
            "label": "Key 额度上限",
            "unit": "currency",
            "currency": "USD",
            "total": total,
            "resetsAt": resets_at,
        });
        if let Some(u) = used {
            win["used"] = json!(u);
        }
        if let Some(r) = rem {
            win["remaining"] = json!(r);
        } else {
            win["remainingMode"] = json!("total-minus-used");
        }
        windows.push(win);
    }
    for (field, id, label) in [
        ("usage_daily", "daily-spend", "今日消费"),
        ("usage_weekly", "weekly-spend", "本周消费"),
        ("usage_monthly", "monthly-spend", "本月消费"),
    ] {
        if let Some(val) = data.get(field).filter(|v| !v.is_null()) {
            let used = amount(val).ok_or(InvalidResponse)?;
            balances.push(json!({
                "id": id,
                "label": label,
                "kind": "unknown",
                "unit": "currency",
                "currency": "USD",
                "used": used,
                "remainingMode": "reported-only",
            }));
        }
    }
    if windows.is_empty() && balances.is_empty() {
        if let Some(val) = data.get("usage").filter(|v| !v.is_null()) {
            let used = amount(val).ok_or(InvalidResponse)?;
            balances.push(json!({
                "id": "total-spend",
                "label": "Key 累计消费",
                "kind": "unknown",
                "unit": "currency",
                "currency": "USD",
                "used": used,
                "remainingMode": "reported-only",
            }));
        }
    }
    let mut draft = Draft::new(
        vec![pool("openrouter-key", "OpenRouter 单 Key 额度", "account", windows, balances)],
        true,
    );
    if data.get("is_free_tier") == Some(&json!(true)) {
        draft.plan = Some(json!("Free"));
    }
    Ok(draft)
}

pub(super) fn ollama_cloud(raw: &Value) -> Parsed<'_> {
    let mut pools = Vec::new();
    if let Some(inc) = raw.get("included").and_then(Value::as_object) {
        let remaining = inc.get("balance_usd").and_then(amount);
        let total = inc.get("allowance_usd").and_then(amount);
        if remaining.is_some() || total.is_some() {
            let resets_at = inc
                .get("period")
                .and_then(|p| p.get("until"))
                .and_then(parse_epoch_iso)
                .map(Value::String)
                .unwrap_or(Value::Null);
            let mut win = json!({
                "id": "included",
                "label": "周期包含额度",
                "unit": "currency",
                "currency": "USD",
                "resetsAt": resets_at,
            });
            if let Some(t) = total {
                win["total"] = json!(t);
            }
            if let Some(r) = remaining {
                win["remaining"] = json!(r);
            }
            pools.push(pool("included", "订阅包含额度", "account", vec![win], vec![]));
        }
    }
    if let Some(pur) = raw.get("purchased").and_then(Value::as_object) {
        if let Some(rem) = pur.get("balance_usd").and_then(amount) {
            pools.push(pool(
                "purchased",
                "预付余额",
                "account",
                vec![],
                vec![json!({
                    "id": "purchased",
                    "label": "预付余额",
                    "kind": "purchased",
                    "unit": "currency",
                    "currency": "USD",
                    "remaining": rem,
                })],
            ));
        }
    }
    Ok(Draft::new(pools, false))
}

fn parse_int_flex(value: Option<&Value>) -> Option<i64> {
    let v = value?;
    if let Some(n) = v.as_i64() {
        return Some(n);
    }
    if let Some(n) = v.as_f64().filter(|n| n.is_finite() && n.fract() == 0.0) {
        return Some(n as i64);
    }
    v.as_str()?.trim().parse::<i64>().ok()
}

fn sanitize_pool_id(raw_name: &str, idx: usize, used_ids: &mut std::collections::HashSet<String>) -> String {
    let mut cleaned = String::new();
    let mut prev_dash = false;
    for ch in raw_name.to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.') {
            cleaned.push(ch);
            prev_dash = false;
        } else if !prev_dash && !cleaned.is_empty() {
            cleaned.push('-');
            prev_dash = true;
        }
        if cleaned.len() >= 88 {
            break;
        }
    }
    let trimmed = cleaned.trim_matches('-');
    let base = if trimmed.is_empty() {
        format!("pool-{idx}")
    } else {
        trimmed.to_owned()
    };
    let mut candidate = base.clone();
    let mut suffix = 2usize;
    while used_ids.contains(&candidate) {
        let prefix = &base[..base.len().min(84)];
        candidate = format!("{prefix}-{suffix}");
        suffix += 1;
    }
    used_ids.insert(candidate.clone());
    candidate
}

pub(super) fn minimax_plan(raw: &Value) -> Parsed<'_> {
    if let Some(base) = raw.get("base_resp").and_then(Value::as_object) {
        let code = parse_int_flex(base.get("status_code")).unwrap_or(0);
        if matches!(code, 1004 | 2049 | 401) {
            return Err(AdapterError::AuthRequired);
        }
        if code != 0 {
            return Err(InvalidResponse);
        }
    }
    let items = list(&raw["model_remains"], 32)?;
    let mut pools = Vec::new();
    let mut used_ids = std::collections::HashSet::new();
    for (idx, item) in items.iter().enumerate() {
        if !item.is_object() {
            return Err(InvalidResponse);
        }
        let raw_name = item["model_name"].as_str().unwrap_or("").trim();
        let model_name = if raw_name.is_empty() { "general" } else { raw_name };
        let pool_id = sanitize_pool_id(model_name, idx, &mut used_ids);
        let pool_label = if model_name.eq_ignore_ascii_case("general") {
            "通用模型".to_owned()
        } else {
            model_name.to_owned()
        };
        let mut windows = Vec::new();
        let interval_status = parse_int_flex(item.get("current_interval_status"));
        if interval_status == Some(3) {
            windows.push(json!({
                "id": "interval",
                "label": "5 小时",
                "role": "primary",
                "unit": "percent",
                "availability": "unlimited",
                "resetsAt": Value::Null,
            }));
        } else {
            let used = item
                .get("current_interval_remaining_percent")
                .and_then(parse_percent_flex)
                .map(|rem| (100.0 - rem).clamp(0.0, 100.0))
                .or_else(|| {
                    item.get("current_interval_used_percent")
                        .and_then(parse_percent_flex)
                });
            if let Some(used_pct) = used {
                let dur = match (item["start_time"].as_i64(), item["end_time"].as_i64()) {
                    (Some(s), Some(e)) if e > s => Some(((e - s) / 60_000).max(1)),
                    _ => Some(300),
                };
                let resets_at = parse_epoch_iso(&item["end_time"])
                    .map(Value::String)
                    .unwrap_or(Value::Null);
                windows.push(json!({
                    "id": "interval",
                    "label": "短周期窗口",
                    "role": "primary",
                    "cadence": "rolling",
                    "durationMins": dur,
                    "unit": "percent",
                    "usedPercent": used_pct,
                    "resetsAt": resets_at,
                }));
            }
        }
        let weekly_status = parse_int_flex(item.get("current_weekly_status"));
        if weekly_status == Some(3) {
            windows.push(json!({
                "id": "weekly",
                "label": "每周",
                "role": "secondary",
                "unit": "percent",
                "availability": "unlimited",
                "resetsAt": Value::Null,
            }));
        } else {
            let used = item
                .get("current_weekly_remaining_percent")
                .and_then(parse_percent_flex)
                .map(|rem| (100.0 - rem).clamp(0.0, 100.0))
                .or_else(|| {
                    item.get("current_weekly_used_percent")
                        .and_then(parse_percent_flex)
                });
            if let Some(used_pct) = used {
                let resets_at = parse_epoch_iso(&item["weekly_end_time"])
                    .map(Value::String)
                    .unwrap_or(Value::Null);
                windows.push(json!({
                    "id": "weekly",
                    "label": "每周",
                    "role": "secondary",
                    "cadence": "calendar",
                    "durationMins": 10080,
                    "unit": "percent",
                    "usedPercent": used_pct,
                    "resetsAt": resets_at,
                }));
            }
        }
        if !windows.is_empty() {
            pools.push(pool(&pool_id, &pool_label, "account", windows, vec![]));
        }
    }
    Ok(Draft::new(pools, false))
}

pub(super) fn volcengine_ark(raw: &Value) -> Parsed<'_> {
    if let Some(err) = raw["ResponseMetadata"].get("Error").filter(|v| v.is_object()) {
        let code = err["Code"].as_str().unwrap_or("");
        if code.contains("Auth") || code.contains("Signature") || code.contains("AccessDenied") {
            return Err(AdapterError::AuthRequired);
        }
        return Err(InvalidResponse);
    }
    let result = raw["Result"].as_object().ok_or(InvalidResponse)?;
    let quotas = list(result.get("QuotaUsage").unwrap_or(&Value::Null), 32)?;
    let mut windows = Vec::new();
    for (idx, row) in quotas.iter().enumerate() {
        if !row.is_object() {
            return Err(InvalidResponse);
        }
        let level = row["Level"].as_str().unwrap_or("").trim().to_ascii_lowercase();
        let (id, label, duration, role) = match level.as_str() {
            "session" | "5h" | "five_hour" => ("session", "会话窗口", Some(300), "primary"),
            "weekly" | "week" => ("weekly", "每周", Some(10080), "secondary"),
            "monthly" | "month" => ("monthly", "每月", None, "secondary"),
            _ => ("window", "周期窗口", None, if idx == 0 { "primary" } else { "secondary" }),
        };
        let used = parse_percent_flex(&row["Percent"]).ok_or(InvalidResponse)?;
        let resets_at = parse_epoch_iso(&row["ResetTimestamp"])
            .map(Value::String)
            .unwrap_or(Value::Null);
        let win_id = if id == "window" {
            format!("window-{idx}")
        } else {
            id.to_owned()
        };
        windows.push(json!({
            "id": win_id,
            "label": label,
            "role": role,
            "durationMins": duration,
            "unit": "percent",
            "usedPercent": used,
            "resetsAt": resets_at,
        }));
    }
    let mut draft = Draft::new(
        vec![pool("ark-coding-plan", "方舟 Coding Plan", "account", windows, vec![])],
        false,
    );
    draft.entitlement_state = match result
        .get("Status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "running" | "active" => "active",
        "expired" => "expired",
        _ => "unknown",
    };
    Ok(draft)
}

pub(super) fn openai_org_costs(raw: &Value) -> Parsed<'_> {
    let buckets = list(&raw["data"], 100)?;
    let mut by_currency: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut latest_by_currency: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut latest_start: i64 = -1;
    for bucket in buckets {
        if !bucket.is_object() {
            return Err(InvalidResponse);
        }
        let start = bucket["start_time"].as_i64().unwrap_or(0);
        let results = list(&bucket["results"], 500)?;
        let is_latest = start >= latest_start;
        if start > latest_start {
            latest_start = start;
            latest_by_currency.clear();
        }
        for row in results {
            let amt = row["amount"].as_object().ok_or(InvalidResponse)?;
            let val = amount(amt.get("value").unwrap_or(&Value::Null)).ok_or(InvalidResponse)?;
            let cur = currency_code(amt.get("currency").unwrap_or(&Value::Null), "USD");
            by_currency.entry(cur.clone()).or_default().push(val.clone());
            if is_latest {
                latest_by_currency.entry(cur).or_default().push(val);
            }
        }
    }
    if by_currency.is_empty() {
        by_currency.insert("USD".to_owned(), vec!["0".to_owned()]);
    }
    let mut pools = Vec::new();
    for (cur, vals) in &by_currency {
        let total_30d = add_decimals(vals).ok_or(InvalidResponse)?;
        let mut balances = vec![json!({
            "id": "30d-spend",
            "label": "近 30 天组织费用",
            "kind": "unknown",
            "unit": "currency",
            "currency": cur,
            "used": total_30d,
            "remainingMode": "reported-only",
        })];
        if let Some(day_vals) = latest_by_currency.get(cur) {
            if let Some(day_sum) = add_decimals(day_vals) {
                balances.push(json!({
                    "id": "latest-day-spend",
                    "label": "最近一天费用",
                    "kind": "unknown",
                    "unit": "currency",
                    "currency": cur,
                    "used": day_sum,
                    "remainingMode": "reported-only",
                }));
            }
        }
        pools.push(pool(
            cur,
            &format!("OpenAI API 费用 · {cur}"),
            "workspace",
            vec![],
            balances,
        ));
    }
    Ok(Draft::new(pools, true))
}

pub(super) fn zenmux_payg(raw: &Value) -> Parsed<'_> {
    if raw["success"] == false {
        return Err(InvalidResponse);
    }
    let data = raw["data"].as_object().ok_or(InvalidResponse)?;
    let cur = currency_code(data.get("currency").unwrap_or(&Value::Null), "USD");
    let mut balances = Vec::new();
    for (key, id, label, kind) in [
        ("total_credits", "total", "总可用余额", "unknown"),
        ("top_up_credits", "topup", "充值余额（总额组成）", "purchased"),
        ("bonus_credits", "bonus", "赠送余额（总额组成）", "promotional"),
    ] {
        if let Some(v) = data.get(key).filter(|v| !v.is_null()) {
            let val = amount(v).ok_or(InvalidResponse)?;
            balances.push(json!({
                "id": id,
                "label": label,
                "kind": kind,
                "unit": "currency",
                "currency": cur,
                "remaining": val,
            }));
        }
    }
    Ok(Draft::new(
        vec![pool(&cur, &format!("{cur} · 总额与组成不可相加"), "account", vec![], balances)],
        false,
    ))
}

pub(super) fn zenmux_subscription(raw: &Value) -> Parsed<'_> {
    if raw["success"] == false {
        return Err(InvalidResponse);
    }
    let data = raw["data"].as_object().ok_or(InvalidResponse)?;
    let mut windows = Vec::new();
    for (key, id, label, duration, role) in [
        ("quota_5_hour", "five-hour", "5 小时", Some(300), "primary"),
        ("quota_7_day", "seven-day", "7 天", Some(10080), "secondary"),
    ] {
        let Some(meter) = data.get(key).and_then(Value::as_object) else {
            continue;
        };
        let raw_pct = meter
            .get("usage_percentage")
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite() && *n >= 0.0)
            .ok_or(InvalidResponse)?;
        let used_pct = if raw_pct > 0.0 && raw_pct < 1.0 {
            (raw_pct * 100.0).clamp(0.0, 100.0)
        } else if raw_pct <= 100.0 {
            raw_pct
        } else {
            return Err(InvalidResponse);
        };
        let resets_at = meter
            .get("resets_at")
            .and_then(parse_epoch_iso)
            .map(Value::String)
            .unwrap_or(Value::Null);
        windows.push(json!({
            "id": id,
            "label": label,
            "role": role,
            "cadence": "rolling",
            "durationMins": duration,
            "unit": "percent",
            "usedPercent": used_pct,
            "resetsAt": resets_at,
        }));
    }
    let mut draft = Draft::new(
        vec![pool("zenmux-sub", "ZenMux 订阅窗口", "account", windows, vec![])],
        false,
    );
    if let Some(plan) = data.get("plan").and_then(Value::as_object) {
        if let Some(tier) = plan.get("tier").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            draft.plan = Some(json!(tier));
        }
        if let Some(exp) = plan.get("expires_at").and_then(parse_epoch_iso) {
            draft.valid_until_iso = Some(exp);
        }
    }
    draft.entitlement_state = match data
        .get("account_status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "healthy" | "active" => "active",
        "expired" => "expired",
        _ => "unknown",
    };
    Ok(draft)
}

pub(super) fn newapi_self(raw: &Value) -> Parsed<'_> {
    if raw["success"] == false {
        let msg = raw["message"].as_str().unwrap_or("").to_ascii_lowercase();
        if msg.contains("auth") || msg.contains("token") || msg.contains("未登录") || msg.contains("无效") {
            return Err(AdapterError::AuthRequired);
        }
        return Err(InvalidResponse);
    }
    let data = raw["data"].as_object().ok_or(InvalidResponse)?;
    let mut balances = Vec::new();
    if let Some(q) = data.get("quota").filter(|v| !v.is_null()) {
        let rem = quota_units_to_usd(q)?;
        let used = data
            .get("used_quota")
            .filter(|v| !v.is_null())
            .map(quota_units_to_usd)
            .transpose()?;
        let mut bal = json!({
            "id": "quota",
            "label": "账户余额",
            "kind": "purchased",
            "unit": "currency",
            "currency": "USD",
            "remaining": rem,
        });
        if let Some(u) = used {
            bal["used"] = json!(u);
        }
        balances.push(bal);
    }
    if let Some(details) = data.get("details").and_then(Value::as_object) {
        for (key, id, label, kind) in [
            ("wallet_quota", "wallet", "钱包余额", "purchased"),
            ("subscription_quota", "subscription", "订阅余额", "subscription"),
        ] {
            if let Some(v) = details.get(key).filter(|v| !v.is_null()) {
                let rem = quota_units_to_usd(v)?;
                if rem != "0" {
                    balances.push(json!({
                        "id": id,
                        "label": label,
                        "kind": kind,
                        "unit": "currency",
                        "currency": "USD",
                        "remaining": rem,
                    }));
                }
            }
        }
    }
    Ok(Draft::new(
        vec![pool("account-balance", "账户余额", "account", vec![], balances)],
        false,
    ))
}

pub(super) fn aihubmix_key(raw: &Value) -> Parsed<'_> {
    if raw["success"] == false {
        return Err(AdapterError::AuthRequired);
    }
    let source = raw["data"]
        .as_object()
        .or_else(|| raw.as_object())
        .ok_or(InvalidResponse)?;
    let mut balances = Vec::new();
    if let Some(q) = source.get("quota").or_else(|| source.get("remain_quota")).filter(|v| !v.is_null()) {
        let rem = quota_units_to_usd(q)?;
        let mut bal = json!({
            "id": "key-balance",
            "label": "Key 剩余余额",
            "kind": "purchased",
            "unit": "currency",
            "currency": "USD",
            "remaining": rem,
        });
        if let Some(u) = source.get("used_quota").filter(|v| !v.is_null()) {
            bal["used"] = json!(quota_units_to_usd(u)?);
        }
        balances.push(bal);
    } else if let Some(direct) = source
        .get("total_available")
        .or_else(|| source.get("balance"))
        .or_else(|| source.get("remain"))
        .filter(|v| !v.is_null())
    {
        let rem = amount(direct).ok_or(InvalidResponse)?;
        balances.push(json!({
            "id": "key-balance",
            "label": "Key 剩余余额",
            "kind": "purchased",
            "unit": "currency",
            "currency": "USD",
            "remaining": rem,
        }));
    }
    Ok(Draft::new(
        vec![pool("aihubmix-key", "AIHubMix Key 余额", "account", vec![], balances)],
        false,
    ))
}

pub(super) fn newapi_billing(raw: &Value) -> Parsed<'_> {
    let sub = raw
        .get("subscription")
        .and_then(Value::as_object)
        .or_else(|| raw.as_object())
        .ok_or(InvalidResponse)?;
    let usage_obj = raw.get("usage").and_then(Value::as_object);
    let mut balances = Vec::new();
    if let Some(b) = sub.get("balances").and_then(Value::as_object) {
        let total = b.get("total_granted").and_then(amount);
        let used = b.get("total_used").and_then(amount);
        let rem = b.get("total_available").and_then(amount);
        if total.is_some() || rem.is_some() {
            let mut bal = json!({
                "id": "billing",
                "label": "账单额度",
                "kind": "purchased",
                "unit": "currency",
                "currency": "USD",
            });
            if let Some(t) = total {
                bal["total"] = json!(t);
            }
            if let Some(u) = used {
                bal["used"] = json!(u);
            }
            if let Some(r) = rem {
                bal["remaining"] = json!(r);
            } else {
                bal["remainingMode"] = json!("total-minus-used");
            }
            balances.push(bal);
        }
    } else if let Some(limit) = sub.get("hard_limit_usd").or_else(|| sub.get("system_hard_limit_usd")).filter(|v| !v.is_null()) {
        let total = amount(limit).ok_or(InvalidResponse)?;
        let used = usage_obj
            .and_then(|u| u.get("total_usage"))
            .filter(|v| !v.is_null())
            .map(|v| scaled(v, 2))
            .transpose()?;
        let mut bal = json!({
            "id": "billing",
            "label": "兼容账单额度",
            "kind": "purchased",
            "unit": "currency",
            "currency": "USD",
            "total": total,
        });
        if let Some(u) = used {
            bal["used"] = json!(u);
            bal["remainingMode"] = json!("total-minus-used");
        } else {
            bal["remainingMode"] = json!("reported-only");
        }
        balances.push(bal);
    }
    let incomplete = usage_obj.is_none() && sub.get("balances").and_then(Value::as_object).is_none();
    let draft = Draft::new(
        vec![pool("gateway-billing", "网关账单额度", "account", vec![], balances)],
        incomplete,
    );
    Ok(draft)
}

pub(super) fn sub2api_account(raw: &Value) -> Parsed<'_> {
    let acc_root = raw.get("account").unwrap_or(raw);
    if acc_root["success"] == false {
        return Err(AdapterError::AuthRequired);
    }
    let acc = acc_root
        .get("data")
        .and_then(Value::as_object)
        .or_else(|| acc_root.as_object())
        .ok_or(InvalidResponse)?;
    let mut pools = Vec::new();
    let mut wallet_balances = Vec::new();
    if let Some(bal) = acc.get("balance").filter(|v| !v.is_null()) {
        let rem = amount(bal).ok_or(InvalidResponse)?;
        let cur = currency_code(acc.get("currency").unwrap_or(&Value::Null), "USD");
        wallet_balances.push(json!({
            "id": "balance",
            "label": "钱包余额",
            "kind": "purchased",
            "unit": "currency",
            "currency": cur,
            "remaining": rem,
        }));
    } else if let Some(q) = acc.get("quota").filter(|v| !v.is_null()) {
        let rem = quota_units_to_usd(q)?;
        let mut bal = json!({
            "id": "quota",
            "label": "账户额度",
            "kind": "purchased",
            "unit": "currency",
            "currency": "USD",
            "remaining": rem,
        });
        if let Some(u) = acc.get("used_quota").filter(|v| !v.is_null()) {
            bal["used"] = json!(quota_units_to_usd(u)?);
        }
        wallet_balances.push(bal);
    }
    if !wallet_balances.is_empty() {
        pools.push(pool("wallet", "钱包余额", "account", vec![], wallet_balances));
    }
    let mut draft = Draft::new(
        pools,
        raw.get("subscriptions").and_then(Value::as_object).is_none(),
    );
    if let Some(status) = acc.get("status").and_then(Value::as_str) {
        draft.entitlement_state = match status.to_ascii_lowercase().as_str() {
            "active" => "active",
            "expired" => "expired",
            _ => "unknown",
        };
    }
    if let Some(subs_root) = raw.get("subscriptions").filter(|v| v.is_object()) {
        let sub_data = subs_root
            .get("data")
            .and_then(Value::as_object)
            .or_else(|| subs_root.as_object());
        if let Some(sub_data) = sub_data {
            if let Some(qs) = sub_data.get("quota_summary").and_then(Value::as_object) {
                let mut windows = Vec::new();
                for (key, label, duration) in [
                    ("daily", "每日订阅额度", Some(1440)),
                    ("weekly", "每周订阅额度", Some(10080)),
                    ("monthly", "每月订阅额度", None),
                ] {
                    let Some(row) = qs.get(key).and_then(Value::as_object) else {
                        continue;
                    };
                    let total = row.get("limit").and_then(amount);
                    let used = row.get("used").and_then(amount);
                    let rem = row.get("remaining").and_then(amount);
                    if total.is_none() && rem.is_none() {
                        continue;
                    }
                    let mut win = json!({
                        "id": key,
                        "label": label,
                        "unit": "tokens",
                        "durationMins": duration,
                        "resetsAt": Value::Null,
                    });
                    if let Some(t) = total {
                        win["total"] = json!(t);
                    }
                    if let Some(u) = used {
                        win["used"] = json!(u);
                    }
                    if let Some(r) = rem {
                        win["remaining"] = json!(r);
                    } else {
                        win["remainingMode"] = json!("total-minus-used");
                    }
                    windows.push(win);
                }
                if !windows.is_empty() {
                    draft
                        .pools
                        .push(pool("subscriptions", "订阅窗口", "account", windows, vec![]));
                }
            }
            if let Some(first) = sub_data
                .get("subscriptions")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
            {
                if let Some(name) = first["group_name"].as_str().filter(|s| !s.is_empty()) {
                    draft.plan = Some(json!(name));
                }
                if let Some(exp) = first.get("expires_at").and_then(parse_epoch_iso) {
                    draft.valid_until_iso = Some(exp);
                }
            }
        }
    }
    Ok(draft)
}

pub(super) fn devin_enterprise(raw: &Value) -> Parsed<'_> {
    let total_acus = amount(&raw["total_acus"]).ok_or(InvalidResponse)?;
    let mut balances = vec![json!({
        "id": "total-acus",
        "label": "企业累计 ACU 消耗",
        "kind": "unknown",
        "unit": "credits",
        "used": total_acus,
        "remainingMode": "reported-only",
    })];
    if let Some(by_date) = raw.get("consumption_by_date").and_then(Value::as_object) {
        if let Some((latest_day, val)) = by_date.iter().max_by(|a, b| a.0.cmp(b.0)) {
            if let Some(day_acus) = amount(val) {
                balances.push(json!({
                    "id": "latest-day-acus",
                    "label": format!("最近一天 ({latest_day})"),
                    "kind": "unknown",
                    "unit": "credits",
                    "used": day_acus,
                    "remainingMode": "reported-only",
                }));
            }
        }
    }
    if let Some(by_prod) = raw.get("acus_by_product").and_then(Value::as_object) {
        for (key, label) in [
            ("devin", "Devin 会话"),
            ("automation", "自动化任务"),
            ("terminal", "Terminal"),
            ("review", "Devin Review"),
        ] {
            if let Some(v) = by_prod.get(key).filter(|v| !v.is_null()) {
                if let Some(acus) = amount(v) {
                    if acus != "0" {
                        balances.push(json!({
                            "id": format!("product-{key}"),
                            "label": label,
                            "kind": "unknown",
                            "unit": "credits",
                            "used": acus,
                            "remainingMode": "reported-only",
                        }));
                    }
                }
            }
        }
    }
    Ok(Draft::new(
        vec![pool("devin-acus", "Devin 企业 ACU 消耗", "workspace", vec![], balances)],
        true,
    ))
}

fn expand_embedded_json(value: &Value, depth: usize) -> Value {
    if depth >= 6 {
        return value.clone();
    }
    match value {
        Value::String(s) => {
            let trimmed = s.trim();
            if (trimmed.starts_with('{') && trimmed.ends_with('}'))
                || (trimmed.starts_with('[') && trimmed.ends_with(']'))
            {
                if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
                    return expand_embedded_json(&parsed, depth + 1);
                }
            }
            value.clone()
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .take(64)
                .map(|v| expand_embedded_json(v, depth + 1))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), expand_embedded_json(v, depth + 1));
            }
            Value::Object(out)
        }
        _ => value.clone(),
    }
}

fn find_deep_key<'a>(node: &'a Value, keys: &[&str], depth: usize) -> Option<&'a Value> {
    if depth >= 8 {
        return None;
    }
    match node {
        Value::Array(items) => {
            for item in items {
                if let Some(found) = find_deep_key(item, keys, depth + 1) {
                    return Some(found);
                }
            }
            None
        }
        Value::Object(map) => {
            for k in keys {
                if let Some(v) = map.get(*k).filter(|v| !v.is_null()) {
                    return Some(v);
                }
            }
            for v in map.values() {
                if let Some(found) = find_deep_key(v, keys, depth + 1) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn find_deep_object_with_any<'a>(
    node: &'a Value,
    keys: &[&str],
    depth: usize,
) -> Option<&'a serde_json::Map<String, Value>> {
    if depth >= 8 {
        return None;
    }
    match node {
        Value::Array(items) => {
            for item in items {
                if let Some(found) = find_deep_object_with_any(item, keys, depth + 1) {
                    return Some(found);
                }
            }
            None
        }
        Value::Object(map) => {
            if keys
                .iter()
                .any(|k| map.get(*k).is_some_and(|v| !v.is_null()))
            {
                return Some(map);
            }
            for v in map.values() {
                if let Some(found) = find_deep_object_with_any(v, keys, depth + 1) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn non_neg_num(v: Option<&Value>) -> Option<f64> {
    let v = v?;
    if let Some(n) = v.as_f64() {
        return (n.is_finite() && n >= 0.0).then_some(n);
    }
    let s = v.as_str()?.trim().replace(',', "");
    let n = s.parse::<f64>().ok()?;
    (n.is_finite() && n >= 0.0).then_some(n)
}

pub(super) fn qwen_coding_plan(raw: &Value) -> Parsed<'_> {
    let expanded = expand_embedded_json(raw, 0);
    if !expanded.is_object() {
        return Err(InvalidResponse);
    }
    let code_num = find_deep_key(&expanded, &["statusCode", "status_code", "code"], 0).and_then(
        |v| {
            v.as_i64().or_else(|| {
                v.as_str()
                    .map(str::trim)
                    .and_then(|s| s.parse::<i64>().ok())
            })
        },
    );
    let msg_low = find_deep_key(
        &expanded,
        &["statusMessage", "status_msg", "message", "msg", "errorMsg"],
        0,
    )
    .and_then(Value::as_str)
    .unwrap_or("")
    .to_ascii_lowercase();
    if matches!(code_num, Some(401 | 403))
        || msg_low.contains("unauthorized")
        || msg_low.contains("api key")
        || msg_low.contains("not login")
        || msg_low.contains("login required")
        || msg_low.contains("console session")
    {
        return Err(AdapterError::AuthRequired);
    }
    if let Some(c) = code_num {
        if c != 0 && c != 200 {
            return Err(InvalidResponse);
        }
    }
    let instances: Vec<&Value> = find_deep_key(
        &expanded,
        &["codingPlanInstanceInfos", "coding_plan_instance_infos"],
        0,
    )
    .and_then(Value::as_array)
    .map(|arr| arr.iter().filter(|v| v.is_object()).collect())
    .unwrap_or_default();
    let mut selected = instances.first().copied();
    for inst in &instances {
        let st = inst
            .get("status")
            .or_else(|| inst.get("instanceStatus"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_uppercase();
        if st == "VALID"
            || st == "ACTIVE"
            || inst.get("isActive") == Some(&json!(true))
            || inst.get("active") == Some(&json!(true))
        {
            selected = Some(*inst);
            break;
        }
    }
    let quota_keys = [
        "per5HourTotalQuota",
        "perFiveHourTotalQuota",
        "perWeekTotalQuota",
        "perBillMonthTotalQuota",
        "perMonthTotalQuota",
    ];
    let quota_obj = selected
        .and_then(|s| find_deep_object_with_any(s, &quota_keys, 0))
        .or_else(|| find_deep_object_with_any(&expanded, &quota_keys, 0))
        .ok_or(InvalidResponse)?;
    let mut windows = Vec::new();
    let specs: [(&str, &str, &str, Option<i64>, &[&str], &[&str], &[&str]); 3] = [
        (
            "five-hour",
            "5 小时",
            "primary",
            Some(300),
            &["per5HourUsedQuota", "perFiveHourUsedQuota"],
            &["per5HourTotalQuota", "perFiveHourTotalQuota"],
            &["per5HourQuotaNextRefreshTime", "perFiveHourQuotaNextRefreshTime"],
        ),
        (
            "weekly",
            "每周",
            "secondary",
            Some(10080),
            &["perWeekUsedQuota"],
            &["perWeekTotalQuota"],
            &["perWeekQuotaNextRefreshTime"],
        ),
        (
            "monthly",
            "每月",
            "secondary",
            None,
            &["perBillMonthUsedQuota", "perMonthUsedQuota"],
            &["perBillMonthTotalQuota", "perMonthTotalQuota"],
            &["perBillMonthQuotaNextRefreshTime", "perMonthQuotaNextRefreshTime"],
        ),
    ];
    for (id, label, role, dur, used_keys, total_keys, reset_keys) in specs {
        let Some(total) = total_keys
            .iter()
            .find_map(|k| non_neg_num(quota_obj.get(*k)).filter(|&n| n > 0.0))
        else {
            continue;
        };
        let used = used_keys
            .iter()
            .find_map(|k| non_neg_num(quota_obj.get(*k)))
            .unwrap_or(0.0);
        let used_pct = ((used / total) * 100.0).clamp(0.0, 100.0);
        let resets_at = reset_keys
            .iter()
            .find_map(|k| quota_obj.get(*k).and_then(parse_epoch_iso))
            .map(Value::String)
            .unwrap_or(Value::Null);
        windows.push(json!({
            "id": id,
            "label": label,
            "role": role,
            "cadence": if dur == Some(300) { "rolling" } else { "calendar" },
            "durationMins": dur,
            "unit": "percent",
            "usedPercent": used_pct,
            "resetsAt": resets_at,
        }));
    }
    let mut draft = Draft::new(
        vec![pool("qwen-coding-plan", "百炼 Coding Plan", "account", windows, vec![])],
        false,
    );
    let plan_keys = [
        "planName",
        "plan_name",
        "packageName",
        "package_name",
        "instanceName",
        "instance_name",
    ];
    if let Some(plan) = selected
        .and_then(|s| find_deep_key(s, &plan_keys, 0))
        .or_else(|| find_deep_key(&expanded, &plan_keys, 0))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        draft.plan = Some(json!(plan));
    }
    if let Some(st) = selected
        .and_then(|s| s.get("status").or_else(|| s.get("instanceStatus")))
        .and_then(Value::as_str)
    {
        draft.entitlement_state = match st.to_ascii_uppercase().as_str() {
            "VALID" | "ACTIVE" => "active",
            "EXPIRED" | "INVALID" => "expired",
            _ => "unknown",
        };
    }
    Ok(draft)
}

pub(super) fn mistral_web(raw: &Value) -> Parsed<'_> {
    let mut pools = Vec::new();
    let vibe_entry = raw
        .get("vibe")
        .and_then(|v| v.as_array().and_then(|a| a.first()).or(Some(v)));
    let vibe_json = vibe_entry
        .and_then(|v| v.pointer("/result/data/json"))
        .and_then(Value::as_object);
    if let Some(vj) = vibe_json {
        if let Some(pct) = vj.get("usagePercentage").and_then(parse_percent_flex) {
            let resets_at = vj
                .get("resetAt")
                .and_then(parse_epoch_iso)
                .map(Value::String)
                .unwrap_or(Value::Null);
            pools.push(pool(
                "mistral-vibe",
                "Mistral Vibe 订阅",
                "account",
                vec![json!({
                    "id": "vibe-cycle",
                    "label": "Vibe 周期额度",
                    "role": "primary",
                    "cadence": "calendar",
                    "durationMins": Value::Null,
                    "unit": "percent",
                    "usedPercent": pct,
                    "resetsAt": resets_at,
                })],
                vec![],
            ));
        }
    }
    let parse_signed = |val: Option<&Value>| -> Option<f64> {
        let v = val?;
        if let Some(n) = v.as_f64() {
            return n.is_finite().then_some(n);
        }
        v.as_str()
            .and_then(|s| s.trim().replace(',', "").parse::<f64>().ok())
            .filter(|n| n.is_finite())
    };
    let cr = raw.get("credits").and_then(Value::as_object);
    if let Some(cr) = cr {
        if let Some(wallet) = parse_signed(cr.get("walletAmount")) {
            let notes = parse_signed(cr.get("creditNotesAmount")).unwrap_or(0.0);
            let ongoing = parse_signed(cr.get("ongoingUsageBalance")).unwrap_or(0.0);
            let avail = (wallet + notes - ongoing).max(0.0);
            if let Some(rem_str) = amount_str(&format!("{avail:.6}")) {
                let cur = currency_code(cr.get("currency").unwrap_or(&Value::Null), "EUR");
                let mut balances = vec![json!({
                    "id": "wallet",
                    "label": "钱包可用余额",
                    "kind": "purchased",
                    "unit": "currency",
                    "currency": cur,
                    "remaining": rem_str,
                })];
                if ongoing > 0.0 {
                    if let Some(used_str) = amount_str(&format!("{ongoing:.6}")) {
                        balances.push(json!({
                            "id": "ongoing",
                            "label": "当期进行中消费",
                            "kind": "unknown",
                            "unit": "currency",
                            "currency": cur,
                            "used": used_str,
                            "remainingMode": "reported-only",
                        }));
                    }
                }
                pools.push(pool("mistral-credits", "Mistral 钱包余额", "account", vec![], balances));
            }
        }
    }
    Ok(Draft::new(pools, vibe_json.is_none() || cr.is_none()))
}

pub(super) fn grok_cli(raw: &Value) -> Parsed<'_> {
    let billing = raw
        .get("billing")
        .filter(|v| v.is_object())
        .unwrap_or(raw);
    let settings = raw.get("settings").and_then(Value::as_object);
    let cfg = billing
        .get("config")
        .and_then(Value::as_object)
        .ok_or(InvalidResponse)?;
    let mut pools = Vec::new();
    let start_iso = cfg
        .get("currentPeriod")
        .and_then(|p| p.get("start"))
        .or_else(|| cfg.get("billingPeriodStart"))
        .and_then(parse_epoch_iso);
    let end_iso = cfg
        .get("currentPeriod")
        .and_then(|p| p.get("end"))
        .or_else(|| cfg.get("billingPeriodEnd"))
        .and_then(parse_epoch_iso);
    let duration_mins = match (start_iso.as_deref(), end_iso.as_deref()) {
        (Some(s), Some(e)) => {
            let sd = chrono::DateTime::parse_from_rfc3339(s).ok();
            let ed = chrono::DateTime::parse_from_rfc3339(e).ok();
            match (sd, ed) {
                (Some(sd), Some(ed)) => {
                    let mins = (ed.timestamp() - sd.timestamp()) / 60;
                    (mins > 0 && mins <= 525_600).then_some(mins)
                }
                _ => None,
            }
        }
        _ => None,
    };
    let pct = cfg
        .get("creditUsagePercent")
        .and_then(parse_percent_flex)
        .or_else(|| {
            let cap = non_neg_num(cfg.get("onDemandCap").and_then(|v| v.get("val")))?;
            let used = non_neg_num(cfg.get("onDemandUsed").and_then(|v| v.get("val")))?;
            (cap > 0.0).then(|| ((used / cap) * 100.0).clamp(0.0, 100.0))
        });
    if let Some(pct) = pct {
        pools.push(pool(
            "grok-period",
            "Grok 订阅周期额度",
            "account",
            vec![json!({
                "id": "credits-period",
                "label": "周期额度",
                "role": "primary",
                "cadence": "calendar",
                "durationMins": duration_mins,
                "unit": "percent",
                "usedPercent": pct,
                "resetsAt": end_iso.map(Value::String).unwrap_or(Value::Null),
            })],
            vec![],
        ));
    }
    if let Some(pre) = cfg.get("prepaidBalance").and_then(Value::as_object) {
        let usd = match pre.get("val") {
            None => Some("0".to_owned()),
            Some(v) => scaled(v, 2).ok(),
        };
        if let Some(usd) = usd {
            pools.push(pool(
                "grok-prepaid",
                "Grok 预付余额",
                "account",
                vec![],
                vec![json!({
                    "id": "prepaid",
                    "label": "预付余额",
                    "kind": "purchased",
                    "unit": "currency",
                    "currency": "USD",
                    "remaining": usd,
                })],
            ));
        }
    }
    let mut draft = Draft::new(pools, false);
    if let Some(tier) = cfg
        .get("subscriptionTier")
        .or_else(|| billing.get("subscriptionTier"))
        .or_else(|| settings.and_then(|s| s.get("subscriptionTier")))
        .or_else(|| settings.and_then(|s| s.get("plan")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        draft.plan = Some(json!(tier));
    }
    Ok(draft)
}

pub(super) fn commandcode_billing(raw: &Value) -> Parsed<'_> {
    let root = raw
        .get("credits")
        .filter(|v| v.get("credits").is_some_and(Value::is_object))
        .unwrap_or(raw);
    let cr = root
        .get("credits")
        .and_then(Value::as_object)
        .ok_or(InvalidResponse)?;
    let wl = root
        .get("windowLimits")
        .and_then(Value::as_object)
        .or_else(|| cr.get("windowLimits").and_then(Value::as_object));
    let mut windows = Vec::new();
    if let Some(wl) = wl {
        for (k, id, label, role, dur) in [
            ("fiveHour", "five-hour", "5 小时", "primary", 300i64),
            ("weekly", "weekly", "每周", "secondary", 10080i64),
        ] {
            let Some(w) = wl.get(k).and_then(Value::as_object) else {
                continue;
            };
            let Some(cap) = non_neg_num(w.get("cap")).filter(|&n| n > 0.0) else {
                continue;
            };
            let used = non_neg_num(w.get("used")).unwrap_or(0.0);
            let resets_at = w
                .get("resetAt")
                .and_then(parse_epoch_iso)
                .map(Value::String)
                .unwrap_or(Value::Null);
            windows.push(json!({
                "id": id,
                "label": label,
                "role": role,
                "cadence": "rolling",
                "durationMins": dur,
                "unit": "percent",
                "usedPercent": ((used / cap) * 100.0).clamp(0.0, 100.0),
                "resetsAt": resets_at,
            }));
        }
    }
    let mut balances = Vec::new();
    if let Some(rem) = cr.get("monthlyCredits").and_then(amount) {
        let mut bal = json!({
            "id": "monthly",
            "label": "月度剩余积分",
            "kind": "subscription",
            "unit": "currency",
            "currency": "USD",
            "remaining": rem,
        });
        if let Some(total) = cr.get("monthlyCreditsGranted").and_then(amount) {
            bal["total"] = json!(total);
        }
        balances.push(bal);
    }
    if let Some(pur) = cr.get("purchasedCredits").and_then(amount) {
        if pur != "0" {
            balances.push(json!({
                "id": "purchased",
                "label": "加购积分余额",
                "kind": "purchased",
                "unit": "currency",
                "currency": "USD",
                "remaining": pur,
            }));
        }
    }
    let mut pools = Vec::new();
    if !windows.is_empty() || !balances.is_empty() {
        pools.push(pool("commandcode-credits", "Command Code 额度", "account", windows, balances));
    }
    let subs_obj = raw.get("subscriptions").and_then(Value::as_object);
    let mut draft = Draft::new(pools, subs_obj.is_none());
    if let Some(sub) = subs_obj
        .filter(|s| s.get("success") == Some(&json!(true)))
        .and_then(|s| s.get("data"))
        .and_then(Value::as_object)
    {
        if let Some(plan) = sub
            .get("planId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            draft.plan = Some(json!(plan));
        }
        if let Some(st) = sub.get("status").and_then(Value::as_str) {
            draft.entitlement_state = match st.to_ascii_lowercase().as_str() {
                "active" | "trialing" => "active",
                "canceled" | "expired" => "expired",
                _ => "unknown",
            };
        }
        if let Some(exp) = sub.get("currentPeriodEnd").and_then(parse_epoch_iso) {
            draft.valid_until_iso = Some(exp);
        }
    }
    Ok(draft)
}

fn amp_re_ansi() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").expect("valid amp ansi regex"))
}
fn amp_re_tier() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?im)^\s*Amp\s+([^\r\n]+?)\s+Tier:\s*agent\s+usage\s+\$?([0-9][0-9,]*(?:\.[0-9]+)?)\s+of\s+\$?([0-9][0-9,]*(?:\.[0-9]+)?)\s+remaining([^\r\n]*)")
            .expect("valid amp tier regex")
    })
}
fn amp_re_period() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\bperiod\s+\d{4}-\d{2}-\d{2}\s+to\s+(\d{4}-\d{2}-\d{2})\b")
            .expect("valid amp period regex")
    })
}
fn amp_re_orb() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\borb\s+usage\s+([0-9][0-9,]*(?:\.[0-9]+)?)h\s+of\s+([0-9][0-9,]*(?:\.[0-9]+)?)h\b")
            .expect("valid amp orb regex")
    })
}
fn amp_re_sub() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?im)^\s*(?:Subscription\s+(.+?)|Amp\s+(.+?)\s+Subscription):\s*([0-9][0-9,]*(?:\.[0-9]+)?)\s*%\s+other\s+usage\s+and\s+([0-9][0-9,]*(?:\.[0-9]+)?)\s*%\s+orb\s+usage\s+remaining")
            .expect("valid amp sub regex")
    })
}
fn amp_re_free_usd() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?im)^\s*Amp Free:\s*\$?([0-9][0-9,]*(?:\.[0-9]+)?)\s*/\s*\$?([0-9][0-9,]*(?:\.[0-9]+)?)\s+remaining")
            .expect("valid amp free usd regex")
    })
}
fn amp_re_free_pct() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?im)^\s*Amp Free:\s*([0-9][0-9,]*(?:\.[0-9]+)?)\s*%\s+remaining")
            .expect("valid amp free pct regex")
    })
}
fn amp_re_ind() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?im)^\s*Individual credits:\s*\$?([0-9][0-9,]*(?:\.[0-9]+)?)\s+remaining")
            .expect("valid amp ind regex")
    })
}
fn amp_re_ws() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?im)^\s*Workspace\s+(.+?):\s*\$?([0-9][0-9,]*(?:\.[0-9]+)?)\s+remaining")
            .expect("valid amp ws regex")
    })
}

fn parse_amp_num(raw: &str) -> Option<f64> {
    let n = raw.replace(',', "").parse::<f64>().ok()?;
    (n.is_finite() && n >= 0.0).then_some(n)
}

pub(super) fn amp_api(raw: &Value) -> Parsed<'_> {
    if raw.get("ok") == Some(&json!(false)) {
        if raw.pointer("/error/code").and_then(Value::as_str) == Some("auth-required") {
            return Err(AdapterError::AuthRequired);
        }
        return Err(InvalidResponse);
    }
    let raw_text = raw
        .pointer("/result/displayText")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(InvalidResponse)?;
    let stripped = amp_re_ansi().replace_all(raw_text, "");
    let text = stripped.replace("**", "");
    let mut pools = Vec::new();
    let mut balances = Vec::new();
    let mut plan: Option<String> = None;

    if let Some(caps) = amp_re_tier().captures(&text) {
        let p = caps[1].trim().to_owned();
        let rem = parse_amp_num(&caps[2]);
        let lim = parse_amp_num(&caps[3]);
        let rest = caps.get(4).map_or("", |m| m.as_str());
        let mut windows = Vec::new();
        if let (Some(rem), Some(lim)) = (rem, lim) {
            if lim > 0.0 {
                let resets_at = amp_re_period()
                    .captures(rest)
                    .and_then(|pc| parse_epoch_iso(&Value::String(format!("{}T00:00:00Z", &pc[1]))))
                    .map(Value::String)
                    .unwrap_or(Value::Null);
                windows.push(json!({
                    "id": "agent",
                    "label": "Agent 额度",
                    "role": "primary",
                    "cadence": "calendar",
                    "durationMins": Value::Null,
                    "unit": "percent",
                    "usedPercent": (((lim - rem) / lim) * 100.0).clamp(0.0, 100.0),
                    "resetsAt": resets_at,
                }));
                if let Some(oc) = amp_re_orb().captures(rest) {
                    if let (Some(o_rem), Some(o_lim)) = (parse_amp_num(&oc[1]), parse_amp_num(&oc[2])) {
                        if o_lim > 0.0 {
                            windows.push(json!({
                                "id": "orb",
                                "label": "Orb 小时",
                                "role": "secondary",
                                "cadence": "calendar",
                                "durationMins": Value::Null,
                                "unit": "percent",
                                "usedPercent": (((o_lim - o_rem) / o_lim) * 100.0).clamp(0.0, 100.0),
                                "resetsAt": resets_at,
                            }));
                        }
                    }
                }
            }
        }
        if !windows.is_empty() {
            pools.push(pool("amp-subscription", &format!("Amp {p} 订阅"), "account", windows, vec![]));
        }
        plan = Some(p);
    } else if let Some(caps) = amp_re_sub().captures(&text) {
        let p = caps
            .get(1)
            .or_else(|| caps.get(2))
            .map(|m| m.as_str().trim().to_owned())
            .unwrap_or_default();
        let mut windows = Vec::new();
        if let Some(o_rem) = parse_amp_num(&caps[3]) {
            windows.push(json!({
                "id": "other",
                "label": "订阅额度",
                "role": "primary",
                "unit": "percent",
                "usedPercent": (100.0 - o_rem).clamp(0.0, 100.0),
                "resetsAt": Value::Null,
            }));
        }
        if let Some(orb_rem) = parse_amp_num(&caps[4]) {
            windows.push(json!({
                "id": "orb",
                "label": "Orb 额度",
                "role": "secondary",
                "unit": "percent",
                "usedPercent": (100.0 - orb_rem).clamp(0.0, 100.0),
                "resetsAt": Value::Null,
            }));
        }
        if !windows.is_empty() {
            pools.push(pool("amp-subscription", &format!("Amp {p} 订阅"), "account", windows, vec![]));
        }
        if !p.is_empty() {
            plan = Some(p);
        }
    }

    if let Some(caps) = amp_re_free_usd().captures(&text) {
        if let (Some(rem), Some(q)) = (parse_amp_num(&caps[1]), parse_amp_num(&caps[2])) {
            if q > 0.0 {
                let role = if pools.is_empty() { "primary" } else { "secondary" };
                pools.push(pool(
                    "amp-free",
                    "Amp Free",
                    "account",
                    vec![json!({
                        "id": "free",
                        "label": "Amp Free",
                        "role": role,
                        "cadence": "rolling",
                        "durationMins": 1440,
                        "unit": "percent",
                        "usedPercent": (((q - rem) / q) * 100.0).clamp(0.0, 100.0),
                        "resetsAt": Value::Null,
                    })],
                    vec![],
                ));
            }
        }
    } else if let Some(caps) = amp_re_free_pct().captures(&text) {
        if let Some(rem) = parse_amp_num(&caps[1]) {
            let role = if pools.is_empty() { "primary" } else { "secondary" };
            pools.push(pool(
                "amp-free",
                "Amp Free",
                "account",
                vec![json!({
                    "id": "free",
                    "label": "Amp Free",
                    "role": role,
                    "cadence": "rolling",
                    "durationMins": 1440,
                    "unit": "percent",
                    "usedPercent": (100.0 - rem).clamp(0.0, 100.0),
                    "resetsAt": Value::Null,
                })],
                vec![],
            ));
        }
    }

    if let Some(caps) = amp_re_ind().captures(&text) {
        if let Some(val) = amount_str(&caps[1].replace(',', "")) {
            balances.push(json!({
                "id": "individual",
                "label": "个人 Credits",
                "kind": "purchased",
                "unit": "currency",
                "currency": "USD",
                "remaining": val,
            }));
        }
    }
    for (idx, caps) in amp_re_ws().captures_iter(&text).take(16).enumerate() {
        if let Some(val) = amount_str(&caps[2].replace(',', "")) {
            let name: String = caps[1].trim().chars().take(40).collect();
            balances.push(json!({
                "id": format!("ws-{idx}"),
                "label": format!("工作区 · {name}"),
                "kind": "purchased",
                "unit": "currency",
                "currency": "USD",
                "remaining": val,
            }));
        }
    }
    if !balances.is_empty() {
        pools.push(pool("amp-credits", "Amp Credits 余额", "account", vec![], balances));
    }
    let mut draft = Draft::new(pools, false);
    if let Some(p) = plan {
        draft.plan = Some(json!(p));
    }
    Ok(draft)
}

pub(super) fn muse_oauth(raw: &Value) -> Parsed<'_> {
    // Security: strictly project subscription usage fields only; never read or expose any model API key.
    let mut windows = Vec::new();
    if let Some(usage) = raw.get("subs_usage").and_then(Value::as_object) {
        for (k, id, label, role, dur) in [
            ("window", "five-hour", "5 小时", "primary", 300i64),
            ("weekly", "weekly", "每周", "secondary", 10080i64),
        ] {
            let Some(w) = usage.get(k).and_then(Value::as_object) else {
                continue;
            };
            let Some(pct) = w.get("used_percent").and_then(parse_percent_flex) else {
                continue;
            };
            let resets_at = w
                .get("resets_at")
                .and_then(parse_epoch_iso)
                .map(Value::String)
                .unwrap_or(Value::Null);
            windows.push(json!({
                "id": id,
                "label": label,
                "role": role,
                "cadence": "rolling",
                "durationMins": dur,
                "unit": "percent",
                "usedPercent": pct,
                "resetsAt": resets_at,
            }));
        }
    }
    let pools = if windows.is_empty() {
        vec![]
    } else {
        vec![pool("muse-sub", "Muse Code 订阅额度", "account", windows, vec![])]
    };
    let mut draft = Draft::new(pools, false);
    draft.entitlement_state = match raw.get("is_subs_active").and_then(Value::as_bool) {
        Some(true) => "active",
        Some(false) => "expired",
        None => "unknown",
    };
    if let Some(plan) = raw
        .get("subs_tier_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        draft.plan = Some(json!(plan));
    }
    Ok(draft)
}

pub(super) fn aicodemirror_web(raw: &Value) -> Parsed<'_> {
    let cr_root = raw.get("credits").filter(|v| v.is_object()).unwrap_or(raw);
    let prof_root = raw.get("profile").filter(|v| v.is_object());
    if let Some(err) = cr_root.get("error").and_then(Value::as_str) {
        let low = err.to_ascii_lowercase();
        if low.contains("unauth") || low.contains("forbidden") || low.contains("login") {
            return Err(AdapterError::AuthRequired);
        }
    }
    let cr = cr_root
        .get("data")
        .and_then(Value::as_object)
        .or_else(|| cr_root.as_object())
        .ok_or(InvalidResponse)?;
    let prof = prof_root
        .and_then(|p| p.get("data").and_then(Value::as_object).or_else(|| p.as_object()));
    let mut balances = Vec::new();
    let mut windows = Vec::new();

    let rem_raw = [
        "remainingCredits",
        "remaining_credits",
        "credits",
        "availableCredits",
        "available_credits",
        "balance",
    ]
    .into_iter()
    .find_map(|k| cr.get(k).filter(|v| !v.is_null()));
    if let Some(rem_v) = rem_raw {
        let rem = amount(rem_v).ok_or(InvalidResponse)?;
        let total = ["totalCredits", "total_credits", "monthlyCredits", "monthly_credits"]
            .into_iter()
            .find_map(|k| cr.get(k).and_then(amount));
        let used = ["usedCredits", "used_credits"]
            .into_iter()
            .find_map(|k| cr.get(k).and_then(amount));
        let mut bal = json!({
            "id": "credits",
            "label": "剩余积分",
            "kind": "purchased",
            "unit": "credits",
            "remaining": rem,
        });
        if let Some(t) = total {
            bal["total"] = json!(t);
        }
        if let Some(u) = used {
            bal["used"] = json!(u);
        }
        balances.push(bal);
    }
    for (keys, id, label, kind) in [
        (&["paygoCredits", "paygo_credits"][..], "paygo", "按量积分（PAYGO）", "purchased"),
        (
            &["subscriptionCredits", "subscription_credits", "planCredits", "plan_credits"][..],
            "subscription",
            "套餐积分",
            "subscription",
        ),
    ] {
        if let Some(v) = keys.iter().find_map(|k| cr.get(*k).filter(|v| !v.is_null())) {
            if let Some(rem) = amount(v) {
                if rem != "0" {
                    balances.push(json!({
                        "id": id,
                        "label": label,
                        "kind": kind,
                        "unit": "credits",
                        "remaining": rem,
                    }));
                }
            }
        }
    }
    for (used_k, lim_k, reset_k, id, label, role, dur) in [
        ("dailyUsed", "dailyLimit", "dailyResetAt", "daily", "每日额度", "primary", 1440i64),
        ("weeklyUsed", "weeklyLimit", "weeklyResetAt", "weekly", "每周额度", "secondary", 10080i64),
    ] {
        if let Some(lim) = non_neg_num(cr.get(lim_k)).filter(|&n| n > 0.0) {
            let used = non_neg_num(cr.get(used_k)).unwrap_or(0.0);
            let resets_at = cr
                .get(reset_k)
                .and_then(parse_epoch_iso)
                .map(Value::String)
                .unwrap_or(Value::Null);
            windows.push(json!({
                "id": id,
                "label": label,
                "role": role,
                "cadence": "calendar",
                "durationMins": dur,
                "unit": "percent",
                "usedPercent": ((used / lim) * 100.0).clamp(0.0, 100.0),
                "resetsAt": resets_at,
            }));
        }
    }
    let mut pools = Vec::new();
    if !windows.is_empty() || !balances.is_empty() {
        pools.push(pool(
            "aicodemirror-credits",
            "AICodeMirror 积分额度",
            "account",
            windows,
            balances,
        ));
    }
    let mut draft = Draft::new(pools, prof.is_none());
    let plan = ["plan", "planName", "plan_name", "tier", "subscriptionTier"]
        .into_iter()
        .find_map(|k| cr.get(k).and_then(Value::as_str))
        .or_else(|| {
            prof.and_then(|p| {
                ["plan", "planName", "tier"]
                    .into_iter()
                    .find_map(|k| p.get(k).and_then(Value::as_str))
                    .or_else(|| p.get("subscription").and_then(|s| s.get("plan")).and_then(Value::as_str))
            })
        })
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(p) = plan {
        draft.plan = Some(json!(p));
    }
    let exp = ["expiresAt", "expires_at", "subscriptionExpiresAt"]
        .into_iter()
        .find_map(|k| cr.get(k).and_then(parse_epoch_iso))
        .or_else(|| {
            prof.and_then(|p| {
                ["expiresAt", "expires_at"]
                    .into_iter()
                    .find_map(|k| p.get(k).and_then(parse_epoch_iso))
                    .or_else(|| p.get("subscription").and_then(|s| s.get("expiresAt")).and_then(parse_epoch_iso))
            })
        });
    if let Some(e) = exp {
        draft.valid_until_iso = Some(e);
    }
    if let Some(st) = cr
        .get("status")
        .or_else(|| prof.and_then(|p| p.get("status")))
        .or_else(|| prof.and_then(|p| p.get("subscription").and_then(|s| s.get("status"))))
        .and_then(Value::as_str)
    {
        draft.entitlement_state = match st.to_ascii_lowercase().as_str() {
            "active" | "valid" => "active",
            "expired" => "expired",
            _ => "unknown",
        };
    }
    Ok(draft)
}
