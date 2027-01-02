// Local usage parsers for batch-2 coding agents: Droid, Mistral Vibe, Grok Build,
// Command Code, Amp, and Muse Code. Pure field projection only; no IO or network.
use crate::js_json::stringify;
use crate::normalize::{normalize, number, timestamp};
use crate::parsed::{object, Parsed};
use crate::pathx;
use crate::sessions::{self, observe};
use crate::usage_snapshot::select_usage_snapshot;
use indexmap::IndexMap;
use serde_json::{json, Map, Value};

fn valid_id(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::String(text))
            if !text.is_empty()
                && text.encode_utf16().count() <= 512
                && !text.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}') =>
        {
            Some(text.clone())
        }
        _ => None,
    }
}

fn stem_of(file: &str) -> String {
    let base = pathx::basename(file);
    let lower = base.to_ascii_lowercase();
    for suffix in [".jsonl", ".ndjson", ".json"] {
        if lower.ends_with(suffix) {
            return base[..base.len() - suffix.len()].to_owned();
        }
    }
    base
}

fn parent_name(file: &str) -> Option<String> {
    let dir = pathx::dirname(file);
    let name = pathx::basename(&dir);
    (!name.is_empty() && name != "." && name != "/").then_some(name)
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_owned())
}

fn extract_usage(row: &Value) -> Option<&Value> {
    row.get("message")
        .and_then(|m| m.get("usage").or_else(|| m.get("tokenUsage")))
        .filter(|v| object(Some(v)))
        .or_else(|| {
            row.get("usage")
                .or_else(|| row.get("tokenUsage"))
                .or_else(|| row.get("token_usage"))
                .or_else(|| row.get("data").and_then(|d| d.get("usage").or_else(|| d.get("token_usage"))))
                .filter(|v| object(Some(v)))
        })
}

fn project_usage(u: &Value) -> (Value, &'static str) {
    let has_anthropic_cache = u.get("cache_read_input_tokens").is_some()
        || u.get("cache_creation_input_tokens").is_some()
        || u.get("cacheReadInputTokens").is_some()
        || u.get("cacheCreationInputTokens").is_some();
    let input = u
        .get("input_tokens")
        .or_else(|| u.get("inputTokens"))
        .or_else(|| u.get("prompt_tokens"))
        .or_else(|| u.get("promptTokens"))
        .or_else(|| u.get("input"));
    let output = u
        .get("output_tokens")
        .or_else(|| u.get("outputTokens"))
        .or_else(|| u.get("completion_tokens"))
        .or_else(|| u.get("completionTokens"))
        .or_else(|| u.get("output"));
    let cache_read = u
        .get("cache_read_input_tokens")
        .or_else(|| u.get("cacheReadInputTokens"))
        .or_else(|| u.get("cached_tokens"))
        .or_else(|| u.get("prompt_tokens_details").and_then(|d| d.get("cached_tokens")));
    let cache_write = u
        .get("cache_creation_input_tokens")
        .or_else(|| u.get("cacheCreationInputTokens"));
    let reasoning = u
        .get("reasoning_tokens")
        .or_else(|| u.get("reasoningTokens"))
        .or_else(|| u.get("completion_tokens_details").and_then(|d| d.get("reasoning_tokens")));
    let total = u
        .get("total_tokens")
        .or_else(|| u.get("totalTokens"))
        .or_else(|| u.get("total"));
    let semantics = if has_anthropic_cache { "exclusive" } else { "inclusive" };
    (
        json!({
            "input": input,
            "output": output,
            "cacheReadTokens": cache_read,
            "cacheWriteTokens": cache_write,
            "reasoning": reasoning,
            "totalTokens": total,
        }),
        semantics,
    )
}

