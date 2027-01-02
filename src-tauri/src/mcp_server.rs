//! Ultra-lean zero-dependency native Stdio MCP Server (`helm.exe --mcp-server`).
//!
//! Engineered for minimal Agent context footprint (<2 KB tool schema, 3 hot resources,
//! 0 prompt bloat, single-call batched pulse, minified null-stripped wire format,
//! default high-density compact text output, strict `max_chars` budget, and `since`
//! cursor short-circuiting).

use crate::view_resolver::build_project_handoff_bundle;
use helm_agent_mesh::{
    ack_comm_events, ack_health_signal, build_comm_snapshot, hot_alerts_for_context,
    inspect_agent_mcp_statuses_with_env, list_health_signals, load_comm_inbox_revision,
    load_health_signals_store, load_unread_inbox_for_agent, mesh_data_revision_stamp,
    record_activity, record_comm_event, redact_secrets, sync_observed_signals, CommActionLink,
    CommDirection, CommKind, CommStatus, DeliveryMode, HandoffSections, HealthSignalInput,
    McpHealth, RecordCommEventInput, ResolveEnv, SignalCategory, SignalSeverity,
};
use helm_governance::{
    collect_worktree_changes, evaluate_violations_with_approvals, load_approvals, load_contract,
    load_policy_effective, GateStatus, GateTier, GovernanceScheduler, OverallStatus,
};
use project_workspace::{
    display_path, fast_git_summary, git_common_dir, git_common_dir_fast, group_project_candidates,
    inspect_projects_storage_with_extensions, inspect_shared_caches, normalize_path,
    project_id_for_key, read_saved_roots, worktree_id_for_path, StorageProjectInput,
    StorageWorktreeInput,
};
use quota_engine::readonly_snapshot::read_quota_overview_readonly;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use usage_engine::ledger_db::LedgerDb;

static LAST_HEARTBEAT_EPOCH_SECS: AtomicU64 = AtomicU64::new(0);

const DEFAULT_MAX_CHARS: usize = 4_000;
const MIN_MAX_CHARS: usize = 256;
const MAX_MAX_CHARS: usize = 12_000;
const STALE_STORAGE_ALERT_BYTES: u64 = 1_500_000_000; // 1.5 GB
const ORPHAN_CARGO_ALERT_BYTES: u64 = 256 * 1024 * 1024; // 256 MB

pub(crate) fn quota_dir_from_usage_dir(usage_dir: &Path) -> PathBuf {
    usage_dir.parent().unwrap_or(usage_dir).join("quota")
}

fn resolve_storage_worktree_root(path: &Path, fallback_root: &Path) -> PathBuf {
    let mut cur = path;
    for _ in 0..16 {
        if cur.join(".git").exists() {
            return cur.to_path_buf();
        }
        let Some(parent) = cur.parent() else {
            break;
        };
        cur = parent;
    }
    if fallback_root.is_dir() && fallback_root.join(".git").exists() {
        return fallback_root.to_path_buf();
    }
    path.to_path_buf()
}

fn record_mcp_heartbeat_throttled(usage_dir: &Path, actor: &str, tool_or_event: &str) {
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let prev = LAST_HEARTBEAT_EPOCH_SECS.load(Ordering::Relaxed);
    if now_secs.saturating_sub(prev) < 60 {
        return;
    }
    if LAST_HEARTBEAT_EPOCH_SECS
        .compare_exchange(prev, now_secs, Ordering::SeqCst, Ordering::Relaxed)
        .is_ok()
    {
        record_activity(
            usage_dir,
            "mcp",
            actor,
            "mcp_heartbeat",
            &format!("MCP 通道活跃（{tool_or_event}）"),
            None,
            None,
            Some("ok"),
        );
    }
}

pub(crate) fn format_bytes_short(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2}GB", b / GB)
    } else if b >= MB {
        format!("{:.1}MB", b / MB)
    } else if b >= KB {
        format!("{:.0}KB", b / KB)
    } else {
        format!("{bytes}B")
    }
}

fn format_tokens_short(n: f64) -> String {
    if n >= 1_000_000_000.0 {
        format!("{:.2}B", n / 1_000_000_000.0)
    } else if n >= 1_000_000.0 {
        format!("{:.1}M", n / 1_000_000.0)
    } else if n >= 1_000.0 {
        format!("{:.1}k", n / 1_000.0)
    } else {
        format!("{:.0}", n)
    }
}

/// Syncs stale cold-cache / full-machine storage alerts into `health_signals.json`.
/// Quiet when below threshold; auto-resolves as soon as caches are cleaned.
pub(crate) fn sync_storage_sentinel_signal(
    usage_dir: &Path,
    stale_build_bytes: u64,
    stale_count: usize,
    reclaimable_bytes: u64,
) {
    let sigs = if stale_build_bytes >= STALE_STORAGE_ALERT_BYTES && stale_count > 0 {
        vec![HealthSignalInput {
            dedupe_key: "storage:stale:all".to_owned(),
            category: SignalCategory::StorageAlert,
            severity: if stale_build_bytes >= 8_000_000_000 {
                SignalSeverity::P0
            } else {
                SignalSeverity::P1
            },
            title: format!(
                "全机发现 {} 项超 7 天未动冷缓存（共 {}）",
                stale_count,
                format_bytes_short(stale_build_bytes)
            ),
            summary: format!(
                "跨项目可释放空间总计 {}，其中 {} 为超 7 天未改动冷构建产物；建议在 Helm「空间与产物」一键确认清理。",
                format_bytes_short(reclaimable_bytes),
                format_bytes_short(stale_build_bytes)
            ),
            source: "storage_sentinel".to_owned(),
            project_id: None,
            suggested_action: Some(
                "提醒用户在 Helm「空间与产物」一键清理超 7 天冷缓存".to_owned(),
            ),
        }]
    } else {
        Vec::new()
    };
    let _ = sync_observed_signals(usage_dir, "storage:stale:", sigs);
}

/// Refreshes observed global health signals (quota low/errors, collector errors,
/// token spikes, MCP path drift, and orphan temp cargo dirs) into `health_signals.json`.
pub(crate) fn refresh_observed_health_signals(usage_dir: &Path) {
    let quota_dir = quota_dir_from_usage_dir(usage_dir);
    let quota = read_quota_overview_readonly(&quota_dir);
    let mut quota_sigs = Vec::new();
    for alert in &quota.alerts {
        quota_sigs.push(HealthSignalInput {
            dedupe_key: format!("quota:{}:{}", alert.kind, alert.account_id),
            category: SignalCategory::QuotaAlert,
            severity: if alert.severity == "p0" {
                SignalSeverity::P0
            } else {
                SignalSeverity::P1
            },
            title: alert.summary.clone(),
            summary: format!(
                "账号 {} ({}) {}",
                alert.alias,
                alert.provider,
                alert
                    .error_code
                    .as_deref()
                    .map(|c| format!("返回错误码 {c}"))
                    .unwrap_or_else(|| format!("剩余 {:.1}%", alert.remaining_pct.unwrap_or(0.0)))
            ),
            source: "quota_readonly".to_owned(),
            project_id: None,
            suggested_action: Some("调用 helm_pulse(scopes:[\"quota\"]) 核对并提醒切换账号或压缩上下文".to_owned()),
        });
    }
    let _ = sync_observed_signals(usage_dir, "quota:", quota_sigs);

    let sources = LedgerDb::query_sources_health_readonly(usage_dir);
    let mut col_sigs = Vec::new();
    if let Some(errs) = sources.get("errors").and_then(Value::as_array) {
        for err in errs {
            let ag = err.get("agent").and_then(Value::as_str).unwrap_or("unknown");
            let msg = err.get("error").and_then(Value::as_str).unwrap_or("采集异常");
            col_sigs.push(HealthSignalInput {
                dedupe_key: format!("collector:err:{ag}"),
                category: SignalCategory::AppFault,
                severity: SignalSeverity::P1,
                title: format!("{ag} 用量采集器报错"),
                summary: msg.to_owned(),
                source: "usage_collector".to_owned(),
                project_id: None,
                suggested_action: Some("调用 helm_pulse(scopes:[\"sources\"]) 核对诊断并告知用户".to_owned()),
            });
        }
    }
    let _ = sync_observed_signals(usage_dir, "collector:", col_sigs);

    let stats = LedgerDb::query_usage_stats_readonly(usage_dir, "today");
    let mut spike_sigs = Vec::new();
    if stats.get("isTokenSpike").and_then(Value::as_bool) == Some(true) {
        let ratio = stats.get("spikeRatio24hVs7d").and_then(Value::as_f64).unwrap_or(0.0);
        spike_sigs.push(HealthSignalInput {
            dedupe_key: "usage:spike:24h".to_owned(),
            category: SignalCategory::CostSpike,
            severity: SignalSeverity::P1,
            title: format!("近 24 小时用量达 7 日均值 {ratio:.1} 倍"),
            summary: "检测到近期 Token 消耗显著升高，建议检查大上下文循环或重复重试。".to_owned(),
            source: "usage_stats".to_owned(),
            project_id: None,
            suggested_action: Some("调用 helm_query(target:\"sessions\") 定位高耗会话".to_owned()),
        });
    }
    let _ = sync_observed_signals(usage_dir, "usage:", spike_sigs);

    let exe_str = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "helm.exe".to_owned());
    let mcp_env = ResolveEnv::from_system(None, exe_str);
    let statuses = inspect_agent_mcp_statuses_with_env(usage_dir, &mcp_env);
    let mut mcp_sigs = Vec::new();
    for st in statuses {
        if matches!(st.health, McpHealth::StalePath | McpHealth::ShadowConfig) {
            mcp_sigs.push(HealthSignalInput {
                dedupe_key: format!("mcp:drift:{}", st.agent),
                category: SignalCategory::AppFault,
                severity: SignalSeverity::P1,
                title: format!("{} MCP 配置路径漂移或存在影子配置", st.label),
                summary: st.health_detail.unwrap_or_else(|| "配置指向旧版路径或被重复覆盖".to_owned()),
                source: "mcp_adapters".to_owned(),
                project_id: None,
                suggested_action: Some("提醒用户在 Helm「连接管理」中一键修复配置".to_owned()),
            });
        }
    }
    let _ = sync_observed_signals(usage_dir, "mcp:", mcp_sigs);

    // Fast (<2ms) orphan temp cargo directory sentinel
    let orphans = scan_orphan_gov_cargo_dirs();
    let orphan_bytes: u64 = orphans
        .iter()
        .filter_map(|o| o.get("sizeBytes").and_then(Value::as_u64))
        .sum();
    let orphan_sigs = if !orphans.is_empty() && orphan_bytes >= ORPHAN_CARGO_ALERT_BYTES {
        vec![HealthSignalInput {
            dedupe_key: "storage:orphan:cargo".to_owned(),
            category: SignalCategory::StorageAlert,
            severity: SignalSeverity::P1,
            title: format!(
                "残留 {} 份临时编译缓存（{}）",
                orphans.len(),
                format_bytes_short(orphan_bytes)
            ),
            summary: "检测到历史检查遗留的临时 Rust 编译目录，可在 Helm「空间与产物」一键清空。".to_owned(),
            source: "storage_sentinel".to_owned(),
            project_id: None,
            suggested_action: Some("提醒用户在 Helm「空间与产物」一键清理临时编译缓存".to_owned()),
        }]
    } else {
        Vec::new()
    };
    let _ = sync_observed_signals(usage_dir, "storage:orphan:", orphan_sigs);
}

