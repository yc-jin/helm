use super::{
    list, pool, scaled, scaled_amount, AdapterError, Draft, InvalidResponse, Parsed,
};
use crate::resource_contract::{amount, instant, javascript_iso};
use serde_json::{json, Value};
use std::collections::BTreeMap;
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