fn push_session_meta(
    seen: &mut Map<String, Value>,
    agent: &str,
    session_id: &str,
    cwd: Option<&Value>,
    title: Option<&Value>,
    at: Option<&str>,
    salt: &str,
) {
    if let Some(mut meta) = observe(agent, Some(&json!(session_id)), cwd, salt, title) {
        if let Some(ts) = at {
            if let Some(obj) = meta.as_object_mut() {
                obj.insert("at".into(), json!(ts));
            }
        }
        sessions::merge(seen, &[meta]);
    }
}

/// Shared JSONL assistant-turn usage parser with streaming message-ID deduplication.
/// Used by Factory Droid, Command Code, and Muse Code.
fn parse_jsonl_turns(
    agent: &str,
    objects: &[Value],
    salt: &str,
    file: &str,
    fallback_override: Option<&str>,
) -> Parsed {
    let mut parsed = Parsed::new();
    let fallback_session = fallback_override
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| stem_of(file));
    let mut file_session: Option<String> = None;
    let mut file_cwd: Option<Value> = None;
    let mut file_title: Option<Value> = None;
    let mut latest_at: Option<String> = None;
    let mut by_key: IndexMap<String, Vec<Value>> = IndexMap::new();

    for (idx, row) in objects.iter().enumerate() {
        if !row.is_object() {
            continue;
        }
        if let Some(sid) = valid_id(row.get("sessionId").or_else(|| row.get("session_id"))) {
            file_session.get_or_insert(sid);
        }
        if file_cwd.is_none() {
            if let Some(cwd) = row.get("cwd").filter(|v| v.as_str().is_some_and(|s| !s.is_empty())) {
                file_cwd = Some(cwd.clone());
            }
        }
        if file_title.is_none() {
            let t = if row.get("type").and_then(Value::as_str) == Some("summary") {
                row.get("summary").or_else(|| row.get("title"))
            } else {
                row.get("title")
            };
            if let Some(title) = t.filter(|v| v.as_str().is_some_and(|s| !s.trim().is_empty())) {
                file_title = Some(title.clone());
            }
        }
        let ts = timestamp(
            row.get("timestamp")
                .or_else(|| row.get("createdAt"))
                .or_else(|| row.get("created_at")),
        );
        if let Some(ref t) = ts {
            latest_at = Some(t.clone());
        }
        let Some(u) = extract_usage(row) else {
            continue;
        };
        let is_assistant = matches!(
            row.get("type").and_then(Value::as_str),
            Some("assistant" | "result" | "turn_completed" | "completion_succeeded")
        ) || row.get("role").and_then(Value::as_str) == Some("assistant")
            || row
                .get("message")
                .and_then(|m| m.get("role"))
                .and_then(Value::as_str)
                == Some("assistant");
        if !is_assistant {
            continue;
        }
        let session = valid_id(row.get("sessionId").or_else(|| row.get("session_id")))
            .or_else(|| file_session.clone())
            .unwrap_or_else(|| fallback_session.clone());
        let Some(time) = ts else {
            parsed.warn("SOURCE_ROW_INVALID");
            continue;
        };
        let msg_id = valid_id(
            row.get("message")
                .and_then(|m| m.get("id"))
                .or_else(|| row.get("requestId"))
                .or_else(|| row.get("uuid"))
                .or_else(|| row.get("id")),
        );
        let dedup_key = msg_id
            .clone()
            .unwrap_or_else(|| format!("{session}:{idx}"));
        let model = row
            .get("message")
            .and_then(|m| m.get("model"))
            .or_else(|| row.get("model"));
        let (usage_val, semantics) = project_usage(u);
        let info = json!({
            "id": stringify(&json!([session, dedup_key])),
            "session": session,
            "model": model,
            "provider": row.get("provider"),
            "time": time,
            "entry": "cli",
        });
        if let Some(mut record) = normalize(agent, &usage_val, &info, salt, semantics) {
            if usage_val
                .as_object()
                .is_some_and(|m| m.values().any(|v| !v.is_null() && number(Some(v)).is_none()))
            {
                record["quality"] = json!("partial");
                parsed.warn("SOURCE_ROW_INVALID");
            }
            by_key.entry(dedup_key).or_default().push(record);
        } else {
            parsed.warn("SOURCE_ROW_INVALID");
        }
    }

    for (_, group) in by_key {
        let mut best: Option<Value> = None;
        for item in &group {
            let selected = select_usage_snapshot(best.as_ref(), item);
            if let Some(issue) = selected.issue {
                parsed.warn(issue);
            }
            best = Some(selected.record);
        }
        if let Some(rec) = best {
            parsed.records.push(rec);
        }
    }

    let mut seen = Map::new();
    let sid = file_session.unwrap_or(fallback_session);
    if !sid.is_empty() && (!parsed.records.is_empty() || latest_at.is_some()) {
        push_session_meta(
            &mut seen,
            agent,
            &sid,
            file_cwd.as_ref(),
            file_title.as_ref(),
            latest_at.as_deref(),
            salt,
        );
    }
    parsed.sessions = seen.into_values().collect();
    parsed
}