#[derive(Debug, Clone)]
pub(crate) struct ResolvedProject {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) root: PathBuf,
    pub(crate) worktree_id: String,
    pub(crate) worktree_path: PathBuf,
    pub(crate) branch: Option<String>,
}

pub(crate) fn default_usage_dir() -> Option<PathBuf> {
    if let Ok(override_dir) = std::env::var("HELM_MCP_DATA_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA").map(PathBuf::from)?;
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
    Some(base.join("dev.quotadock.reader").join("usage"))
}

pub(crate) fn discover_registered_projects(usage_dir: &Path) -> Vec<ResolvedProject> {
    let manual = read_saved_roots(&usage_dir.join("workspace-projects.json"));
    let inventory = read_saved_roots(&usage_dir.join("agent-projects.json"));
    let session_entries = LedgerDb::query_project_session_cwds_readonly(usage_dir);
    let groups = group_project_candidates(manual, inventory, session_entries);
    let mut out = Vec::new();
    for g in groups {
        let mut root = g.dirs[0].dir.clone();
        let id = project_id_for_key(&g.key);
        let mut branch = None;
        if let Some(cd) = g.common_dir.as_deref() {
            if let Some(fast) = fast_git_summary(cd, &root, &id) {
                if fast.root.is_dir() {
                    root = fast.root;
                }
                branch = fast.branch;
            }
        }
        let name = root
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&id)
            .to_owned();
        let wt_id = worktree_id_for_path(&id, &root);
        out.push(ResolvedProject {
            id,
            name,
            worktree_id: wt_id,
            worktree_path: root.clone(),
            root,
            branch,
        });
    }
    out
}

pub(crate) fn resolve_target(
    usage_dir: &Path,
    project_id: Option<&str>,
    cwd: Option<&str>,
    worktree_id: Option<&str>,
) -> Result<ResolvedProject, String> {
    let explicit_pid = project_id.map(str::trim).filter(|s| !s.is_empty());
    let explicit_cwd = cwd.map(str::trim).filter(|s| !s.is_empty());
    let explicit_wt = worktree_id.map(str::trim).filter(|s| !s.is_empty());
    let projects = discover_registered_projects(usage_dir);

    if let Some(pid) = explicit_pid {
        if let Some(mut found) = projects
            .iter()
            .find(|p| p.id == pid || p.name.eq_ignore_ascii_case(pid))
            .cloned()
        {
            if let Some(wt) = explicit_wt {
                found.worktree_id = wt.to_owned();
            }
            return Ok(found);
        }
        if explicit_cwd.is_none() {
            return Err(format!("PROJECT_NOT_FOUND:{pid}"));
        }
    }

    if let Some(raw_cwd) = explicit_cwd {
        let cwd_path = PathBuf::from(raw_cwd);
        if !cwd_path.is_dir() {
            return Err("CWD_NOT_FOUND".to_owned());
        }
        let norm_cwd = normalize_path(&cwd_path);
        let (_, common_dir) = git_common_dir_fast(&cwd_path);
        for mut p in projects {
            let norm_root = normalize_path(&p.root);
            if norm_cwd == norm_root || norm_cwd.starts_with(&format!("{norm_root}/")) {
                p.worktree_path = cwd_path.clone();
                p.worktree_id = explicit_wt
                    .map(str::to_owned)
                    .unwrap_or_else(|| worktree_id_for_path(&p.id, &cwd_path));
                return Ok(p);
            }
        }
        let key = common_dir
            .map(|c| format!("git:{}", normalize_path(Path::new(&c))))
            .unwrap_or_else(|| format!("dir:{norm_cwd}"));
        let id = project_id_for_key(&key);
        let name = cwd_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("workspace")
            .to_owned();
        let wt_id = explicit_wt
            .map(str::to_owned)
            .unwrap_or_else(|| worktree_id_for_path(&id, &cwd_path));
        return Ok(ResolvedProject {
            id,
            name,
            root: cwd_path.clone(),
            worktree_id: wt_id,
            worktree_path: cwd_path,
            branch: None,
        });
    }

    projects
        .into_iter()
        .next()
        .ok_or_else(|| "PROJECT_NOT_FOUND".to_owned())
}

pub(crate) fn resolve_optional_workspace_project_id(
    usage_dir: &Path,
    project_id: Option<&str>,
    cwd: Option<&str>,
    worktree_id: Option<&str>,
) -> Result<Option<String>, String> {
    let has_pid = project_id.map(str::trim).is_some_and(|s| !s.is_empty());
    let has_cwd = cwd.map(str::trim).is_some_and(|s| !s.is_empty());
    if !has_pid && !has_cwd {
        return Ok(None);
    }
    resolve_target(usage_dir, project_id, cwd, worktree_id).map(|t| Some(t.id))
}

fn dir_size_bounded(path: &Path, limit_files: usize) -> (u64, usize) {
    let mut bytes = 0u64;
    let mut files = 0usize;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if files >= limit_files {
                return (bytes, files);
            }
            let p = entry.path();
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(p);
            } else if meta.is_file() {
                bytes = bytes.saturating_add(meta.len());
                files += 1;
            }
        }
    }
    (bytes, files)
}

fn is_safe_orphan_cargo_dir(p: &Path) -> bool {
    if !p.is_dir() {
        return false;
    }
    let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if !name.starts_with("helm-gov-cargo-") {
        return false;
    }
    let self_pid = std::process::id().to_string();
    let parts: Vec<&str> = name.split('-').collect();
    if parts.len() >= 5 && parts[parts.len() - 2] == self_pid {
        return false;
    }
    if let Ok(meta) = fs::metadata(p) {
        if let Ok(modified) = meta.modified() {
            if let Ok(age) = modified.elapsed() {
                if age.as_secs() < 600 {
                    return false;
                }
            }
        }
    }
    true
}

fn scan_orphan_gov_cargo_dirs() -> Vec<Value> {
    let temp_dir = std::env::temp_dir();
    let Ok(entries) = fs::read_dir(&temp_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !is_safe_orphan_cargo_dir(&p) {
            continue;
        }
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let (bytes, files) = dir_size_bounded(&p, 20_000);
        out.push(json!({
            "id": format!("orphan:{name}"),
            "name": name,
            "absPath": display_path(&p),
            "sizeBytes": bytes,
            "fileCount": files
        }));
    }
    out
}

/// Ultra-lean 4-tool MCP schema (<2 KB serialized total).
fn tool_definitions() -> Value {
    json!([
        {
            "name": "helm_pulse",
            "description": "Batched read-only pulse (health,quota,usage,sources,signals,comm,projects,storage). Use since cursor.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "scopes": { "type": "array", "items": { "type": "string" } },
                    "range": { "type": "string", "enum": ["today", "7d", "30d", "all"] },
                    "cwd": { "type": "string" },
                    "since": { "type": "string" },
                    "format": { "type": "string", "enum": ["compact", "json"] },
                    "max_chars": { "type": "integer" }
                }
            }
        },
        {
            "name": "helm_query",
            "description": "Query sessions, session detail, project context, or project/all stale storage.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string", "enum": ["sessions", "session", "project", "storage"] },
                    "query": { "type": "string" },
                    "session_key": { "type": "string" },
                    "agent": { "type": "string" },
                    "cwd": { "type": "string" },
                    "project_id": { "type": "string" },
                    "scope": { "type": "string", "enum": ["project", "all"] },
                    "limit": { "type": "integer" },
                    "format": { "type": "string", "enum": ["compact", "json"] },
                    "max_chars": { "type": "integer" }
                },
                "required": ["target"]
            }
        },
        {
            "name": "helm_guard",
            "description": "0-token guard: validate protected paths, run checks (failures only), or build handoff.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "op": { "type": "string", "enum": ["paths", "checks", "handoff"] },
                    "cwd": { "type": "string" },
                    "project_id": { "type": "string" },
                    "paths": { "type": "array", "items": { "type": "string" } },
                    "tier": { "type": "string", "enum": ["quick", "pre_commit", "full"] },
                    "check_id": { "type": "string" },
                    "session_key": { "type": "string" },
                    "target_agent": { "type": "string" },
                    "format": { "type": "string", "enum": ["compact", "json"] },
                    "max_chars": { "type": "integer" }
                },
                "required": ["op"]
            }
        },
        {
            "name": "helm_comm",
            "description": "Helm <-> Agent inbox: list unread, post redacted note, or ack notices & signals.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "op": { "type": "string", "enum": ["list", "post", "ack"] },
                    "body": { "type": "string" },
                    "title": { "type": "string" },
                    "kind": { "type": "string", "enum": ["sync_write", "agent_reply", "hot_alert"] },
                    "ids": { "type": "array", "items": { "type": "string" } },
                    "signal_ids": { "type": "array", "items": { "type": "string" } },
                    "resolved": { "type": "boolean" },
                    "unread_only": { "type": "boolean" },
                    "since": { "type": "string" },
                    "cwd": { "type": "string" },
                    "project_id": { "type": "string" },
                    "limit": { "type": "integer" },
                    "format": { "type": "string", "enum": ["compact", "json"] },
                    "max_chars": { "type": "integer" }
                },
                "required": ["op"]
            }
        }
    ])
}

