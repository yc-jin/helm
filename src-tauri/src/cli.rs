//! Ultra-lean headless local CLI (`helm.exe --cli <group> [action] [flags...]`).
//!
//! Runs strictly before Tauri/WebView2 initialization (<20ms cold start) and shares
//! the 4-tool ultra-lean MCP engine (`helm_pulse`, `helm_query`, `helm_guard`, `helm_comm`).

use crate::mcp_installer::helm_executable_str;
use crate::mcp_server::{
    clamp_output_chars, default_usage_dir, execute_tool_formatted, parse_max_chars,
    strip_empty_json,
};
use helm_governance::GovernanceScheduler;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

#[cfg(all(windows, not(test)))]
fn try_attach_parent_console() {
    #[link(name = "kernel32")]
    extern "system" {
        fn AttachConsole(dwProcessId: u32) -> i32;
    }
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[derive(Debug, Default)]
struct ParsedFlags {
    values: HashMap<String, String>,
    bools: HashMap<String, bool>,
    positionals: Vec<String>,
}

impl ParsedFlags {
    fn parse(raw: &[String]) -> Self {
        let mut out = Self::default();
        let mut i = 0;
        while i < raw.len() {
            let arg = &raw[i];
            if let Some(stripped) = arg.strip_prefix("--") {
                if let Some((k, v)) = stripped.split_once('=') {
                    let key = k.to_ascii_lowercase();
                    if v.eq_ignore_ascii_case("true") {
                        out.bools.insert(key.clone(), true);
                    } else if v.eq_ignore_ascii_case("false") {
                        out.bools.insert(key.clone(), false);
                    }
                    out.values.insert(key, v.to_owned());
                } else {
                    let key = stripped.to_ascii_lowercase();
                    let next_is_val = raw
                        .get(i + 1)
                        .is_some_and(|next| !next.starts_with("--") && next != "-h");
                    let is_bool_only = matches!(
                        key.as_str(),
                        "json" | "compact" | "unread" | "resolved" | "help"
                    );
                    if !is_bool_only && next_is_val {
                        out.values.insert(key, raw[i + 1].clone());
                        i += 1;
                    } else {
                        out.bools.insert(key, true);
                    }
                }
            } else if arg == "-h" {
                out.bools.insert("help".to_owned(), true);
            } else {
                out.positionals.push(arg.clone());
            }
            i += 1;
        }
        out
    }

    fn str(&self, key: &str) -> Option<&str> {
        self.values
            .get(&key.to_ascii_lowercase())
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    fn flag(&self, key: &str) -> bool {
        let k = key.to_ascii_lowercase();
        if let Some(&b) = self.bools.get(&k) {
            return b;
        }
        self.values
            .get(&k)
            .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1")
    }
}

fn help_json() -> Value {
    json!({
        "name": "helm --cli",
        "binary": helm_executable_str(),
        "commands": {
            "pulse": "helm --cli pulse [--scopes health,quota,usage,sources,signals,comm,projects,storage] [--range 7d] [--cwd <dir>] [--since <cursor>] [--compact|--json]",
            "quota": "helm --cli quota [--compact|--json]",
            "stats": "helm --cli stats|usage [today|7d|30d|all] [--compact|--json]",
            "sources": "helm --cli sources [--compact|--json]",
            "sessions": "helm --cli sessions [search|detail] [--query <q>] [--agent <id>] [--cwd <dir>] [--limit 15] [--session <key>] [--compact|--json]",
            "project": "helm --cli project [list|context] [--cwd <dir>] [--project <id>] [--compact|--json]",
            "storage": "helm --cli storage [--scope all|project] [--cwd <dir>] [--project <id>] [--compact|--json]",
            "guard": "helm --cli guard paths|checks|handoff [--cwd <dir>] [--paths a,b] [--tier quick|pre_commit|full] [--compact|--json]",
            "health": "helm --cli health [--compact|--json]",
            "signals": "helm --cli signals [list|ack] [--id <signal_id>] [--resolved] [--compact|--json]",
            "comm": "helm --cli comm [list|post|ack] [--unread] [--limit 20] [--since <cursor>] [--title <t>] [--body <b>] [--id <event_id>] [--compact|--json]"
        }
    })
}

fn merge_common_flags(obj: &mut Map<String, Value>, flags: &ParsedFlags) {
    if let Some(c) = flags.str("cwd") {
        obj.insert("cwd".to_owned(), json!(c));
    }
    if let Some(p) = flags.str("project").or_else(|| flags.str("project-id")) {
        obj.insert("project_id".to_owned(), json!(p));
    }
    if let Some(a) = flags.str("agent") {
        obj.insert("agent".to_owned(), json!(a));
    }
    if let Some(m) = flags.str("max-chars").and_then(|s| s.parse::<u64>().ok()) {
        obj.insert("max_chars".to_owned(), json!(m));
    }
}

/// Pure, testable CLI dispatcher (`args` are tokens strictly after `--cli`).
/// Returns `(exit_code, stdout_text, stderr_text)`.
pub(crate) fn run_cli_args(
    usage_dir: &Path,
    args: &[String],
    _stdin_override: Option<&str>,
) -> (i32, String, String) {
    if args.is_empty() || matches!(args[0].as_str(), "help" | "--help" | "-h" | "-?") {
        let body = serde_json::to_string(&help_json()).unwrap_or_default();
        return (0, body, String::new());
    }

    let group = args[0].to_ascii_lowercase();
    let (action, flag_slice) = if args.len() >= 2 && !args[1].starts_with('-') {
        (args[1].to_ascii_lowercase(), &args[2..])
    } else {
        (String::new(), &args[1..])
    };
    let flags = ParsedFlags::parse(flag_slice);
    if flags.flag("help") {
        let body = serde_json::to_string(&help_json()).unwrap_or_default();
        return (0, body, String::new());
    }

    let scheduler = GovernanceScheduler::default();
    let want_compact = flags.flag("compact")
        || flags
            .str("format")
            .is_some_and(|f| f.eq_ignore_ascii_case("compact") || f.eq_ignore_ascii_case("md"));

    let mapped: Result<(&str, Value), String> = match group.as_str() {
        "pulse" | "status" => {
            let mut obj = Map::new();
            merge_common_flags(&mut obj, &flags);
            if let Some(sc) = flags.str("scopes") {
                let arr: Vec<String> = sc
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
                if !arr.is_empty() {
                    obj.insert("scopes".to_owned(), json!(arr));
                }
            }
            if let Some(r) = flags.str("range") {
                obj.insert("range".to_owned(), json!(r));
            }
            if let Some(s) = flags.str("since") {
                obj.insert("since".to_owned(), json!(s));
            }
            Ok(("helm_pulse", Value::Object(obj)))
        }
        "quota" => {
            let mut obj = Map::new();
            merge_common_flags(&mut obj, &flags);
            obj.insert("scopes".to_owned(), json!(["quota"]));
            Ok(("helm_pulse", Value::Object(obj)))
        }
        "stats" | "usage" => {
            let range = match action.as_str() {
                "today" | "7d" | "30d" | "all" => action.as_str(),
                "" => flags.str("range").unwrap_or("7d"),
                _ => return (1, String::new(), format!("{{\"ok\":false,\"error\":\"CLI_UNKNOWN_SUBCOMMAND:{group} {action}\"}}")),
            };
            let mut obj = Map::new();
            merge_common_flags(&mut obj, &flags);
            obj.insert("scopes".to_owned(), json!(["usage"]));
            obj.insert("range".to_owned(), json!(range));
            Ok(("helm_pulse", Value::Object(obj)))
        }
        "sources" => {
            let mut obj = Map::new();
            merge_common_flags(&mut obj, &flags);
            obj.insert("scopes".to_owned(), json!(["sources"]));
            Ok(("helm_pulse", Value::Object(obj)))
        }
        "health" => {
            let mut obj = Map::new();
            merge_common_flags(&mut obj, &flags);
            obj.insert("scopes".to_owned(), json!(["health", "quota", "signals"]));
            Ok(("helm_pulse", Value::Object(obj)))
        }
        "sessions" => {
            let mut obj = Map::new();
            merge_common_flags(&mut obj, &flags);
            if matches!(action.as_str(), "detail" | "get") {
                obj.insert("target".to_owned(), json!("session"));
                if let Some(sk) = flags.str("session").or_else(|| flags.str("key")) {
                    obj.insert("session_key".to_owned(), json!(sk));
                }
            } else if matches!(action.as_str(), "" | "search" | "list" | "ls") {
                obj.insert("target".to_owned(), json!("sessions"));
                if let Some(q) = flags.str("query") {
                    obj.insert("query".to_owned(), json!(q));
                }
                if let Some(lim) = flags.str("limit").and_then(|s| s.parse::<u64>().ok()) {
                    obj.insert("limit".to_owned(), json!(lim.clamp(1, 50)));
                }
            } else {
                return (1, String::new(), format!("{{\"ok\":false,\"error\":\"CLI_UNKNOWN_SUBCOMMAND:sessions {action}\"}}"));
            }
            Ok(("helm_query", Value::Object(obj)))
        }
        "project" | "projects" => match action.as_str() {
            "" | "list" | "ls" => {
                let mut obj = Map::new();
                merge_common_flags(&mut obj, &flags);
                obj.insert("scopes".to_owned(), json!(["projects"]));
                Ok(("helm_pulse", Value::Object(obj)))
            }
            "context" | "ctx" => {
                let mut obj = Map::new();
                merge_common_flags(&mut obj, &flags);
                obj.insert("target".to_owned(), json!("project"));
                Ok(("helm_query", Value::Object(obj)))
            }
            _ => Err(format!("CLI_UNKNOWN_SUBCOMMAND:project {action}")),
        },
        "storage" => {
            let mut obj = Map::new();
            merge_common_flags(&mut obj, &flags);
            obj.insert("target".to_owned(), json!("storage"));
            if let Some(sc) = flags.str("scope") {
                obj.insert("scope".to_owned(), json!(sc));
            }
            Ok(("helm_query", Value::Object(obj)))
        }
        "guard" | "checks" | "handoff" => {
            let mut obj = Map::new();
            merge_common_flags(&mut obj, &flags);
            let op = if group == "checks" {
                "checks"
            } else if group == "handoff" {
                "handoff"
            } else {
                match action.as_str() {
                    "paths" | "checks" | "handoff" => action.as_str(),
                    _ => return (1, String::new(), format!("{{\"ok\":false,\"error\":\"CLI_UNKNOWN_SUBCOMMAND:guard {action}\"}}")),
                }
            };
            obj.insert("op".to_owned(), json!(op));
            if let Some(p) = flags.str("paths") {
                let arr: Vec<String> = p
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
                obj.insert("paths".to_owned(), json!(arr));
            }
            if let Some(t) = flags.str("tier") {
                obj.insert("tier".to_owned(), json!(t));
            }
            if let Some(cid) = flags.str("check-id") {
                obj.insert("check_id".to_owned(), json!(cid));
            }
            if let Some(sk) = flags.str("session") {
                obj.insert("session_key".to_owned(), json!(sk));
            }
            if let Some(ta) = flags.str("target-agent") {
                obj.insert("target_agent".to_owned(), json!(ta));
            }
            Ok(("helm_guard", Value::Object(obj)))
        }
        "signals" => match action.as_str() {
            "ack" => {
                let mut obj = Map::new();
                merge_common_flags(&mut obj, &flags);
                obj.insert("op".to_owned(), json!("ack"));
                if let Some(id) = flags.str("id") {
                    obj.insert("signal_ids".to_owned(), json!([id]));
                }
                if flags.flag("resolved") {
                    obj.insert("resolved".to_owned(), json!(true));
                }
                Ok(("helm_comm", Value::Object(obj)))
            }
            "" | "list" | "ls" => {
                let mut obj = Map::new();
                merge_common_flags(&mut obj, &flags);
                obj.insert("scopes".to_owned(), json!(["signals"]));
                Ok(("helm_pulse", Value::Object(obj)))
            }
            _ => Err(format!("CLI_UNKNOWN_SUBCOMMAND:signals {action}")),
        },
        "comm" => match action.as_str() {
            "post" => {
                let mut obj = Map::new();
                merge_common_flags(&mut obj, &flags);
                obj.insert("op".to_owned(), json!("post"));
                if let Some(t) = flags.str("title") {
                    obj.insert("title".to_owned(), json!(t));
                }
                if let Some(b) = flags.str("body") {
                    obj.insert("body".to_owned(), json!(b));
                }
                if let Some(k) = flags.str("kind") {
                    obj.insert("kind".to_owned(), json!(k));
                }
                Ok(("helm_comm", Value::Object(obj)))
            }
            "ack" => {
                let mut obj = Map::new();
                merge_common_flags(&mut obj, &flags);
                obj.insert("op".to_owned(), json!("ack"));
                if let Some(id) = flags.str("id") {
                    obj.insert("ids".to_owned(), json!([id]));
                }
                Ok(("helm_comm", Value::Object(obj)))
            }
            "" | "list" | "ls" => {
                let mut obj = Map::new();
                merge_common_flags(&mut obj, &flags);
                obj.insert("op".to_owned(), json!("list"));
                if flags.flag("unread") {
                    obj.insert("unread_only".to_owned(), json!(true));
                }
                if let Some(s) = flags.str("since") {
                    obj.insert("since".to_owned(), json!(s));
                }
                if let Some(lim) = flags.str("limit").and_then(|s| s.parse::<u64>().ok()) {
                    obj.insert("limit".to_owned(), json!(lim.clamp(1, 100)));
                }
                Ok(("helm_comm", Value::Object(obj)))
            }
            _ => Err(format!("CLI_UNKNOWN_SUBCOMMAND:comm {action}")),
        },
        _ => Err(format!("CLI_UNKNOWN_GROUP:{group}")),
    };

    let (tool_name, tool_args) = match mapped {
        Ok(pair) => pair,
        Err(err) => {
            return (
                1,
                String::new(),
                serde_json::to_string(&json!({ "ok": false, "error": err }))
                    .unwrap_or_else(|_| err),
            );
        }
    };

    let max_chars = parse_max_chars(&tool_args);
    match execute_tool_formatted(usage_dir, &scheduler, tool_name, &tool_args, Some("cli")) {
        Ok((val, compact_text)) => {
            let raw = if want_compact {
                compact_text
            } else {
                let cleaned = strip_empty_json(val);
                serde_json::to_string(&cleaned).unwrap_or_else(|_| "{}".to_owned())
            };
            (0, clamp_output_chars(raw, max_chars), String::new())
        }
        Err(err) => (
            1,
            String::new(),
            serde_json::to_string(&json!({ "ok": false, "error": err }))
                .unwrap_or_else(|_| err),
        ),
    }
}

pub fn maybe_run_from_args() -> Option<ExitCode> {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.first().map(String::as_str) != Some("--cli") {
        return None;
    }

    #[cfg(all(windows, not(test)))]
    try_attach_parent_console();

    let Some(usage_dir) = default_usage_dir() else {
        let _ = writeln!(io::stderr(), "{{\"ok\":false,\"error\":\"USAGE_DIR_UNAVAILABLE\"}}");
        return Some(ExitCode::FAILURE);
    };

    let (code, stdout_text, stderr_text) = run_cli_args(&usage_dir, &raw[1..], None);
    if !stdout_text.is_empty() {
        let _ = writeln!(io::stdout(), "{stdout_text}");
        let _ = io::stdout().flush();
    }
    if !stderr_text.is_empty() {
        let _ = writeln!(io::stderr(), "{stderr_text}");
        let _ = io::stderr().flush();
    }
    if code == 0 {
        Some(ExitCode::SUCCESS)
    } else {
        Some(ExitCode::from(code.clamp(1, 255) as u8))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn vec_s(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn cli_ultra_lean_pulse_guard_comm_and_sessions() {
        let tmp = tempdir().unwrap();
        let usage = tmp.path().join("usage");
        let repo = tmp.path().join("demo-repo");
        fs::create_dir_all(&usage).unwrap();
        fs::create_dir_all(&repo).unwrap();
        let repo_str = repo.to_string_lossy().into_owned();

        let (code, out, err) = run_cli_args(&usage, &vec_s(&["help"]), None);
        assert_eq!(code, 0, "stderr={err}");
        assert!(out.contains("\"pulse\""));

        let (code, out, err) = run_cli_args(
            &usage,
            &vec_s(&["pulse", "--scopes", "health,quota,comm", "--compact"]),
            None,
        );
        assert_eq!(code, 0, "stderr={err}");
        assert!(out.starts_with("pulse v"));

        let (code, out, err) = run_cli_args(
            &usage,
            &vec_s(&["guard", "paths", "--cwd", &repo_str, "--paths", "AGENTS.md", "--compact"]),
            None,
        );
        assert_eq!(code, 0, "stderr={err}");
        assert!(out.contains("BLOCKED"));

        let (code, out, err) = run_cli_args(
            &usage,
            &vec_s(&["comm", "post", "--title", "测试", "--body", "CLI 写入"]),
            None,
        );
        assert_eq!(code, 0, "stderr={err}");
        assert!(out.contains("\"ok\":true"));

        let (code, out, err) = run_cli_args(
            &usage,
            &vec_s(&["comm", "list", "--limit", "5"]),
            None,
        );
        assert_eq!(code, 0, "stderr={err}");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert!(v["events"].as_array().unwrap().len() >= 1);

        let (code, _, err) = run_cli_args(&usage, &vec_s(&["sessions", "search", "--limit", "3"]), None);
        assert_eq!(code, 0, "stderr={err}");
    }
}