pub fn droid(objects: &[Value], salt: &str, file: &str) -> Parsed {
    parse_jsonl_turns("droid", objects, salt, file, None)
}

pub fn commandcode(objects: &[Value], salt: &str, file: &str) -> Parsed {
    parse_jsonl_turns("commandcode", objects, salt, file, None)
}

pub fn muse(objects: &[Value], salt: &str, file: &str) -> Parsed {
    parse_jsonl_turns("muse", objects, salt, file, None)
}

pub fn grok(objects: &[Value], salt: &str, file: &str) -> Parsed {
    let mut parsed = Parsed::new();
    let session_dir = parent_name(file).unwrap_or_else(|| stem_of(file));
    let grandparent = parent_name(&pathx::dirname(file));
    let decoded_cwd = grandparent
        .filter(|g| g != "sessions")
        .map(|g| percent_decode(&g))
        .filter(|s| s.contains('/') || s.contains('\\') || s.contains(':'));
    let mut file_cwd = decoded_cwd.map(Value::String);
    let mut latest_at: Option<String> = None;
    let mut by_key: IndexMap<String, Vec<Value>> = IndexMap::new();

    for (idx, row) in objects.iter().enumerate() {
        if !row.is_object() {
            continue;
        }
        if file_cwd.is_none() {
            if let Some(cwd) = row.get("cwd").filter(|v| v.as_str().is_some_and(|s| !s.is_empty())) {
                file_cwd = Some(cwd.clone());
            }
        }
        let ts = timestamp(
            row.get("timestamp")
                .or_else(|| row.get("ts"))
                .or_else(|| row.get("created_at")),
        );
        if let Some(ref t) = ts {
            latest_at = Some(t.clone());
        }
        let Some(u) = extract_usage(row) else {
            continue;
        };
        let Some(time) = ts else {
            parsed.warn("SOURCE_ROW_INVALID");
            continue;
        };
        let turn_id = valid_id(
            row.get("turn_id")
                .or_else(|| row.get("message_id"))
                .or_else(|| row.get("id")),
        )
        .unwrap_or_else(|| format!("{session_dir}:{idx}"));
        let model = row
            .get("model")
            .or_else(|| row.get("data").and_then(|d| d.get("model")));
        let (usage_val, semantics) = project_usage(u);
        let info = json!({
            "id": stringify(&json!([session_dir, turn_id])),
            "session": session_dir,
            "model": model,
            "provider": "xai",
            "time": time,
            "entry": "cli",
        });
        if let Some(record) = normalize("grok", &usage_val, &info, salt, semantics) {
            by_key.entry(turn_id).or_default().push(record);
        } else {
            parsed.warn("SOURCE_ROW_INVALID");
        }
    }
    for (_, group) in by_key {
        let mut best: Option<Value> = None;
        for item in &group {
            let selected = select_usage_snapshot(best.as_ref(), item);
            if let Some(issue) = selected.issue {
                parsed.warn(issue);
            }
            best = Some(selected.record);
        }
        if let Some(rec) = best {
            parsed.records.push(rec);
        }
    }
    let mut seen = Map::new();
    if !session_dir.is_empty() && (!parsed.records.is_empty() || latest_at.is_some()) {
        push_session_meta(
            &mut seen,
            "grok",
            &session_dir,
            file_cwd.as_ref(),
            None,
            latest_at.as_deref(),
            salt,
        );
    }
    parsed.sessions = seen.into_values().collect();
    parsed
}