/// Only 3 subscribable hot resources (zero playbook/schema/style bloat).
fn resource_definitions() -> Value {
    json!([
        {
            "uri": "helm://health/live",
            "name": "Helm Live Health",
            "description": "Compact live health, quota alert, and collector fault snapshot.",
            "mimeType": "application/json"
        },
        {
            "uri": "helm://signals/inbox",
            "name": "Helm Hot Signals",
            "description": "Subscribable active health signals inbox.",
            "mimeType": "application/json"
        },
        {
            "uri": "helm://comm/inbox",
            "name": "Helm Comm Inbox",
            "description": "Subscribable Helm <-> Agent unread notice & sync inbox.",
            "mimeType": "application/json"
        }
    ])
}

fn normalize_mcp_client_agent(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "mcp" | "mcp-client" | "mcp-agent" | "client" | "unknown") {
        return None;
    }
    for (needle, canonical) in [
        ("antigravity", "antigravity"),
        ("codex", "codex"),
        ("claude", "claude"),
        ("cursor", "cursor"),
        ("gemini", "gemini"),
        ("opencode", "opencode"),
        ("workbuddy", "workbuddy"),
        ("qoder", "qoder"),
        ("copilot", "copilot"),
        ("cline", "cline"),
        ("continue", "continue"),
        ("kilo", "kilo"),
        ("kimi", "kimi"),
        ("mimo", "mimo"),
        ("zcode", "zcode"),
        ("deepseek", "deepseek"),
        ("qwen", "qwen"),
        ("droid", "droid"),
        ("factory", "droid"),
        ("mistral", "mistral"),
        ("vibe", "mistral"),
        ("grok", "grok"),
        ("commandcode", "commandcode"),
        ("command-code", "commandcode"),
        ("sourcegraph-amp", "amp"),
        ("ampcode", "amp"),
        ("muse", "muse"),
    ] {
        if lower.contains(needle) {
            return Some(canonical.to_owned());
        }
    }
    if lower == "agy" || lower.starts_with("agy-") || lower.starts_with("agy ") || lower.starts_with("agy_") {
        return Some("antigravity".to_owned());
    }
    if lower == "pi" || lower.starts_with("pi-") || lower.starts_with("pi_") {
        return Some("pi".to_owned());
    }
    if lower == "amp" || lower.starts_with("amp-") || lower.starts_with("amp_") || lower.starts_with("amp ") {
        return Some("amp".to_owned());
    }
    let slug: String = lower
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    let slug = slug.trim_matches('-').to_owned();
    if slug.is_empty() { None } else { Some(slug) }
}

fn preserve_false_key(key: &str) -> bool {
    matches!(
        key,
        "ok" | "allowed" | "unchanged" | "available" | "inUse" | "acked" | "resolved" | "isTokenSpike" | "truncated"
    )
}

/// Recursively drops nulls, empty strings, empty arrays/objects, and noisy default `false` flags.
pub(crate) fn strip_empty_json(val: Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                match v {
                    Value::Null => continue,
                    Value::String(ref s) if s.is_empty() => continue,
                    Value::Bool(false) if !preserve_false_key(&k) => continue,
                    other => {
                        let cleaned = strip_empty_json(other);
                        match cleaned {
                            Value::Null => continue,
                            Value::Array(ref a) if a.is_empty() => continue,
                            Value::Object(ref o) if o.is_empty() => continue,
                            keep => {
                                out.insert(k, keep);
                            }
                        }
                    }
                }
            }
            Value::Object(out)
        }
        Value::Array(arr) => {
            let out: Vec<Value> = arr
                .into_iter()
                .filter_map(|item| match strip_empty_json(item) {
                    Value::Null => None,
                    Value::Object(ref o) if o.is_empty() => None,
                    other => Some(other),
                })
                .collect();
            Value::Array(out)
        }
        other => other,
    }
}

pub(crate) fn parse_max_chars(args: &Value) -> usize {
    args.get("max_chars")
        .or_else(|| args.get("maxChars"))
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(MIN_MAX_CHARS, MAX_MAX_CHARS))
        .unwrap_or(DEFAULT_MAX_CHARS)
}

fn wants_json(args: &Value) -> bool {
    args.get("format")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("json"))
}

pub(crate) fn clamp_output_chars(text: String, max_chars: usize) -> String {
    let char_count = text.chars().count();
    if char_count <= max_chars {
        return text;
    }
    let suffix = format!("\n...[truncated @{max_chars} chars; narrow query or raise max_chars]");
    let keep = max_chars.saturating_sub(suffix.chars().count() + 1).max(64);
    let head: String = text.chars().take(keep).collect();
    format!("{head}{suffix}")
}

fn scan_storage_raw(
    usage_dir: &Path,
    scope: &str,
    project_id: Option<&str>,
    cwd: Option<&str>,
    worktree_id: Option<&str>,
) -> Result<(Value, u64, usize, u64, u64), String> {
    let projects = if scope == "all" {
        discover_registered_projects(usage_dir)
    } else {
        vec![resolve_target(usage_dir, project_id, cwd, worktree_id)?]
    };
    let inputs: Vec<StorageProjectInput> = projects
        .iter()
        .map(|p| {
            let wt_root = resolve_storage_worktree_root(&p.worktree_path, &p.root);
            let wt_id = worktree_id_for_path(&p.id, &wt_root);
            StorageProjectInput {
                project_id: p.id.clone(),
                project_name: p.name.clone(),
                is_git: git_common_dir(&wt_root).is_some(),
                worktrees: vec![StorageWorktreeInput {
                    id: wt_id,
                    name: p.name.clone(),
                    path: wt_root,
                    branch: p.branch.clone(),
                    is_main: true,
                }],
            }
        })
        .collect();
    let scan = inspect_projects_storage_with_extensions(
        usage_dir,
        &inputs,
        scope,
        inspect_shared_caches(),
    );
    let orphans = scan_orphan_gov_cargo_dirs();
    let orphan_bytes: u64 = orphans
        .iter()
        .filter_map(|o| o.get("sizeBytes").and_then(Value::as_u64))
        .sum();
    let mut flat: Vec<Value> = Vec::new();
    let mut stale_count = 0usize;
    for g in &scan.groups {
        for a in &g.artifacts {
            if !a.in_use && a.idle_days >= 7 && a.category != project_workspace::ArtifactCategory::Deps {
                stale_count += 1;
            }
            flat.push(json!({
                "project": g.project_name,
                "path": a.rel_path,
                "bytes": a.size_bytes,
                "idleDays": a.idle_days,
                "category": a.category,
                "inUse": a.in_use
            }));
        }
    }
    flat.sort_by(|a, b| {
        let ba = a.get("bytes").and_then(Value::as_u64).unwrap_or(0);
        let bb = b.get("bytes").and_then(Value::as_u64).unwrap_or(0);
        bb.cmp(&ba)
    });
    let total = scan.total_bytes + orphan_bytes;
    let reclaimable = scan.reclaimable_bytes + orphan_bytes;
    let stale = scan.stale_build_bytes + orphan_bytes;
    if scope == "all" {
        sync_storage_sentinel_signal(usage_dir, scan.stale_build_bytes, stale_count, reclaimable);
    }
    let val = json!({
        "scope": scope,
        "totalBytes": total,
        "reclaimableBytes": reclaimable,
        "staleBuildBytes": stale,
        "staleCount": stale_count,
        "orphanBytes": orphan_bytes,
        "orphanCount": orphans.len(),
        "topArtifacts": flat.into_iter().take(25).collect::<Vec<_>>(),
        "orphans": orphans
    });
    Ok((val, stale, stale_count, reclaimable, orphan_bytes))
}

fn execute_pulse(
    usage_dir: &Path,
    args: &Value,
    actor: &str,
) -> Result<(Value, String), String> {
    record_mcp_heartbeat_throttled(usage_dir, actor, "helm_pulse");
    let scopes: Vec<String> = args
        .get("scopes")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        })
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| {
            vec![
                "health".to_owned(),
                "quota".to_owned(),
                "signals".to_owned(),
                "comm".to_owned(),
            ]
        });
    let has = |name: &str| scopes.iter().any(|s| s == name);
    let range = args.get("range").and_then(Value::as_str).unwrap_or("7d");
    let cwd = args.get("cwd").and_then(Value::as_str);
    let resolved_pid = resolve_optional_workspace_project_id(usage_dir, None, cwd, None).ok().flatten();

    if has("health") || has("signals") {
        refresh_observed_health_signals(usage_dir);
    }

    let sig_store = load_health_signals_store(usage_dir);
    let comm_rev = load_comm_inbox_revision(usage_dir);
    let quota_snap = if has("health") || has("quota") {
        Some(read_quota_overview_readonly(&quota_dir_from_usage_dir(usage_dir)))
    } else {
        None
    };
    let q_alerts = quota_snap.as_ref().map_or(0, |q| q.alerts.len());
    let cursor = format!(
        "s{}-c{}-q{}-{}",
        sig_store.revision,
        comm_rev,
        q_alerts,
        scopes.join(",")
    );

    if let Some(since) = args.get("since").and_then(Value::as_str).map(str::trim) {
        if !since.is_empty() && since == cursor {
            let val = json!({ "ok": true, "unchanged": true, "cursor": cursor });
            let txt = format!("unchanged cursor={cursor}");
            return Ok((val, txt));
        }
    }

    let mut data = Map::new();
    data.insert("version".to_owned(), json!(env!("CARGO_PKG_VERSION")));
    data.insert("cursor".to_owned(), json!(cursor));
    let mut lines = vec![format!("pulse v{} cursor={cursor}", env!("CARGO_PKG_VERSION"))];

    if has("health") {
        let sources = LedgerDb::query_sources_health_readonly(usage_dir);
        let (_, active_sigs) = list_health_signals(usage_dir, false, resolved_pid.as_deref());
        let unread_sigs = active_sigs.iter().filter(|s| !s.acked).count();
        let src_count = sources.get("sourceCount").and_then(Value::as_u64).unwrap_or(0);
        let src_err = sources.get("errorCount").and_then(Value::as_u64).unwrap_or(0);
        data.insert(
            "health".to_owned(),
            json!({
                "activeSignals": active_sigs.len(),
                "unreadSignals": unread_sigs,
                "sourceCount": src_count,
                "sourceErrors": src_err
            }),
        );
        lines.push(format!(
            "health: signals={} unread={} sources={} err={}",
            active_sigs.len(),
            unread_sigs,
            src_count,
            src_err
        ));
    }

    if has("quota") {
        let q = quota_snap.unwrap_or_else(|| read_quota_overview_readonly(&quota_dir_from_usage_dir(usage_dir)));
        let alerts_slim: Vec<Value> = q
            .alerts
            .iter()
            .take(8)
            .map(|a| {
                json!({
                    "alias": a.alias,
                    "provider": a.provider,
                    "severity": a.severity,
                    "remainingPct": a.remaining_pct,
                    "error": a.error_code,
                    "summary": a.summary
                })
            })
            .collect();
        data.insert(
            "quota".to_owned(),
            json!({
                "available": q.available,
                "accounts": q.account_count,
                "lowestPct": q.lowest_remaining_pct,
                "lowCount": q.low_quota_count,
                "errCount": q.error_count,
                "alerts": alerts_slim
            }),
        );
        let min_s = q
            .lowest_remaining_pct
            .map(|v| format!("{v:.1}%"))
            .unwrap_or_else(|| "-".to_owned());
        lines.push(format!(
            "quota: {} acct min={} low={} err={}",
            q.account_count, min_s, q.low_quota_count, q.error_count
        ));
        for a in q.alerts.iter().take(4) {
            lines.push(format!("  ! [{}] {} ({}): {}", a.severity, a.alias, a.provider, a.summary));
        }
    }

    if has("usage") {
        let st = LedgerDb::query_usage_stats_readonly(usage_dir, range);
        let tok = st.get("totalTokens").and_then(Value::as_f64).unwrap_or(0.0);
        let hit = st.get("cacheHitRatePct").and_then(Value::as_f64).unwrap_or(0.0);
        let spike = st.get("spikeRatio24hVs7d").and_then(Value::as_f64).unwrap_or(0.0);
        let is_spike = st.get("isTokenSpike").and_then(Value::as_bool).unwrap_or(false);
        data.insert("usage".to_owned(), st);
        lines.push(format!(
            "usage({range}): {} tok cache={hit:.1}% spike={spike:.2}x{}",
            format_tokens_short(tok),
            if is_spike { " [SPIKE]" } else { "" }
        ));
    }

    if has("sources") {
        let sources = LedgerDb::query_sources_health_readonly(usage_dir);
        let sc = sources.get("sourceCount").and_then(Value::as_u64).unwrap_or(0);
        let ec = sources.get("errorCount").and_then(Value::as_u64).unwrap_or(0);
        data.insert("sources".to_owned(), sources.clone());
        lines.push(format!("sources: total={sc} err={ec}"));
        if let Some(errs) = sources.get("errors").and_then(Value::as_array) {
            for e in errs.iter().take(5) {
                let ag = e.get("agent").and_then(Value::as_str).unwrap_or("?");
                let msg = e.get("error").and_then(Value::as_str).unwrap_or("err");
                lines.push(format!("  ! {ag}: {msg}"));
            }
        }
    }

    if has("signals") {
        let (_, sigs) = list_health_signals(usage_dir, false, resolved_pid.as_deref());
        let compact_sigs: Vec<Value> = sigs
            .iter()
            .take(10)
            .map(|s| {
                json!({
                    "id": s.id,
                    "sev": s.severity,
                    "cat": s.category,
                    "title": s.title,
                    "acked": s.acked
                })
            })
            .collect();
        data.insert("signals".to_owned(), json!(compact_sigs));
        if !sigs.is_empty() {
            lines.push(format!("signals({}):", sigs.len()));
            for s in sigs.iter().take(6) {
                lines.push(format!(
                    "  - [{:?}{}] {} (id={})",
                    s.severity,
                    if s.acked { "/ack" } else { "" },
                    s.title,
                    s.id
                ));
            }
        }
    }

    if has("comm") {
        let (total_unread, unread) =
            load_unread_inbox_for_agent(usage_dir, Some(actor), resolved_pid.as_deref(), 8);
        let compact_msgs: Vec<Value> = unread
            .iter()
            .map(|e| {
                json!({
                    "id": e.id,
                    "title": e.title,
                    "body": e.body.chars().take(180).collect::<String>(),
                    "at": e.created_at
                })
            })
            .collect();
        data.insert(
            "comm".to_owned(),
            json!({ "unread": total_unread, "items": compact_msgs }),
        );
        lines.push(format!("comm: unread={total_unread}"));
        for e in unread.iter().take(4) {
            let snippet: String = e.body.chars().take(100).collect();
            lines.push(format!("  > [{}] {}: {}", e.id, e.title, snippet));
        }
    }

    if has("projects") {
        let projs = discover_registered_projects(usage_dir);
        let items: Vec<Value> = projs
            .iter()
            .take(20)
            .map(|p| {
                json!({
                    "id": p.id,
                    "name": p.name,
                    "branch": p.branch,
                    "root": display_path(&p.root)
                })
            })
            .collect();
        data.insert(
            "projects".to_owned(),
            json!({ "total": projs.len(), "items": items }),
        );
        lines.push(format!("projects({}):", projs.len()));
        for p in projs.iter().take(8) {
            lines.push(format!(
                "  - {} ({}) {}",
                p.name,
                p.branch.as_deref().unwrap_or("-"),
                display_path(&p.root)
            ));
        }
    }

    if has("storage") {
        let (st_val, stale, stale_cnt, reclaim, orphan) =
            scan_storage_raw(usage_dir, "all", None, cwd, None)?;
        data.insert("storage".to_owned(), st_val);
        lines.push(format!(
            "storage(all): reclaim={} stale7d={}({} items) orphan={}",
            format_bytes_short(reclaim),
            format_bytes_short(stale),
            stale_cnt,
            format_bytes_short(orphan)
        ));
    }

    Ok((Value::Object(data), lines.join("\n")))
}