struct MistralMetaInfo {
    session_id: Option<String>,
    has_aggregate_stats: bool,
}

fn mistral_meta_info(session_dir_path: &str) -> Option<MistralMetaInfo> {
    let meta_path = std::path::Path::new(session_dir_path).join("meta.json");
    if crate::fs_safe::check_ancestors_no_reparse(&meta_path).is_err() {
        return None;
    }
    let meta = std::fs::symlink_metadata(&meta_path).ok()?;
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > 1024 * 1024 {
        return None;
    }
    let bytes = crate::policy::read_bytes(
        &meta_path.to_string_lossy(),
        &mut crate::policy::Audit::new(),
    )
    .ok()?;
    let doc: Value = serde_json::from_slice(&bytes).ok()?;
    if !doc.is_object() {
        return None;
    }
    let session_id = valid_id(doc.get("session_id"));
    let time = timestamp(
        doc.get("end_time")
            .or_else(|| doc.get("start_time"))
            .or_else(|| doc.get("updated_at")),
    );
    let has_aggregate_stats = doc
        .get("stats")
        .filter(|v| v.is_object())
        .is_some_and(|stats| {
            time.is_some()
                && (number(stats.get("session_prompt_tokens")).unwrap_or(0) > 0
                    || number(stats.get("session_completion_tokens")).unwrap_or(0) > 0)
        });
    Some(MistralMetaInfo {
        session_id,
        has_aggregate_stats,
    })
}

pub fn mistral(objects: &[Value], salt: &str, file: &str) -> Parsed {
    let base = pathx::basename(file);
    let parent_dir = pathx::dirname(file);
    let p = parent_name(file).unwrap_or_default();
    let session_dir_path = if p.eq_ignore_ascii_case("journal") {
        pathx::dirname(&parent_dir)
    } else {
        parent_dir
    };
    let session_dir = {
        let name = pathx::basename(&session_dir_path);
        if name.is_empty() || name == "." || name == "/" || name == "\\" {
            stem_of(file)
        } else {
            name
        }
    };
    if base.eq_ignore_ascii_case("meta.json") {
        let mut parsed = Parsed::new();
        let Some(meta) = objects.first().filter(|v| v.is_object()) else {
            return parsed;
        };
        let sid = valid_id(meta.get("session_id")).unwrap_or(session_dir);
        let cwd = meta
            .get("environment")
            .and_then(|e| e.get("working_directory"))
            .or_else(|| meta.get("cwd"));
        let model = meta
            .get("config")
            .and_then(|c| c.get("active_model"))
            .or_else(|| meta.get("model"));
        let time = timestamp(
            meta.get("end_time")
                .or_else(|| meta.get("start_time"))
                .or_else(|| meta.get("updated_at")),
        );
        if let (Some(stats), Some(ts)) = (meta.get("stats").filter(|v| v.is_object()), time.clone()) {
            let prompt = stats.get("session_prompt_tokens");
            let completion = stats.get("session_completion_tokens");
            if number(prompt).unwrap_or(0) > 0 || number(completion).unwrap_or(0) > 0 {
                let usage = json!({
                    "input": prompt,
                    "output": completion,
                });
                let info = json!({
                    "id": stringify(&json!(["meta", sid])),
                    "session": sid,
                    "model": model,
                    "provider": "mistral",
                    "time": ts,
                    "entry": "cli",
                });
                if let Some(mut rec) = normalize("mistral", &usage, &info, salt, "inclusive") {
                    rec["accountingKind"] = json!("session-aggregate");
                    parsed.records.push(rec);
                }
            }
        }
        let mut seen = Map::new();
        if !sid.is_empty() && (!parsed.records.is_empty() || time.is_some()) {
            push_session_meta(
                &mut seen,
                "mistral",
                &sid,
                cwd,
                meta.get("title"),
                time.as_deref(),
                salt,
            );
        }
        parsed.sessions = seen.into_values().collect();
        return parsed;
    }

    let meta_info = mistral_meta_info(&session_dir_path);
    if meta_info.as_ref().is_some_and(|m| m.has_aggregate_stats) {
        return Parsed::new();
    }
    let effective_session = meta_info
        .and_then(|m| m.session_id)
        .unwrap_or(session_dir);
    parse_jsonl_turns("mistral", objects, salt, file, Some(&effective_session))
}