fn execute_query(
    usage_dir: &Path,
    scheduler: &GovernanceScheduler,
    args: &Value,
    actor: &str,
) -> Result<(Value, String), String> {
    record_mcp_heartbeat_throttled(usage_dir, actor, "helm_query");
    let target = args
        .get("target")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let project_id = args.get("project_id").or_else(|| args.get("projectId")).and_then(Value::as_str);
    let cwd = args.get("cwd").and_then(Value::as_str);

    match target.as_str() {
        "sessions" => {
            let q = args.get("query").and_then(Value::as_str);
            let ag = args.get("agent").and_then(Value::as_str);
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(15).clamp(1, 50) as usize;
            let val = LedgerDb::search_sessions_readonly(usage_dir, q, ag, cwd, None, limit);
            let rows = val.get("sessions").and_then(Value::as_array).cloned().unwrap_or_default();
            let total = val.get("totalMatched").and_then(Value::as_u64).unwrap_or(rows.len() as u64);
            let mut lines = vec![format!("sessions({}/{}):", rows.len(), total)];
            for r in &rows {
                let agent = r.get("agent").and_then(Value::as_str).unwrap_or("?");
                let key = r.get("sessionKey").or_else(|| r.get("key")).and_then(Value::as_str).unwrap_or("");
                let title = r.get("title").and_then(Value::as_str).unwrap_or("(untitled)");
                let tok = r.get("totalTokens").and_then(Value::as_f64).unwrap_or(0.0);
                let proj = r.get("project").and_then(Value::as_str).unwrap_or("-");
                let t_short: String = title.chars().take(72).collect();
                lines.push(format!(
                    "- [{agent}] {proj} | {} tok | key={key} | {t_short}",
                    format_tokens_short(tok)
                ));
            }
            Ok((val, lines.join("\n")))
        }
        "session" => {
            let key = args
                .get("session_key")
                .or_else(|| args.get("sessionKey"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if key.is_empty() {
                return Err("SESSION_KEY_REQUIRED".to_owned());
            }
            let val = LedgerDb::get_session_detail_readonly(usage_dir, key);
            let mut lines = vec![format!("session {key}:")];
            if let Some(meta) = val.get("session").and_then(Value::as_object) {
                let ag = meta.get("agent").and_then(Value::as_str).unwrap_or("?");
                let title = meta.get("title").and_then(Value::as_str).unwrap_or("-");
                let tok = meta.get("totalTokens").and_then(Value::as_f64).unwrap_or(0.0);
                lines.push(format!("agent={ag} tok={} title={title}", format_tokens_short(tok)));
            }
            if let Some(turns) = val.get("recentTurns").and_then(Value::as_array) {
                lines.push(format!("turns({}):", turns.len()));
                for t in turns.iter().take(12) {
                    let role = t.get("role").and_then(Value::as_str).unwrap_or("turn");
                    let model = t.get("model").and_then(Value::as_str).unwrap_or("");
                    let tok = t.get("totalTokens").and_then(Value::as_f64).unwrap_or(0.0);
                    let ts = t.get("timestamp").and_then(Value::as_str).unwrap_or("");
                    lines.push(format!("  - {ts} {role} {model} ({} tok)", format_tokens_short(tok)));
                }
            }
            Ok((val, lines.join("\n")))
        }
        "project" => {
            let target_proj = resolve_target(usage_dir, project_id, cwd, None)?;
            let state = scheduler.inspect_state(
                usage_dir,
                &target_proj.id,
                &target_proj.worktree_id,
                &target_proj.worktree_path,
            );
            let changes = collect_worktree_changes(&target_proj.worktree_path, None);
            let hot_alerts = hot_alerts_for_context(usage_dir, Some(&target_proj.id), 3);
            let val = json!({
                "project": {
                    "id": target_proj.id,
                    "name": target_proj.name,
                    "root": display_path(&target_proj.worktree_path),
                    "branch": state.branch,
                    "headSha": state.head_sha,
                    "dirtyCount": changes.changed_files.len(),
                },
                "protectedPaths": state.policy.protected_paths,
                "liveViolations": state.live_violations,
                "hotAlerts": hot_alerts
            });
            let mut lines = vec![format!(
                "project {} ({}) dirty={} violations={} alerts={}",
                target_proj.name,
                state.branch.as_deref().unwrap_or("-"),
                changes.changed_files.len(),
                state.live_violations.len(),
                hot_alerts.unread_count
            )];
            lines.push(format!("root: {}", display_path(&target_proj.worktree_path)));
            if !state.policy.protected_paths.is_empty() {
                lines.push(format!("protected: {}", state.policy.protected_paths.join(", ")));
            }
            for v in state.live_violations.iter().take(6) {
                lines.push(format!("  ! violation: {} ({:?})", v.path, v.reason));
            }
            for a in hot_alerts.alerts.iter().take(3) {
                lines.push(format!("  ! alert: {}", a.title));
            }
            Ok((val, lines.join("\n")))
        }
        "storage" => {
            let scope = args.get("scope").and_then(Value::as_str).unwrap_or("all");
            let (val, stale, stale_cnt, reclaim, orphan) =
                scan_storage_raw(usage_dir, scope, project_id, cwd, None)?;
            let total = val.get("totalBytes").and_then(Value::as_u64).unwrap_or(0);
            let mut lines = vec![format!(
                "storage({scope}): total={} reclaim={} stale7d={}({stale_cnt}) orphan={}",
                format_bytes_short(total),
                format_bytes_short(reclaim),
                format_bytes_short(stale),
                format_bytes_short(orphan)
            )];
            if let Some(arr) = val.get("topArtifacts").and_then(Value::as_array) {
                for a in arr.iter().take(15) {
                    let proj = a.get("project").and_then(Value::as_str).unwrap_or("-");
                    let path = a.get("path").and_then(Value::as_str).unwrap_or("-");
                    let b = a.get("bytes").and_then(Value::as_u64).unwrap_or(0);
                    let days = a.get("idleDays").and_then(Value::as_u64).unwrap_or(0);
                    let in_use = a.get("inUse").and_then(Value::as_bool).unwrap_or(false);
                    lines.push(format!(
                        "- {} | {}d | {proj}/{path}{}",
                        format_bytes_short(b),
                        days,
                        if in_use { " [in-use]" } else { "" }
                    ));
                }
            }
            Ok((val, lines.join("\n")))
        }
        _ => Err(format!("INVALID_QUERY_TARGET:{target}")),
    }
}

fn execute_guard(
    usage_dir: &Path,
    scheduler: &GovernanceScheduler,
    args: &Value,
    actor: &str,
) -> Result<(Value, String), String> {
    record_mcp_heartbeat_throttled(usage_dir, actor, "helm_guard");
    let op = args
        .get("op")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let project_id = args.get("project_id").or_else(|| args.get("projectId")).and_then(Value::as_str);
    let cwd = args.get("cwd").and_then(Value::as_str);
    let target = resolve_target(usage_dir, project_id, cwd, None)?;

    match op.as_str() {
        "paths" => {
            let paths: Vec<(String, String)> = args
                .get("paths")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(|p| (p.replace('\\', "/"), "planned".to_owned()))
                        .collect()
                })
                .unwrap_or_default();
            let policy = load_policy_effective(usage_dir, &target.id, &target.worktree_path);
            let contract = load_contract(usage_dir, &target.id, &target.worktree_id);
            let approvals = load_approvals(usage_dir, &target.id);
            let eval = evaluate_violations_with_approvals(
                &target.worktree_path,
                &target.worktree_id,
                &paths,
                &policy,
                contract.as_ref(),
                &approvals,
            );
            let allowed = eval.active.is_empty();
            let val = json!({
                "allowed": allowed,
                "violations": eval.active,
                "approved": eval.approved,
                "protectedPaths": policy.protected_paths
            });
            let txt = if allowed {
                format!("paths({}): ALLOWED ({} checked)", target.name, paths.len())
            } else {
                let mut lines = vec![format!(
                    "paths({}): BLOCKED ({} violations)",
                    target.name,
                    eval.active.len()
                )];
                for v in eval.active.iter().take(10) {
                    lines.push(format!("- {} ({:?})", v.path, v.reason));
                }
                lines.join("\n")
            };
            Ok((val, txt))
        }
        "checks" => {
            let mut entry = if let Some(cid) =
                args.get("check_id").or_else(|| args.get("checkId")).and_then(Value::as_str)
            {
                scheduler.run_single_check(
                    usage_dir,
                    &target.id,
                    &target.worktree_id,
                    &target.worktree_path,
                    cid,
                )?
            } else {
                let tier = match args.get("tier").and_then(Value::as_str).unwrap_or("quick") {
                    "pre_commit" | "pre-commit" => GateTier::PreCommit,
                    "full" => GateTier::Full,
                    _ => GateTier::Quick,
                };
                scheduler.run_gates(
                    usage_dir,
                    &target.id,
                    &target.worktree_id,
                    &target.worktree_path,
                    tier,
                )?
            };
            let mut pass_cnt = 0usize;
            let mut fail_cnt = 0usize;
            let mut blocked_cnt = 0usize;
            let mut failures = Vec::new();
            for chk in &mut entry.checks {
                chk.raw_output = None;
                match chk.status {
                    GateStatus::Pass | GateStatus::Cached => pass_cnt += 1,
                    GateStatus::Fail => {
                        fail_cnt += 1;
                        failures.push((
                            chk.name.clone(),
                            chk.summary.clone(),
                            chk.diagnostics.iter().take(5).cloned().collect::<Vec<_>>(),
                        ));
                    }
                    GateStatus::Blocked => {
                        blocked_cnt += 1;
                        failures.push((
                            chk.name.clone(),
                            chk.summary.clone(),
                            chk.diagnostics.iter().take(3).cloned().collect::<Vec<_>>(),
                        ));
                    }
                    GateStatus::NotRun => {}
                }
            }
            record_activity(
                usage_dir,
                "mcp",
                actor,
                "run_checks",
                &format!("检查 {}：{}", target.name, entry.verdict_label),
                Some(&target.id),
                None,
                Some(match entry.overall_status {
                    OverallStatus::Pass => "ok",
                    OverallStatus::Partial => "warn",
                    _ => "error",
                }),
            );
            let val = json!({
                "project": target.name,
                "status": entry.overall_status,
                "verdict": entry.verdict_label,
                "pass": pass_cnt,
                "fail": fail_cnt,
                "blocked": blocked_cnt,
                "failures": failures.iter().map(|(n, s, d)| json!({"name": n, "summary": s, "diagnostics": d})).collect::<Vec<_>>()
            });
            let mut lines = vec![format!(
                "checks {}: {:?} | pass={pass_cnt} fail={fail_cnt} blocked={blocked_cnt}",
                target.name, entry.overall_status
            )];
            for (name, summary, diags) in failures.iter().take(6) {
                lines.push(format!("- {name}: {summary}"));
                for d in diags.iter().take(4) {
                    let loc = d
                        .file
                        .as_deref()
                        .map(|f| format!("{f}:{}", d.line.unwrap_or(0)))
                        .unwrap_or_default();
                    lines.push(format!("  * {loc} {}", d.message));
                }
            }
            Ok((val, lines.join("\n")))
        }
        "handoff" => {
            let session_key = args
                .get("session_key")
                .or_else(|| args.get("sessionKey"))
                .and_then(Value::as_str);
            let target_agent = args
                .get("target_agent")
                .or_else(|| args.get("targetAgent"))
                .and_then(Value::as_str);
            let bundle = build_project_handoff_bundle(
                usage_dir,
                &target.id,
                &target.name,
                &target.worktree_id,
                &target.worktree_path,
                session_key,
                target_agent,
                Some(HandoffSections::default()),
                false,
                None,
            )?;
            let md = bundle.markdown.clone();
            let val = serde_json::to_value(bundle).unwrap_or_else(|_| json!({}));
            Ok((val, md))
        }
        _ => Err(format!("INVALID_GUARD_OP:{op}")),
    }
}

fn execute_comm(
    usage_dir: &Path,
    args: &Value,
    actor: &str,
) -> Result<(Value, String), String> {
    let op = args
        .get("op")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let project_id = args.get("project_id").or_else(|| args.get("projectId")).and_then(Value::as_str);
    let cwd = args.get("cwd").and_then(Value::as_str);
    let resolved_pid = resolve_optional_workspace_project_id(usage_dir, project_id, cwd, None)?;

    match op.as_str() {
        "list" => {
            let unread_only = args
                .get("unread_only")
                .or_else(|| args.get("unreadOnly"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20).clamp(1, 100) as usize;
            let agent_filter = args.get("agent").and_then(Value::as_str);
            let rev = load_comm_inbox_revision(usage_dir);
            let (total_unread, unread_items) = load_unread_inbox_for_agent(
                usage_dir,
                agent_filter.or(Some(actor)),
                resolved_pid.as_deref(),
                limit,
            );
            let cursor = format!("c{rev}-u{total_unread}-{}", if unread_only { "u" } else { "a" });
            if let Some(since) = args.get("since").and_then(Value::as_str).map(str::trim) {
                if !since.is_empty() && since == cursor {
                    return Ok((
                        json!({ "ok": true, "unchanged": true, "cursor": cursor }),
                        format!("unchanged cursor={cursor}"),
                    ));
                }
            }
            if unread_only {
                let val = json!({
                    "cursor": cursor,
                    "unread": total_unread,
                    "events": unread_items
                });
                let mut lines = vec![format!("comm unread={total_unread} cursor={cursor}")];
                for e in &unread_items {
                    lines.push(format!("- [{}] {}: {}", e.id, e.title, e.body));
                }
                Ok((val, lines.join("\n")))
            } else {
                let mut snap = build_comm_snapshot(usage_dir, resolved_pid.as_deref(), agent_filter);
                snap.events.truncate(limit);
                let mut lines = vec![format!(
                    "comm events={} unread={} cursor={cursor}",
                    snap.events.len(),
                    total_unread
                )];
                for e in snap.events.iter().take(15) {
                    let snippet: String = e.body.chars().take(110).collect();
                    lines.push(format!("- [{}] {} {}: {}", e.id, e.agent, e.title, snippet));
                }
                let mut val = serde_json::to_value(snap).unwrap_or_else(|_| json!({}));
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("cursor".to_owned(), json!(cursor));
                }
                Ok((val, lines.join("\n")))
            }
        }
        "post" => {
            let body = args.get("body").and_then(Value::as_str).unwrap_or("").trim();
            if body.is_empty() {
                return Err("COMM_BODY_REQUIRED".to_owned());
            }
            let title = args.get("title").and_then(Value::as_str).unwrap_or("同步说明");
            let kind = match args.get("kind").and_then(Value::as_str) {
                Some("sync_write") => CommKind::SyncWrite,
                Some("hot_alert") => CommKind::HotAlert,
                _ => CommKind::AgentReply,
            };
            let links: Vec<CommActionLink> = args
                .get("links")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let (event, revision) = record_comm_event(
                usage_dir,
                RecordCommEventInput {
                    agent: actor.to_owned(),
                    project_id: resolved_pid,
                    project_name: None,
                    direction: CommDirection::AgentToHelm,
                    kind,
                    delivery: DeliveryMode::Inbox,
                    status: CommStatus::Delivered,
                    title: title.to_owned(),
                    body: body.to_owned(),
                    duration_ms: None,
                    links,
                    wire_detail: None,
                    context_tags: Vec::new(),
                },
            )?;
            let txt = format!("posted id={} rev={revision}", event.id);
            Ok((json!({ "ok": true, "id": event.id, "revision": revision }), txt))
        }
        "ack" => {
            let event_ids: Vec<String> = args
                .get("ids")
                .or_else(|| args.get("event_ids"))
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default();
            let signal_ids: Vec<String> = args
                .get("signal_ids")
                .or_else(|| args.get("signalIds"))
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default();
            let resolved = args.get("resolved").and_then(Value::as_bool);
            let ack_agent_filter = args
                .get("agent")
                .and_then(Value::as_str)
                .or(if actor != "mcp-agent" { Some(actor) } else { None });
            let comm_updated = if !event_ids.is_empty() || signal_ids.is_empty() {
                ack_comm_events(usage_dir, ack_agent_filter, &event_ids)?
            } else {
                0
            };
            let mut sig_updated = 0usize;
            for sid in &signal_ids {
                if ack_health_signal(usage_dir, sid, Some(true), resolved).is_ok() {
                    sig_updated += 1;
                }
            }
            let txt = format!("acked comm={comm_updated} signals={sig_updated}");
            Ok((
                json!({ "ok": true, "commUpdated": comm_updated, "signalsUpdated": sig_updated }),
                txt,
            ))
        }
        _ => Err(format!("INVALID_COMM_OP:{op}")),
    }
}

fn record_mcp_comm_telemetry(
    usage_dir: &Path,
    name: &str,
    args: &Value,
    default_agent: Option<&str>,
    elapsed_ms: u32,
    err: Option<&str>,
) {
    if name == "helm_comm" {
        return;
    }
    let actor = args
        .get("agent")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| default_agent.map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or("mcp-agent");
    let raw_pid = args.get("project_id").or_else(|| args.get("projectId")).and_then(Value::as_str);
    let raw_cwd = args.get("cwd").and_then(Value::as_str);
    let project_id = resolve_optional_workspace_project_id(usage_dir, raw_pid, raw_cwd, None)
        .ok()
        .flatten()
        .or_else(|| raw_pid.map(str::to_owned));

    if let Some(err_msg) = err {
        let safe_err = redact_secrets(err_msg);
        let _ = record_comm_event(
            usage_dir,
            RecordCommEventInput {
                agent: actor.to_owned(),
                project_id,
                project_name: None,
                direction: CommDirection::AgentToHelm,
                kind: CommKind::HotAlert,
                delivery: DeliveryMode::Inbox,
                status: CommStatus::Failed,
                title: format!("工具调用异常 · {name}"),
                body: format!("{actor} 调用 {name} 未成功：{safe_err}"),
                duration_ms: Some(elapsed_ms),
                links: Vec::new(),
                wire_detail: Some(json!({ "tool": name, "agent": actor, "ms": elapsed_ms, "error": safe_err })),
                context_tags: vec!["连接异常".to_owned()],
            },
        );
        return;
    }

    let summary = match name {
        "helm_pulse" => format!("{actor} 读取了 Helm 全景状态与健康信号"),
        "helm_query" => format!("{actor} 检索了跨工具会话、项目或空间数据"),
        "helm_guard" => format!("{actor} 执行了零额度护栏校验或交接包生成"),
        _ => return,
    };
    let _ = record_comm_event(
        usage_dir,
        RecordCommEventInput {
            agent: actor.to_owned(),
            project_id,
            project_name: None,
            direction: CommDirection::ReadAggregate,
            kind: CommKind::ReadInfo,
            delivery: DeliveryMode::Inbox,
            status: CommStatus::Delivered,
            title: "读取信息".to_owned(),
            body: summary,
            duration_ms: Some(elapsed_ms),
            links: Vec::new(),
            wire_detail: Some(json!({ "tool": name, "agent": actor, "ms": elapsed_ms })),
            context_tags: Vec::new(),
        },
    );
}

pub(crate) fn execute_tool_formatted(
    usage_dir: &Path,
    scheduler: &GovernanceScheduler,
    name: &str,
    args: &Value,
    default_agent: Option<&str>,
) -> Result<(Value, String), String> {
    let started = std::time::Instant::now();
    let actor = args
        .get("agent")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| default_agent.map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or("mcp-agent");

    let res = match name {
        "helm_pulse" => execute_pulse(usage_dir, args, actor),
        "helm_query" => execute_query(usage_dir, scheduler, args, actor),
        "helm_guard" => execute_guard(usage_dir, scheduler, args, actor),
        "helm_comm" => execute_comm(usage_dir, args, actor),
        _ => Err(format!("UNKNOWN_TOOL:{name}")),
    };
    let elapsed_ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
    let err_opt = res.as_ref().err().map(String::as_str);
    record_mcp_comm_telemetry(usage_dir, name, args, default_agent, elapsed_ms, err_opt);
    res
}

pub(crate) fn execute_tool(
    usage_dir: &Path,
    scheduler: &GovernanceScheduler,
    name: &str,
    args: &Value,
) -> Result<Value, String> {
    execute_tool_formatted(usage_dir, scheduler, name, args, None).map(|(v, _)| strip_empty_json(v))
}

fn read_resource(
    usage_dir: &Path,
    scheduler: &GovernanceScheduler,
    uri: &str,
) -> Result<(String, String), String> {
    match uri {
        "helm://health/live" => {
            let val = execute_tool(
                usage_dir,
                scheduler,
                "helm_pulse",
                &json!({ "scopes": ["health", "quota", "signals"], "format": "json" }),
            )?;
            let text = clamp_output_chars(serde_json::to_string(&val).unwrap_or_default(), DEFAULT_MAX_CHARS);
            Ok(("application/json".to_owned(), text))
        }
        "helm://signals/inbox" => {
            let val = execute_tool(
                usage_dir,
                scheduler,
                "helm_pulse",
                &json!({ "scopes": ["signals"], "format": "json" }),
            )?;
            let text = clamp_output_chars(serde_json::to_string(&val).unwrap_or_default(), DEFAULT_MAX_CHARS);
            Ok(("application/json".to_owned(), text))
        }
        "helm://comm/inbox" => {
            let val = execute_tool(
                usage_dir,
                scheduler,
                "helm_comm",
                &json!({ "op": "list", "limit": 25, "format": "json" }),
            )?;
            let text = clamp_output_chars(serde_json::to_string(&val).unwrap_or_default(), DEFAULT_MAX_CHARS);
            Ok(("application/json".to_owned(), text))
        }
        _ => Err(format!("RESOURCE_NOT_FOUND:{uri}")),
    }
}

#[cfg(test)]
pub fn handle_mcp_request(
    usage_dir: &Path,
    scheduler: &GovernanceScheduler,
    req: &Value,
) -> Option<Value> {
    handle_mcp_request_with_context(usage_dir, scheduler, req, None, None)
}