pub fn amp(objects: &[Value], salt: &str, file: &str) -> Parsed {
    if file.to_ascii_lowercase().ends_with(".json") && objects.len() == 1 && objects[0].get("messages").is_some_and(Value::is_array) {
        let root = &objects[0];
        let sid = valid_id(root.get("id")).unwrap_or_else(|| stem_of(file));
        let title = root.get("title");
        let default_ts = timestamp(root.get("created").or_else(|| root.get("updated")));
        let mut synthetic_rows = Vec::new();
        if let Some(messages) = root["messages"].as_array() {
            for msg in messages {
                if !msg.is_object() {
                    continue;
                }
                let mut cloned = msg.clone();
                if let Some(obj) = cloned.as_object_mut() {
                    obj.entry("sessionId").or_insert_with(|| json!(sid));
                    if let Some(t) = title {
                        obj.entry("title").or_insert_with(|| t.clone());
                    }
                    if obj.get("timestamp").is_none() {
                        if let Some(ref ts) = default_ts {
                            obj.insert("timestamp".into(), json!(ts));
                        }
                    }
                }
                synthetic_rows.push(cloned);
            }
        }
        return parse_jsonl_turns("amp", &synthetic_rows, salt, file, None);
    }
    parse_jsonl_turns("amp", objects, salt, file, None)
}