pub fn handle_mcp_request_with_context(
    usage_dir: &Path,
    scheduler: &GovernanceScheduler,
    req: &Value,
    subscriptions: Option<&Arc<Mutex<HashSet<String>>>>,
    session_agent: Option<&Arc<Mutex<Option<String>>>>,
) -> Option<Value> {
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    if id.is_none() || method.starts_with("notifications/") {
        return None;
    }
    let id = id.unwrap();

    let result: Result<Value, (i32, String)> = match method {
        "initialize" => {
            let inferred_client = params
                .pointer("/clientInfo/name")
                .and_then(Value::as_str)
                .and_then(normalize_mcp_client_agent);
            let active_agent = if let Some(slot) = session_agent {
                if let Ok(mut guard) = slot.lock() {
                    if guard.is_none() {
                        *guard = inferred_client.clone();
                    }
                    guard.clone()
                } else {
                    inferred_client
                }
            } else {
                inferred_client
            };
            record_mcp_heartbeat_throttled(
                usage_dir,
                active_agent.as_deref().unwrap_or("mcp-client"),
                "initialize",
            );
            let requested_version = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2024-11-05");
            Ok(json!({
                "protocolVersion": requested_version,
                "capabilities": {
                    "tools": { "listChanged": false },
                    "resources": { "subscribe": true, "listChanged": false }
                },
                "serverInfo": {
                    "name": "helm",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => {
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let tool_args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            let default_agent = session_agent
                .and_then(|slot| slot.lock().ok().and_then(|g| g.clone()));
            let max_chars = parse_max_chars(&tool_args);
            let as_json = wants_json(&tool_args);
            match execute_tool_formatted(
                usage_dir,
                scheduler,
                tool_name,
                &tool_args,
                default_agent.as_deref(),
            ) {
                Ok((val, compact_text)) => {
                    let text = if as_json {
                        let cleaned = strip_empty_json(val);
                        serde_json::to_string(&cleaned).unwrap_or_else(|_| "{}".to_owned())
                    } else {
                        compact_text
                    };
                    Ok(json!({
                        "content": [{
                            "type": "text",
                            "text": clamp_output_chars(text, max_chars)
                        }],
                        "isError": false
                    }))
                }
                Err(err) => Ok(json!({
                    "content": [{ "type": "text", "text": err }],
                    "isError": true
                })),
            }
        }
        "resources/list" => Ok(json!({ "resources": resource_definitions() })),
        "resources/templates/list" => Ok(json!({ "resourceTemplates": [] })),
        "resources/read" => {
            let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
            match read_resource(usage_dir, scheduler, uri) {
                Ok((mime, text)) => Ok(json!({
                    "contents": [{ "uri": uri, "mimeType": mime, "text": text }]
                })),
                Err(err) => Err((-32002, err)),
            }
        }
        "resources/subscribe" => {
            let uri = params.get("uri").and_then(Value::as_str).unwrap_or("").trim();
            if uri.is_empty() {
                Err((-32602, "RESOURCE_URI_REQUIRED".to_owned()))
            } else {
                if let Some(subs) = subscriptions {
                    if let Ok(mut guard) = subs.lock() {
                        guard.insert(uri.to_owned());
                    }
                }
                Ok(json!({}))
            }
        }
        "resources/unsubscribe" => {
            let uri = params.get("uri").and_then(Value::as_str).unwrap_or("").trim();
            if let Some(subs) = subscriptions {
                if let Ok(mut guard) = subs.lock() {
                    guard.remove(uri);
                }
            }
            Ok(json!({}))
        }
        "prompts/list" => Ok(json!({ "prompts": [] })),
        "prompts/get" => Err((-32602, "PROMPT_NOT_FOUND".to_owned())),
        _ => Err((-32601, format!("Method not found: {method}"))),
    };

    Some(match result {
        Ok(res) => json!({ "jsonrpc": "2.0", "id": id, "result": res }),
        Err((code, msg)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": msg } }),
    })
}

const MAX_MCP_FRAME_BYTES: usize = 4 * 1024 * 1024;
const MAX_MCP_HEADER_LINE_BYTES: usize = 8 * 1024;

fn read_bounded_line<R: BufRead>(reader: &mut R, max_bytes: usize) -> io::Result<Option<Vec<u8>>> {
    let mut out = Vec::new();
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            if out.is_empty() {
                return Ok(None);
            }
            return Ok(Some(out));
        }
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if out.len().saturating_add(take) > max_bytes {
                reader.consume(take);
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "MCP_LINE_TOO_LARGE",
                ));
            }
            out.extend_from_slice(&buf[..take]);
            reader.consume(take);
            return Ok(Some(out));
        }
        let chunk_len = buf.len();
        if out.len().saturating_add(chunk_len) > max_bytes {
            reader.consume(chunk_len);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "MCP_LINE_TOO_LARGE",
            ));
        }
        out.extend_from_slice(buf);
        reader.consume(chunk_len);
    }
}

fn parse_header_kv(line: &str) -> Option<(String, &str)> {
    let (name, value) = line.split_once(':')?;
    let name_trimmed = name.trim();
    if name_trimmed.is_empty()
        || !name_trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return None;
    }
    Some((name_trimmed.to_ascii_lowercase(), value.trim()))
}

fn read_mcp_frame<R: BufRead>(reader: &mut R) -> io::Result<Option<(String, bool)>> {
    loop {
        let Some(line_buf) = read_bounded_line(reader, MAX_MCP_FRAME_BYTES)? else {
            return Ok(None);
        };
        let text = String::from_utf8_lossy(&line_buf);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !trimmed.starts_with('{') && !trimmed.starts_with('[') {
            if let Some((key, val)) = parse_header_kv(trimmed) {
                let mut content_length: Option<usize> = if key == "content-length" {
                    Some(
                        val.parse::<usize>()
                            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "MCP_INVALID_CONTENT_LENGTH"))?,
                    )
                } else {
                    None
                };
                let mut header_count = 1usize;
                loop {
                    let Some(hline) = read_bounded_line(reader, MAX_MCP_HEADER_LINE_BYTES)? else {
                        return Ok(None);
                    };
                    if hline.iter().all(|b| b.is_ascii_whitespace()) {
                        break;
                    }
                    header_count += 1;
                    if header_count > 32 {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "MCP_TOO_MANY_HEADERS",
                        ));
                    }
                    let htext = String::from_utf8_lossy(&hline);
                    if let Some((hk, hv)) = parse_header_kv(htext.trim()) {
                        if hk == "content-length" {
                            content_length = Some(
                                hv.parse::<usize>()
                                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "MCP_INVALID_CONTENT_LENGTH"))?,
                            );
                        }
                    }
                }
                let Some(len) = content_length else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "MCP_MISSING_CONTENT_LENGTH",
                    ));
                };
                if len > MAX_MCP_FRAME_BYTES {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "MCP_FRAME_TOO_LARGE",
                    ));
                }
                let mut body = vec![0u8; len];
                reader.read_exact(&mut body)?;
                return Ok(Some((String::from_utf8_lossy(&body).into_owned(), true)));
            }
        }
        return Ok(Some((trimmed.to_owned(), false)));
    }
}

fn write_mcp_frame(
    out: &mut io::BufWriter<io::Stdout>,
    payload: &Value,
    use_content_length: bool,
) -> io::Result<()> {
    let body = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_owned());
    if use_content_length {
        write!(out, "Content-Length: {}\r\n\r\n{}", body.len(), body)?;
    } else {
        writeln!(out, "{body}")?;
    }
    out.flush()
}

pub fn maybe_run_from_args() -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next()?.as_os_str() != "--mcp-server" {
        return None;
    }
    let mut explicit_dir: Option<PathBuf> = None;
    let mut explicit_agent: Option<String> = None;
    while let Some(arg) = args.next() {
        if arg == "--data-dir" {
            if let Some(p) = args.next() {
                explicit_dir = Some(PathBuf::from(p));
            }
        } else if arg == "--agent" {
            if let Some(a) = args.next() {
                explicit_agent = normalize_mcp_client_agent(&a.to_string_lossy());
            }
        }
    }
    let Some(usage_dir) = explicit_dir.or_else(default_usage_dir) else {
        return Some(ExitCode::FAILURE);
    };
    let scheduler = GovernanceScheduler::default();
    let subscriptions: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
    let session_agent: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(explicit_agent));
    let out_shared = Arc::new(Mutex::new(io::BufWriter::new(io::stdout())));
    let stop_watcher = Arc::new(AtomicBool::new(false));
    let framing_cl = Arc::new(AtomicBool::new(false));

    let watch_dir = usage_dir.clone();
    let watch_subs = subscriptions.clone();
    let watch_out = out_shared.clone();
    let watch_stop = stop_watcher.clone();
    let watch_cl = framing_cl.clone();
    let watcher_handle = std::thread::spawn(move || {
        let mut last_stamp = mesh_data_revision_stamp(&watch_dir);
        let mut last_sig_rev = load_health_signals_store(&watch_dir).revision;
        let mut last_comm_inbox_rev = load_comm_inbox_revision(&watch_dir);
        let mut tick: u64 = 0;
        while !watch_stop.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(500));
            if watch_stop.load(Ordering::Acquire) {
                break;
            }
            tick = tick.wrapping_add(1);
            let active_subs: Vec<String> = watch_subs
                .lock()
                .map(|g| g.iter().cloned().collect())
                .unwrap_or_default();
            if active_subs.is_empty() {
                continue;
            }
            if tick % 30 == 0 {
                refresh_observed_health_signals(&watch_dir);
            }
            if tick % 4 != 0 {
                continue;
            }
            let sig_rev = load_health_signals_store(&watch_dir).revision;
            let sig_changed = sig_rev != last_sig_rev;
            let comm_inbox_rev = load_comm_inbox_revision(&watch_dir);
            let comm_inbox_changed = comm_inbox_rev != last_comm_inbox_rev;
            let stamp = mesh_data_revision_stamp(&watch_dir);
            let mesh_changed = stamp != last_stamp;
            if sig_changed {
                last_sig_rev = sig_rev;
            }
            if comm_inbox_changed {
                last_comm_inbox_rev = comm_inbox_rev;
            }
            if mesh_changed {
                last_stamp = stamp;
            }
            if sig_changed || comm_inbox_changed || mesh_changed {
                let use_cl = watch_cl.load(Ordering::Acquire);
                if let Ok(mut guard) = watch_out.lock() {
                    for uri in &active_subs {
                        let should_notify = if uri == "helm://signals/inbox"
                            || uri == "helm://health/live"
                        {
                            sig_changed
                        } else if uri == "helm://comm/inbox" {
                            comm_inbox_changed
                        } else {
                            mesh_changed
                        };
                        if !should_notify {
                            continue;
                        }
                        let note = json!({
                            "jsonrpc": "2.0",
                            "method": "notifications/resources/updated",
                            "params": { "uri": uri }
                        });
                        if write_mcp_frame(&mut guard, &note, use_cl).is_err() {
                            watch_stop.store(true, Ordering::Release);
                            break;
                        }
                    }
                }
            }
        }
    });

    let stdin = io::stdin();
    let mut reader = io::BufReader::new(stdin.lock());
    loop {
        let frame = match read_mcp_frame(&mut reader) {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(_) => break,
        };
        let (raw, used_cl) = frame;
        if used_cl {
            framing_cl.store(true, Ordering::Release);
        }
        let Ok(req) = serde_json::from_str::<Value>(&raw) else {
            let err = json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "Parse error" } });
            if let Ok(mut guard) = out_shared.lock() {
                let _ = write_mcp_frame(&mut guard, &err, used_cl);
            }
            continue;
        };
        if let Some(resp) = handle_mcp_request_with_context(
            &usage_dir,
            &scheduler,
            &req,
            Some(&subscriptions),
            Some(&session_agent),
        ) {
            let write_err = out_shared
                .lock()
                .map_or(true, |mut guard| write_mcp_frame(&mut guard, &resp, used_cl).is_err());
            if write_err {
                break;
            }
        }
    }
    stop_watcher.store(true, Ordering::Release);
    let _ = watcher_handle.join();
    Some(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn ultra_lean_mcp_schema_and_metadata_budget() {
        let dir = tempdir().unwrap();
        let data = dir.path().join("usage");
        fs::create_dir_all(&data).unwrap();
        let scheduler = GovernanceScheduler::default();

        let init = handle_mcp_request(
            &data,
            &scheduler,
            &json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": { "protocolVersion": "2024-11-05" }
            }),
        )
        .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "helm");
        assert!(init["result"]["capabilities"].get("prompts").is_none());

        let tools_resp = handle_mcp_request(
            &data,
            &scheduler,
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        )
        .unwrap();
        let tools = tools_resp["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 4);
        let serialized_len = serde_json::to_string(&tools_resp["result"]).unwrap().len();
        assert!(
            serialized_len < 2400,
            "tools/list schema must stay ultra-lean (<2400B), got {serialized_len}B"
        );

        let res_resp = handle_mcp_request(
            &data,
            &scheduler,
            &json!({ "jsonrpc": "2.0", "id": 3, "method": "resources/list" }),
        )
        .unwrap();
        assert_eq!(res_resp["result"]["resources"].as_array().unwrap().len(), 3);

        let tmpl = handle_mcp_request(
            &data,
            &scheduler,
            &json!({ "jsonrpc": "2.0", "id": 4, "method": "resources/templates/list" }),
        )
        .unwrap();
        assert!(tmpl["result"]["resourceTemplates"].as_array().unwrap().is_empty());

        let prompts = handle_mcp_request(
            &data,
            &scheduler,
            &json!({ "jsonrpc": "2.0", "id": 5, "method": "prompts/list" }),
        )
        .unwrap();
        assert!(prompts["result"]["prompts"].as_array().unwrap().is_empty());
    }

    #[test]
    fn pulse_batches_compact_short_circuits_with_cursor_and_attributes_client_info() {
        let dir = tempdir().unwrap();
        let data = dir.path().join("usage");
        fs::create_dir_all(&data).unwrap();
        let scheduler = GovernanceScheduler::default();
        let session_agent: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        let _ = handle_mcp_request_with_context(
            &data,
            &scheduler,
            &json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {
                    "protocolVersion": "2024-11-05",
                    "clientInfo": { "name": "Antigravity Desktop", "version": "2.36.0" }
                }
            }),
            None,
            Some(&session_agent),
        );

        let p1 = handle_mcp_request_with_context(
            &data,
            &scheduler,
            &json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "helm_pulse", "arguments": { "scopes": ["health", "quota", "usage", "comm"] } }
            }),
            None,
            Some(&session_agent),
        )
        .unwrap();
        let text1 = p1["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text1.starts_with("pulse v"), "expected compact pulse text: {text1}");
        assert!(text1.len() < 800, "compact pulse too verbose: {}B", text1.len());

        let cursor = text1
            .split("cursor=")
            .nth(1)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .to_owned();

        let p2 = handle_mcp_request_with_context(
            &data,
            &scheduler,
            &json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "helm_pulse",
                    "arguments": { "scopes": ["health", "quota", "usage", "comm"], "since": cursor }
                }
            }),
            None,
            Some(&session_agent),
        )
        .unwrap();
        let text2 = p2["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text2.starts_with("unchanged cursor="));
        assert!(text2.len() < 80);

        let p_json = handle_mcp_request_with_context(
            &data,
            &scheduler,
            &json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "helm_pulse", "arguments": { "scopes": ["health"], "format": "json" } }
            }),
            None,
            Some(&session_agent),
        )
        .unwrap();
        let json_txt = p_json["result"]["content"][0]["text"].as_str().unwrap();
        assert!(!json_txt.contains("\n  "), "JSON must be minified (no pretty indentation)");

        let snap = build_comm_snapshot(&data, None, None);
        assert!(
            snap.events.iter().any(|e| e.agent == "antigravity"),
            "initialize clientInfo must attribute read calls to antigravity"
        );
    }

    #[test]
    fn guard_paths_comm_roundtrip_and_max_chars_cap() {
        let dir = tempdir().unwrap();
        let data = dir.path().join("usage");
        let repo = dir.path().join("demo");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&repo).unwrap();
        let scheduler = GovernanceScheduler::default();

        let blocked = handle_mcp_request(
            &data,
            &scheduler,
            &json!({
                "jsonrpc": "2.0", "id": 10, "method": "tools/call",
                "params": {
                    "name": "helm_guard",
                    "arguments": { "op": "paths", "cwd": repo.to_string_lossy(), "paths": ["AGENTS.md"] }
                }
            }),
        )
        .unwrap();
        assert!(blocked["result"]["content"][0]["text"].as_str().unwrap().contains("BLOCKED"));

        let empty_post = handle_mcp_request(
            &data,
            &scheduler,
            &json!({
                "jsonrpc": "2.0", "id": 11, "method": "tools/call",
                "params": { "name": "helm_comm", "arguments": { "op": "post", "body": "   " } }
            }),
        )
        .unwrap();
        assert_eq!(empty_post["result"]["isError"], true);
        assert_eq!(empty_post["result"]["content"][0]["text"], "COMM_BODY_REQUIRED");

        let posted = handle_mcp_request(
            &data,
            &scheduler,
            &json!({
                "jsonrpc": "2.0", "id": 12, "method": "tools/call",
                "params": { "name": "helm_comm", "arguments": { "op": "post", "title": "复核", "body": "已完成核验" } }
            }),
        )
        .unwrap();
        assert_eq!(posted["result"]["isError"], false);

        let long_text = "x".repeat(1000);
        let capped = clamp_output_chars(long_text, 256);
        assert!(capped.chars().count() <= 256);
        assert!(capped.contains("truncated @256"));
    }

    #[test]
    fn storage_sentinel_emits_and_auto_resolves() {
        let dir = tempdir().unwrap();
        let data = dir.path().join("usage");
        fs::create_dir_all(&data).unwrap();
        sync_storage_sentinel_signal(&data, 2_500_000_000, 4, 3_000_000_000);
        let (_, sigs) = list_health_signals(&data, false, None);
        assert!(sigs.iter().any(|s| s.dedupe_key == "storage:stale:all"));

        sync_storage_sentinel_signal(&data, 100_000_000, 1, 200_000_000);
        let (_, sigs_after) = list_health_signals(&data, false, None);
        assert!(!sigs_after.iter().any(|s| s.dedupe_key == "storage:stale:all"));
    }

    #[test]
    fn comm_ack_without_ids_isolates_by_session_agent() {
        let dir = tempdir().unwrap();
        let data = dir.path().join("usage");
        fs::create_dir_all(&data).unwrap();
        let scheduler = GovernanceScheduler::default();

        let _ = record_comm_event(
            &data,
            RecordCommEventInput {
                agent: "codex".to_owned(),
                project_id: None,
                project_name: None,
                direction: CommDirection::HelmToAgent,
                kind: CommKind::ManualNotice,
                delivery: DeliveryMode::Inbox,
                status: CommStatus::Delivered,
                title: "给 Codex".to_owned(),
                body: "Codex 专属通知".to_owned(),
                duration_ms: None,
                links: Vec::new(),
                wire_detail: None,
                context_tags: Vec::new(),
            },
        );
        let _ = record_comm_event(
            &data,
            RecordCommEventInput {
                agent: "claude".to_owned(),
                project_id: None,
                project_name: None,
                direction: CommDirection::HelmToAgent,
                kind: CommKind::ManualNotice,
                delivery: DeliveryMode::Inbox,
                status: CommStatus::Delivered,
                title: "给 Claude".to_owned(),
                body: "Claude 专属通知".to_owned(),
                duration_ms: None,
                links: Vec::new(),
                wire_detail: None,
                context_tags: Vec::new(),
            },
        );

        let codex_slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(Some("codex".to_owned())));
        let ack_resp = handle_mcp_request_with_context(
            &data,
            &scheduler,
            &json!({
                "jsonrpc": "2.0", "id": 99, "method": "tools/call",
                "params": { "name": "helm_comm", "arguments": { "op": "ack" } }
            }),
            None,
            Some(&codex_slot),
        )
        .unwrap();
        assert_eq!(ack_resp["result"]["isError"], false);

        let (codex_unread, _) = load_unread_inbox_for_agent(&data, Some("codex"), None, 10);
        let (claude_unread, _) = load_unread_inbox_for_agent(&data, Some("claude"), None, 10);
        assert_eq!(codex_unread, 0, "codex own inbox must be acked");
        assert_eq!(claude_unread, 1, "claude inbox must NOT be cleared by codex ack");
    }

    #[test]
    fn framing_supports_both_ndjson_and_content_length() {
        let ndjson = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n";
        let mut r1 = io::BufReader::new(&ndjson[..]);
        let (body1, cl1) = read_mcp_frame(&mut r1).unwrap().unwrap();
        assert!(!cl1);
        assert!(body1.contains("\"ping\""));

        let payload = "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}";
        let framed = format!("Content-Length: {}\r\n\r\n{}", payload.len(), payload);
        let mut r2 = io::BufReader::new(framed.as_bytes());
        let (body2, cl2) = read_mcp_frame(&mut r2).unwrap().unwrap();
        assert!(cl2);
        assert_eq!(body2, payload);
    }
}