pub fn parse(agent: &str, objects: &[Value], salt: &str, file: &str) -> Parsed {
    match agent {
        "droid" => droid(objects, salt, file),
        "commandcode" => commandcode(objects, salt, file),
        "grok" => grok(objects, salt, file),
        "mistral" => mistral(objects, salt, file),
        "amp" => amp(objects, salt, file),
        "muse" => muse(objects, salt, file),
        _ => Parsed::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn droid_dedupes_streaming_message_snapshots() {
        let rows = vec![
            json!({
                "type": "assistant",
                "sessionId": "d-1",
                "cwd": "C:\\work\\alpha",
                "timestamp": "2026-11-10T10:00:00.000Z",
                "message": { "id": "m1", "role": "assistant", "model": "claude-sonnet-4-5", "usage": { "input_tokens": 100, "output_tokens": 20, "cache_read_input_tokens": 50 } }
            }),
            json!({
                "type": "assistant",
                "sessionId": "d-1",
                "timestamp": "2026-11-10T10:00:04.000Z",
                "message": { "id": "m1", "role": "assistant", "model": "claude-sonnet-4-5", "usage": { "input_tokens": 100, "output_tokens": 80, "cache_read_input_tokens": 50 } }
            }),
        ];
        let parsed = parse("droid", &rows, "salt", "C:\\.factory\\sessions\\p\\d-1.jsonl");
        assert_eq!(parsed.records.len(), 1);
        assert_eq!(parsed.records[0]["output"], json!(80));
        assert_eq!(parsed.records[0]["cacheRead"], json!(50));
    }

    #[test]
    fn mistral_grok_commandcode_amp_and_muse_parse_cleanly() {
        let m = parse(
            "mistral",
            &[json!({
                "session_id": "vibe-1",
                "end_time": "2026-11-10T10:00:05.000Z",
                "environment": { "working_directory": "C:\\work\\beta" },
                "config": { "active_model": "devstral-small-2505" },
                "stats": { "session_prompt_tokens": 400, "session_completion_tokens": 120 }
            })],
            "salt",
            "C:\\.vibe\\logs\\session\\s1\\meta.json",
        );
        assert_eq!(m.records.len(), 1);
        assert_eq!(m.records[0]["accountingKind"], json!("session-aggregate"));
        assert_eq!(m.records[0]["totalTokens"], json!(520));

        let g = parse(
            "grok",
            &[json!({
                "turn_id": "g1",
                "model": "grok-code-fast-1",
                "timestamp": "2026-11-10T10:00:05.000Z",
                "usage": { "prompt_tokens": 300, "completion_tokens": 90, "total_tokens": 390 }
            })],
            "salt",
            "C:\\.grok\\sessions\\C%3A%5Cwork%5Cgamma\\grok-1\\updates.jsonl",
        );
        assert_eq!(g.records.len(), 1);
        assert_eq!(g.records[0]["totalTokens"], json!(390));
        assert_eq!(g.sessions[0]["cwd"], json!("C:\\work\\gamma"));

        let a = parse(
            "amp",
            &[json!({
                "id": "T-amp-1",
                "created": "2026-11-10T10:00:00.000Z",
                "messages": [{ "role": "assistant", "id": "a1", "model": "claude-sonnet-4-5", "usage": { "input_tokens": 500, "output_tokens": 150 } }]
            })],
            "salt",
            "C:\\amp\\threads\\T-amp-1.json",
        );
        assert_eq!(a.records.len(), 1);
        assert_eq!(a.records[0]["totalTokens"], json!(650));

        let c = parse(
            "commandcode",
            &[json!({
                "type": "assistant",
                "sessionId": "cmd-1",
                "timestamp": "2026-11-10T10:00:05.000Z",
                "message": { "id": "c1", "role": "assistant", "model": "claude-sonnet-4-5", "usage": { "input_tokens": 210, "output_tokens": 60 } }
            })],
            "salt",
            "C:\\.commandcode\\projects\\p\\cmd-1.jsonl",
        );
        assert_eq!(c.records.len(), 1);
        assert_eq!(c.records[0]["totalTokens"], json!(270));

        let u = parse(
            "muse",
            &[json!({
                "type": "assistant",
                "sessionId": "muse-1",
                "timestamp": "2026-11-10T10:00:05.000Z",
                "message": { "id": "u1", "role": "assistant", "model": "muse-code-1", "usage": { "input_tokens": 320, "output_tokens": 110 } }
            })],
            "salt",
            "C:\\.muse\\sessions\\muse-1.jsonl",
        );
        assert_eq!(u.records.len(), 1);
        assert_eq!(u.records[0]["totalTokens"], json!(430));
    }

    #[test]
    fn mistral_messages_use_session_dir_and_never_collide_across_sessions() {
        let row = json!({
            "role": "assistant",
            "model": "devstral-small-2505",
            "timestamp": "2026-11-10T10:00:05.000Z",
            "usage": { "prompt_tokens": 100, "completion_tokens": 40 }
        });
        let a = parse("mistral", std::slice::from_ref(&row), "salt", "C:\\.vibe\\logs\\session\\sess-A\\messages.jsonl");
        let b = parse("mistral", std::slice::from_ref(&row), "salt", "C:\\.vibe\\logs\\session\\sess-B\\messages.jsonl");
        assert_eq!(a.records.len(), 1);
        assert_eq!(b.records.len(), 1);
        assert_ne!(a.records[0]["id"], b.records[0]["id"]);
        assert_ne!(a.records[0]["sessionKey"], b.records[0]["sessionKey"]);
    }
}
