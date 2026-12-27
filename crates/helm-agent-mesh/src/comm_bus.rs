//! Bidirectional Helm <-> Agent communication bus (`mesh/comm_bus.json`).
//!
//! Serves Helm's core positioning ("Helm is NOT an Agent — it is the control & efficiency hub"):
//! - Captures live MCP reads (quietly aggregated within a short window), dual-track check/storage
//!   writes, hot self-diagnostic alerts, human-confirmed pending notices, and manual interventions.
//! - Redacts secrets recursively from every title, body, and `wire_detail` JSON payload before
//!   persistence and before returning snapshots.
//! - Uses cross-process file locks and bounded rolling windows so disk & memory stay flat.

use crate::handoff::redact_secrets;
use crate::health_signals::{HealthSignal, SignalCategory};
use crate::models::now_iso;
use crate::store_io::{
    clamp_str, read_json_bounded, with_file_lock, write_json_atomic, MAX_MESH_JSON_BYTES,
};
use chrono::{DateTime, Local, Timelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

const MAX_COMM_EVENTS: usize = 240;
const MAX_PENDING_NOTICES: usize = 30;
const MAX_BODY_CHARS: usize = 4000;
const MAX_TITLE_CHARS: usize = 200;
const READ_AGGREGATE_WINDOW_SECS: i64 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommDirection {
    AgentToHelm,
    HelmToAgent,
    ReadAggregate,
    ManualNotice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommKind {
    ReadInfo,
    SyncWrite,
    HotAlert,
    ManualNotice,
    AgentReply,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMode {
    #[default]
    Inbox,
    CliTrigger,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CommStatus {
    #[default]
    Delivered,
    Read,
    Failed,
    Queued,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CommActionLink {
    pub label: String,
    /// Whitelisted UI navigation target: "governance" | "storage" | "connect" | "quota" | "git"
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommEvent {
    pub id: String,
    pub created_at: String,
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    pub direction: CommDirection,
    pub kind: CommKind,
    #[serde(default)]
    pub delivery: DeliveryMode,
    #[serde(default)]
    pub status: CommStatus,
    pub title: String,
    pub body: String,
    #[serde(default = "default_one")]
    pub call_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u32>,
    #[serde(default)]
    pub links: Vec<CommActionLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wire_detail: Option<Value>,
    #[serde(default)]
    pub context_tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acked_at: Option<String>,
}

fn default_one() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingNotice {
    pub id: String,
    pub dedupe_key: String,
    pub created_at: String,
    pub updated_at: String,
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub suggested_delivery: DeliveryMode,
    #[serde(default)]
    pub context_tags: Vec<String>,
    pub source_reason: String,
    #[serde(default)]
    pub dismissed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_event_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CommPolicy {
    #[serde(default = "default_true")]
    pub auto_sync_enabled: bool,
    #[serde(default = "default_true")]
    pub auto_alert_governance: bool,
    #[serde(default = "default_true")]
    pub auto_alert_storage: bool,
    #[serde(default = "default_true")]
    pub auto_alert_quota: bool,
    #[serde(default = "default_true")]
    pub auto_draft_dirty_review: bool,
}

fn default_true() -> bool {
    true
}

impl Default for CommPolicy {
    fn default() -> Self {
        Self {
            auto_sync_enabled: true,
            auto_alert_governance: true,
            auto_alert_storage: true,
            auto_alert_quota: true,
            auto_draft_dirty_review: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommPolicyPatch {
    pub auto_sync_enabled: Option<bool>,
    pub auto_alert_governance: Option<bool>,
    pub auto_alert_storage: Option<bool>,
    pub auto_alert_quota: Option<bool>,
    pub auto_draft_dirty_review: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommBusStore {
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub inbox_revision: u64,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub policy: CommPolicy,
    #[serde(default)]
    pub events: Vec<CommEvent>,
    #[serde(default)]
    pub pending_notices: Vec<PendingNotice>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommHourlyBucket {
    pub hour: u32,
    pub label: String,
    pub count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommStatsSnapshot {
    pub total_today: u32,
    pub success_rate_pct: f64,
    pub avg_duration_ms: u32,
    pub reads_today: u32,
    pub sync_writes_today: u32,
    pub alerts_today: u32,
    pub manual_today: u32,
    pub pending_count: usize,
    pub unread_inbox_count: usize,
    pub peak_per_hour: u32,
    pub hourly_buckets: Vec<CommHourlyBucket>,
    pub per_agent_today: BTreeMap<String, u32>,
    pub last_active_at: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommSnapshot {
    pub revision: u64,
    pub updated_at: String,
    pub policy: CommPolicy,
    pub events: Vec<CommEvent>,
    pub pending_notices: Vec<PendingNotice>,
    pub stats: CommStatsSnapshot,
}

#[derive(Debug, Clone)]
pub struct RecordCommEventInput {
    pub agent: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub direction: CommDirection,
    pub kind: CommKind,
    pub delivery: DeliveryMode,
    pub status: CommStatus,
    pub title: String,
    pub body: String,
    pub duration_ms: Option<u32>,
    pub links: Vec<CommActionLink>,
    pub wire_detail: Option<Value>,
    pub context_tags: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct PendingNoticeInput {
    pub dedupe_key: String,
    pub agent: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub title: String,
    pub body: String,
    pub suggested_delivery: DeliveryMode,
    pub context_tags: Vec<String>,
    pub source_reason: String,
}

pub fn comm_bus_path(data_root: &Path) -> PathBuf {
    data_root.join("mesh").join("comm_bus.json")
}

fn is_sensitive_key(key: &str) -> bool {
    let norm = key.to_ascii_lowercase().replace('-', "_");
    norm.contains("token")
        || norm.contains("secret")
        || norm.contains("password")
        || norm.contains("passwd")
        || norm.contains("apikey")
        || norm.contains("api_key")
        || norm.contains("authorization")
        || norm.contains("cookie")
        || norm.contains("credential")
        || norm.contains("private_key")
        || norm.contains("access_key")
}

fn is_outbound_inbox_event(ev: &CommEvent) -> bool {
    matches!(
        ev.direction,
        CommDirection::HelmToAgent | CommDirection::ManualNotice
    )
}

fn is_unread_inbox_event(ev: &CommEvent) -> bool {
    is_outbound_inbox_event(ev) && matches!(ev.status, CommStatus::Delivered | CommStatus::Queued)
}

fn agent_matches_target(event_agent: &str, filter_agent: Option<&str>) -> bool {
    filter_agent.is_none_or(|a| a == "all" || event_agent == a || event_agent == "all")
}

fn project_matches_scope(event_pid: Option<&str>, filter_pid: Option<&str>) -> bool {
    filter_pid.is_none_or(|pid| event_pid.is_none_or(|ep| ep == pid))
}

pub fn load_comm_inbox_revision(data_root: &Path) -> u64 {
    load_comm_store(data_root).inbox_revision
}

/// Deeply redacts any sensitive key or secret-shaped string inside a JSON value.
pub fn redact_json_value(value: &Value, depth: usize) -> Value {
    if depth > 8 {
        return Value::String("[truncated]".to_owned());
    }
    match value {
        Value::String(s) => Value::String(clamp_str(redact_secrets(s), 1200)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .take(40)
                .map(|item| redact_json_value(item, depth + 1))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map.iter().take(48) {
                if is_sensitive_key(k) {
                    out.insert(k.clone(), Value::String("[REDACTED]".to_owned()));
                } else {
                    out.insert(k.clone(), redact_json_value(v, depth + 1));
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn normalize_agent_id(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(40)
        .collect();
    if cleaned.is_empty() {
        "agent".to_owned()
    } else {
        cleaned
    }
}

fn sanitize_links(links: Vec<CommActionLink>) -> Vec<CommActionLink> {
    links
        .into_iter()
        .take(8)
        .filter_map(|l| {
            let target = match l.target.trim().to_ascii_lowercase().as_str() {
                "governance" | "checks" => "governance",
                "storage" | "artifacts" => "storage",
                "connect" | "mcp" => "connect",
                "quota" => "quota",
                "git" => "git",
                _ => return None,
            };
            let label = clamp_str(redact_secrets(l.label.trim()), 80);
            if label.is_empty() {
                return None;
            }
            Some(CommActionLink {
                label,
                target: target.to_owned(),
                detail: l
                    .detail
                    .map(|d| clamp_str(redact_secrets(d.trim()), 160))
                    .filter(|d| !d.is_empty()),
                tone: l.tone.and_then(|t| match t.as_str() {
                    "ok" | "warn" | "error" | "accent" | "neutral" => Some(t),
                    _ => None,
                }),
            })
        })
        .collect()
}

fn sanitize_tags(tags: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in tags.into_iter().take(8) {
        let cleaned = clamp_str(redact_secrets(raw.trim()), 32);
        if !cleaned.is_empty() && seen.insert(cleaned.clone()) {
            out.push(cleaned);
        }
    }
    out
}

fn make_event_id(agent: &str, now: &str, seq: u64) -> String {
    let mut h = Sha256::new();
    h.update(agent.as_bytes());
    h.update(b":");
    h.update(now.as_bytes());
    h.update(b":");
    h.update(seq.to_le_bytes());
    format!("evt-{}", &format!("{:x}", h.finalize())[..10])
}

fn make_notice_id(dedupe_key: &str) -> String {
    let mut h = Sha256::new();
    h.update(dedupe_key.as_bytes());
    format!("ntc-{}", &format!("{:x}", h.finalize())[..10])
}

fn parse_utc(iso: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(iso)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

pub fn load_comm_store(data_root: &Path) -> CommBusStore {
    let path = comm_bus_path(data_root);
    read_json_bounded::<CommBusStore>(&path, MAX_MESH_JSON_BYTES, false)
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// Records a communication event, aggregating quiet consecutive read events from the same agent
/// within a 5-minute window so the feed stays readable and scannable.
pub fn record_comm_event(
    data_root: &Path,
    input: RecordCommEventInput,
) -> Result<(CommEvent, u64), String> {
    let agent = normalize_agent_id(&input.agent);
    let title = clamp_str(redact_secrets(input.title.trim()), MAX_TITLE_CHARS);
    let body = clamp_str(redact_secrets(input.body.trim()), MAX_BODY_CHARS);
    if title.is_empty() && body.is_empty() {
        return Err("COMM_EVENT_EMPTY".to_owned());
    }
    let links = sanitize_links(input.links);
    let context_tags = sanitize_tags(input.context_tags);
    let wire_detail = input.wire_detail.map(|v| redact_json_value(&v, 0));
    let now = now_iso();
    let now_dt = parse_utc(&now).unwrap_or_else(Utc::now);
    let path = comm_bus_path(data_root);

    with_file_lock(&path, || {
        let mut store: CommBusStore =
            read_json_bounded(&path, MAX_MESH_JSON_BYTES, true)?.unwrap_or_default();

        // Merge consecutive quiet read-aggregate events for the same agent + project within 5 minutes.
        if input.kind == CommKind::ReadInfo && input.direction == CommDirection::ReadAggregate {
            if let Some(last) = store.events.first_mut() {
                let same_scope = last.kind == CommKind::ReadInfo
                    && last.direction == CommDirection::ReadAggregate
                    && last.agent == agent
                    && last.project_id == input.project_id;
                let within_window = parse_utc(&last.created_at)
                    .map(|dt| (now_dt - dt).num_seconds().abs() <= READ_AGGREGATE_WINDOW_SECS)
                    .unwrap_or(false);
                if same_scope && within_window {
                    let prev_count = u64::from(last.call_count.max(1));
                    let next_count = prev_count.saturating_add(1);
                    last.call_count = last.call_count.saturating_add(1);
                    last.created_at = now.clone();
                    if !body.is_empty() {
                        last.body = body.clone();
                    }
                    if let Some(ms) = input.duration_ms {
                        last.duration_ms = Some(match last.duration_ms {
                            Some(prev) => {
                                let weighted = u64::from(prev)
                                    .saturating_mul(prev_count)
                                    .saturating_add(u64::from(ms));
                                (weighted / next_count).min(u64::from(u32::MAX)) as u32
                            }
                            None => ms,
                        });
                    }
                    if let Some(detail) = wire_detail.clone() {
                        last.wire_detail = Some(detail);
                    }
                    store.revision = store.revision.saturating_add(1);
                    store.updated_at = now.clone();
                    let updated = last.clone();
                    write_json_atomic(&path, &store)?;
                    return Ok((updated, store.revision));
                }
            }
        }

        store.revision = store.revision.saturating_add(1);
        if matches!(
            input.direction,
            CommDirection::HelmToAgent | CommDirection::ManualNotice
        ) {
            store.inbox_revision = store.inbox_revision.saturating_add(1);
        }
        let event = CommEvent {
            id: make_event_id(&agent, &now, store.revision),
            created_at: now.clone(),
            agent,
            project_id: input.project_id,
            project_name: input
                .project_name
                .map(|n| clamp_str(redact_secrets(n.trim()), 80))
                .filter(|n| !n.is_empty()),
            direction: input.direction,
            kind: input.kind,
            delivery: input.delivery,
            status: input.status,
            title: if title.is_empty() {
                "互联记录".to_owned()
            } else {
                title
            },
            body,
            call_count: 1,
            duration_ms: input.duration_ms,
            links,
            wire_detail,
            context_tags,
            acked_at: None,
        };
        store.events.insert(0, event.clone());
        if store.events.len() > MAX_COMM_EVENTS {
            store.events.truncate(MAX_COMM_EVENTS);
        }
        store.updated_at = now;
        write_json_atomic(&path, &store)?;
        Ok((event, store.revision))
    })
}

/// Inserts or updates a deduplicated pending notice waiting for human review/edit/send.
pub fn upsert_pending_notice(
    data_root: &Path,
    input: PendingNoticeInput,
) -> Result<(PendingNotice, u64), String> {
    let dedupe_key = clamp_str(input.dedupe_key.trim().to_owned(), 160);
    if dedupe_key.is_empty() {
        return Err("NOTICE_DEDUPE_KEY_EMPTY".to_owned());
    }
    let agent = normalize_agent_id(&input.agent);
    let title = clamp_str(redact_secrets(input.title.trim()), MAX_TITLE_CHARS);
    let body = clamp_str(redact_secrets(input.body.trim()), MAX_BODY_CHARS);
    if title.is_empty() || body.is_empty() {
        return Err("NOTICE_CONTENT_EMPTY".to_owned());
    }
    let source_reason = clamp_str(redact_secrets(input.source_reason.trim()), 120);
    let context_tags = sanitize_tags(input.context_tags);
    let now = now_iso();
    let path = comm_bus_path(data_root);

    with_file_lock(&path, || {
        let mut store: CommBusStore =
            read_json_bounded(&path, MAX_MESH_JSON_BYTES, true)?.unwrap_or_default();
        if let Some(existing) = store
            .pending_notices
            .iter_mut()
            .find(|n| n.dedupe_key == dedupe_key)
        {
            if existing.dismissed || existing.sent_event_id.is_some() {
                let copy = existing.clone();
                return Ok((copy, store.revision));
            }
            let changed = existing.title != title
                || existing.body != body
                || existing.source_reason != source_reason
                || existing.context_tags != context_tags;
            if changed {
                existing.title = title;
                existing.body = body;
                existing.source_reason = source_reason;
                existing.context_tags = context_tags;
                existing.updated_at = now.clone();
                store.revision = store.revision.saturating_add(1);
                store.inbox_revision = store.inbox_revision.saturating_add(1);
                store.updated_at = now;
                let copy = existing.clone();
                write_json_atomic(&path, &store)?;
                return Ok((copy, store.revision));
            }
            return Ok((existing.clone(), store.revision));
        }

        let created = PendingNotice {
            id: make_notice_id(&dedupe_key),
            dedupe_key,
            created_at: now.clone(),
            updated_at: now.clone(),
            agent,
            project_id: input.project_id,
            project_name: input
                .project_name
                .map(|n| clamp_str(redact_secrets(n.trim()), 80))
                .filter(|n| !n.is_empty()),
            title,
            body,
            suggested_delivery: input.suggested_delivery,
            context_tags,
            source_reason,
            dismissed: false,
            sent_event_id: None,
        };
        store.pending_notices.insert(0, created.clone());
        if store.pending_notices.len() > MAX_PENDING_NOTICES {
            store.pending_notices.truncate(MAX_PENDING_NOTICES);
        }
        store.revision = store.revision.saturating_add(1);
        store.inbox_revision = store.inbox_revision.saturating_add(1);
        store.updated_at = now;
        write_json_atomic(&path, &store)?;
        Ok((created, store.revision))
    })
}

pub fn dismiss_pending_notice(data_root: &Path, notice_id: &str) -> Result<bool, String> {
    let target = notice_id.trim();
    if target.is_empty() {
        return Err("NOTICE_ID_REQUIRED".to_owned());
    }
    let path = comm_bus_path(data_root);
    let now = now_iso();
    with_file_lock(&path, || {
        let mut store: CommBusStore =
            read_json_bounded(&path, MAX_MESH_JSON_BYTES, true)?.unwrap_or_default();
        let Some(notice) = store.pending_notices.iter_mut().find(|n| n.id == target) else {
            return Ok(false);
        };
        if !notice.dismissed {
            notice.dismissed = true;
            notice.updated_at = now.clone();
            store.revision = store.revision.saturating_add(1);
            store.inbox_revision = store.inbox_revision.saturating_add(1);
            store.updated_at = now;
            write_json_atomic(&path, &store)?;
        }
        Ok(true)
    })
}

pub fn mark_pending_notice_sent(
    data_root: &Path,
    notice_id: &str,
    event_id: &str,
) -> Result<bool, String> {
    let target = notice_id.trim();
    if target.is_empty() {
        return Ok(false);
    }
    let path = comm_bus_path(data_root);
    let now = now_iso();
    with_file_lock(&path, || {
        let mut store: CommBusStore =
            read_json_bounded(&path, MAX_MESH_JSON_BYTES, true)?.unwrap_or_default();
        let Some(notice) = store.pending_notices.iter_mut().find(|n| n.id == target) else {
            return Ok(false);
        };
        notice.sent_event_id = Some(event_id.to_owned());
        notice.updated_at = now.clone();
        store.revision = store.revision.saturating_add(1);
        store.inbox_revision = store.inbox_revision.saturating_add(1);
        store.updated_at = now;
        write_json_atomic(&path, &store)?;
        Ok(true)
    })
}

pub fn ack_comm_events(
    data_root: &Path,
    agent: Option<&str>,
    event_ids: &[String],
) -> Result<usize, String> {
    let path = comm_bus_path(data_root);
    let now = now_iso();
    let norm_agent = agent.map(normalize_agent_id);
    let id_set: HashSet<&str> = event_ids.iter().map(String::as_str).collect();
    with_file_lock(&path, || {
        let mut store: CommBusStore =
            read_json_bounded(&path, MAX_MESH_JSON_BYTES, true)?.unwrap_or_default();
        let mut updated = 0usize;
        for ev in &mut store.events {
            if !is_unread_inbox_event(ev) {
                continue;
            }
            let match_agent = agent_matches_target(&ev.agent, norm_agent.as_deref());
            let match_id = id_set.is_empty() || id_set.contains(ev.id.as_str());
            if match_agent && match_id {
                ev.status = CommStatus::Read;
                ev.acked_at = Some(now.clone());
                updated += 1;
            }
        }
        if updated > 0 {
            store.revision = store.revision.saturating_add(1);
            store.inbox_revision = store.inbox_revision.saturating_add(1);
            store.updated_at = now;
            write_json_atomic(&path, &store)?;
        }
        Ok(updated)
    })
}

pub fn update_comm_policy(data_root: &Path, patch: CommPolicyPatch) -> Result<CommPolicy, String> {
    let path = comm_bus_path(data_root);
    let now = now_iso();
    with_file_lock(&path, || {
        let mut store: CommBusStore =
            read_json_bounded(&path, MAX_MESH_JSON_BYTES, true)?.unwrap_or_default();
        if let Some(v) = patch.auto_sync_enabled {
            store.policy.auto_sync_enabled = v;
        }
        if let Some(v) = patch.auto_alert_governance {
            store.policy.auto_alert_governance = v;
        }
        if let Some(v) = patch.auto_alert_storage {
            store.policy.auto_alert_storage = v;
        }
        if let Some(v) = patch.auto_alert_quota {
            store.policy.auto_alert_quota = v;
        }
        if let Some(v) = patch.auto_draft_dirty_review {
            store.policy.auto_draft_dirty_review = v;
        }
        store.revision = store.revision.saturating_add(1);
        store.updated_at = now;
        let out = store.policy.clone();
        write_json_atomic(&path, &store)?;
        Ok(out)
    })
}

/// Projects active health signals into deduplicated pending notices inside a single file-lock
/// transaction when auto-sync policy allows. Uses stable `signal:{sig.id}` dedupe keys so
/// dismissed or sent notices never re-appear when `occurrence_count` ticks up.
pub fn sync_pending_notices_from_signals(
    data_root: &Path,
    signals: &[HealthSignal],
    default_agent: &str,
) -> usize {
    let active: Vec<&HealthSignal> = signals
        .iter()
        .filter(|s| !s.resolved && !s.acked)
        .take(6)
        .collect();
    if active.is_empty() {
        return 0;
    }
    let path = comm_bus_path(data_root);
    let norm_agent = normalize_agent_id(default_agent);
    let now = now_iso();
    with_file_lock(&path, || {
        let mut store: CommBusStore =
            read_json_bounded(&path, MAX_MESH_JSON_BYTES, true)?.unwrap_or_default();
        if !store.policy.auto_sync_enabled {
            return Ok(0usize);
        }
        let mut created = 0usize;
        let mut dirty = false;
        for sig in active {
            let allowed = match sig.category {
                SignalCategory::GovernanceAlert => store.policy.auto_alert_governance,
                SignalCategory::StorageAlert => store.policy.auto_alert_storage,
                SignalCategory::QuotaAlert | SignalCategory::CostSpike => store.policy.auto_alert_quota,
                SignalCategory::AppFault => true,
            };
            if !allowed {
                continue;
            }
            let tag = match sig.category {
                SignalCategory::GovernanceAlert => "代码检查",
                SignalCategory::StorageAlert => "空间发现",
                SignalCategory::QuotaAlert => "额度状态",
                SignalCategory::CostSpike => "用量异常",
                SignalCategory::AppFault => "连接异常",
            };
            let dedupe_key = clamp_str(format!("signal:{}", sig.id), 160);
            let title = clamp_str(redact_secrets(sig.title.trim()), MAX_TITLE_CHARS);
            let body = clamp_str(
                redact_secrets(&format!(
                    "{}。{}",
                    sig.summary.trim_end_matches('。'),
                    sig.suggested_action
                        .as_deref()
                        .unwrap_or("请先只读核查原因，处理前先征求确认")
                )),
                MAX_BODY_CHARS,
            );
            if title.is_empty() || body.is_empty() {
                continue;
            }
            let source_reason = format!("检测到{}", tag);
            let context_tags = vec![tag.to_owned()];

            if let Some(existing) = store
                .pending_notices
                .iter_mut()
                .find(|n| n.dedupe_key == dedupe_key)
            {
                if existing.dismissed || existing.sent_event_id.is_some() {
                    continue;
                }
                if existing.title != title
                    || existing.body != body
                    || existing.source_reason != source_reason
                {
                    existing.title = title;
                    existing.body = body;
                    existing.source_reason = source_reason;
                    existing.context_tags = context_tags;
                    existing.updated_at = now.clone();
                    dirty = true;
                }
                continue;
            }

            store.pending_notices.insert(
                0,
                PendingNotice {
                    id: make_notice_id(&dedupe_key),
                    dedupe_key,
                    created_at: now.clone(),
                    updated_at: now.clone(),
                    agent: norm_agent.clone(),
                    project_id: sig.project_id.clone(),
                    project_name: None,
                    title,
                    body,
                    suggested_delivery: DeliveryMode::Inbox,
                    context_tags,
                    source_reason,
                    dismissed: false,
                    sent_event_id: None,
                },
            );
            created += 1;
            dirty = true;
        }

        if dirty {
            if store.pending_notices.len() > MAX_PENDING_NOTICES {
                store.pending_notices.truncate(MAX_PENDING_NOTICES);
            }
            store.revision = store.revision.saturating_add(1);
            store.inbox_revision = store.inbox_revision.saturating_add(1);
            store.updated_at = now;
            write_json_atomic(&path, &store)?;
        }
        Ok(created)
    })
    .unwrap_or(0)
}

/// Prepares a deduplicated human-confirmable read-only review draft when the focused project's
/// working tree has uncommitted changes and `policy.auto_draft_dirty_review` is enabled.
pub fn sync_dirty_workspace_pending_notice(
    data_root: &Path,
    project_id: &str,
    project_name: &str,
    dirty_count: usize,
    dirty_fingerprint: &str,
    default_agent: &str,
) -> bool {
    let fp = dirty_fingerprint.trim();
    if dirty_count == 0 || fp.is_empty() || project_id.trim().is_empty() {
        return false;
    }
    let path = comm_bus_path(data_root);
    let norm_agent = normalize_agent_id(default_agent);
    let fp_short: String = fp.chars().take(12).collect();
    let dedupe_key = clamp_str(format!("dirty:{project_id}:{fp_short}"), 160);
    let clean_name = clamp_str(redact_secrets(project_name.trim()), 80);
    let title = format!("待确认通知 · 工作区 {dirty_count} 处改动");
    let body = format!(
        "检测到项目「{}」当前有 {} 处未提交改动，已整理变更上下文。请先只读复核代码检查、窄屏与深浅色排版，仅返回结论，修改代码前请先征求确认。",
        if clean_name.is_empty() { project_id } else { clean_name.as_str() },
        dirty_count
    );
    let now = now_iso();
    with_file_lock(&path, || {
        let mut store: CommBusStore =
            read_json_bounded(&path, MAX_MESH_JSON_BYTES, true)?.unwrap_or_default();
        if !store.policy.auto_sync_enabled || !store.policy.auto_draft_dirty_review {
            return Ok(false);
        }
        if store
            .pending_notices
            .iter()
            .any(|n| n.dedupe_key == dedupe_key)
        {
            return Ok(false);
        }
        store.pending_notices.insert(
            0,
            PendingNotice {
                id: make_notice_id(&dedupe_key),
                dedupe_key,
                created_at: now.clone(),
                updated_at: now.clone(),
                agent: norm_agent,
                project_id: Some(project_id.to_owned()),
                project_name: if clean_name.is_empty() { None } else { Some(clean_name) },
                title,
                body,
                suggested_delivery: DeliveryMode::Inbox,
                context_tags: vec!["代码检查".to_owned(), "工作区改动".to_owned()],
                source_reason: format!("工作区 {dirty_count} 处改动"),
                dismissed: false,
                sent_event_id: None,
            },
        );
        if store.pending_notices.len() > MAX_PENDING_NOTICES {
            store.pending_notices.truncate(MAX_PENDING_NOTICES);
        }
        store.revision = store.revision.saturating_add(1);
        store.inbox_revision = store.inbox_revision.saturating_add(1);
        store.updated_at = now;
        write_json_atomic(&path, &store)?;
        Ok(true)
    })
    .unwrap_or(false)
}

/// Returns `(total_matching_unread, bounded_page)` for the target agent and optional project scope.
/// Excludes `CommStatus::Failed` events and respects `limit` up to 100.
pub fn load_unread_inbox_for_agent(
    data_root: &Path,
    agent: Option<&str>,
    project_id: Option<&str>,
    limit: usize,
) -> (usize, Vec<CommEvent>) {
    let norm = agent.map(normalize_agent_id);
    let store = load_comm_store(data_root);
    let mut total_unread = 0usize;
    let mut page = Vec::new();
    let cap = limit.clamp(1, 100);
    for e in store.events {
        if is_unread_inbox_event(&e)
            && agent_matches_target(&e.agent, norm.as_deref())
            && project_matches_scope(e.project_id.as_deref(), project_id)
        {
            total_unread += 1;
            if page.len() < cap {
                page.push(e);
            }
        }
    }
    (total_unread, page)
}

pub fn build_comm_snapshot(
    data_root: &Path,
    project_id: Option<&str>,
    agent_filter: Option<&str>,
) -> CommSnapshot {
    let store = load_comm_store(data_root);
    let norm_agent = agent_filter.map(normalize_agent_id);
    let events: Vec<CommEvent> = store
        .events
        .iter()
        .filter(|e| {
            let match_proj = project_id.is_none_or(|pid| e.project_id.as_deref().is_none_or(|ep| ep == pid));
            let match_agent = norm_agent.as_deref().is_none_or(|a| e.agent == a || e.agent == "all");
            match_proj && match_agent
        })
        .cloned()
        .collect();

    let pending_notices: Vec<PendingNotice> = store
        .pending_notices
        .iter()
        .filter(|n| {
            !n.dismissed
                && n.sent_event_id.is_none()
                && project_id.is_none_or(|pid| n.project_id.as_deref().is_none_or(|np| np == pid))
                && norm_agent.as_deref().is_none_or(|a| n.agent == a || n.agent == "all")
        })
        .cloned()
        .collect();

    let today_local = Local::now().date_naive();
    let mut bucket_counts = [0u32; 12];
    let mut hour_counts = [0u32; 24];
    let mut total_today = 0u32;
    let mut ok_today = 0u32;
    let mut dur_sum = 0u64;
    let mut dur_n = 0u64;
    let mut reads_today = 0u32;
    let mut sync_writes_today = 0u32;
    let mut alerts_today = 0u32;
    let mut manual_today = 0u32;
    let mut unread_inbox_count = 0usize;
    let mut per_agent_today: BTreeMap<String, u32> = BTreeMap::new();
    let mut last_active_at: BTreeMap<String, String> = BTreeMap::new();

    for ev in &events {
        last_active_at
            .entry(ev.agent.clone())
            .or_insert_with(|| ev.created_at.clone());
        if is_unread_inbox_event(ev) {
            unread_inbox_count += 1;
        }
        let weight = ev.call_count.max(1);
        let is_today = parse_utc(&ev.created_at)
            .map(|dt| dt.with_timezone(&Local).date_naive() == today_local)
            .unwrap_or(false);
        if is_today {
            total_today = total_today.saturating_add(weight);
            if ev.status != CommStatus::Failed {
                ok_today = ok_today.saturating_add(weight);
            }
            if let Some(ms) = ev.duration_ms {
                let w64 = u64::from(weight);
                dur_sum = dur_sum.saturating_add(u64::from(ms).saturating_mul(w64));
                dur_n = dur_n.saturating_add(w64);
            }
            match ev.kind {
                CommKind::ReadInfo => reads_today = reads_today.saturating_add(weight),
                CommKind::SyncWrite | CommKind::AgentReply => {
                    sync_writes_today = sync_writes_today.saturating_add(weight)
                }
                CommKind::HotAlert => alerts_today = alerts_today.saturating_add(weight),
                CommKind::ManualNotice => manual_today = manual_today.saturating_add(weight),
            }
            *per_agent_today.entry(ev.agent.clone()).or_insert(0) += weight;
            if let Some(dt) = parse_utc(&ev.created_at) {
                let local_h = (dt.with_timezone(&Local).hour() as usize).min(23);
                hour_counts[local_h] = hour_counts[local_h].saturating_add(weight);
                let slot = (local_h / 2).min(11);
                bucket_counts[slot] = bucket_counts[slot].saturating_add(weight);
            }
        }
    }

    let hourly_buckets: Vec<CommHourlyBucket> = bucket_counts
        .iter()
        .enumerate()
        .map(|(idx, &count)| {
            let hour = (idx * 2) as u32;
            CommHourlyBucket {
                hour,
                label: format!("{hour:02}:00"),
                count,
            }
        })
        .collect();
    let peak_per_hour = hour_counts.iter().copied().max().unwrap_or(0);
    let success_rate_pct = if total_today > 0 {
        ((ok_today as f64 / total_today as f64) * 1000.0).round() / 10.0
    } else {
        100.0
    };
    let avg_duration_ms = if dur_n > 0 {
        (dur_sum / dur_n) as u32
    } else {
        0
    };

    CommSnapshot {
        revision: store.revision,
        updated_at: store.updated_at,
        policy: store.policy,
        events,
        pending_notices: pending_notices.clone(),
        stats: CommStatsSnapshot {
            total_today,
            success_rate_pct,
            avg_duration_ms,
            reads_today,
            sync_writes_today,
            alerts_today,
            manual_today,
            pending_count: pending_notices.len(),
            unread_inbox_count,
            peak_per_hour,
            hourly_buckets,
            per_agent_today,
            last_active_at,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    #[test]
    fn comm_bus_redacts_secrets_and_aggregates_consecutive_reads() {
        let dir = tempdir().unwrap();
        let (e1, _) = record_comm_event(
            dir.path(),
            RecordCommEventInput {
                agent: "codex".to_owned(),
                project_id: Some("p1".to_owned()),
                project_name: Some("helm".to_owned()),
                direction: CommDirection::ReadAggregate,
                kind: CommKind::ReadInfo,
                delivery: DeliveryMode::Inbox,
                status: CommStatus::Delivered,
                title: "读取信息".to_owned(),
                body: "Codex 读取了项目状态".to_owned(),
                duration_ms: Some(12),
                links: vec![],
                wire_detail: Some(json!({
                    "tool": "helm_get_project_context",
                    "apiKey": "sk-live-secret-12345678901234567890",
                    "note": "Authorization: Bearer super_secret_token_abcdef"
                })),
                context_tags: vec![],
            },
        )
        .unwrap();
        assert_eq!(e1.call_count, 1);
        let detail_str = serde_json::to_string(&e1.wire_detail).unwrap();
        assert!(!detail_str.contains("sk-live-secret"));
        assert!(!detail_str.contains("super_secret_token"));

        let (e2, _) = record_comm_event(
            dir.path(),
            RecordCommEventInput {
                agent: "codex".to_owned(),
                project_id: Some("p1".to_owned()),
                project_name: Some("helm".to_owned()),
                direction: CommDirection::ReadAggregate,
                kind: CommKind::ReadInfo,
                delivery: DeliveryMode::Inbox,
                status: CommStatus::Delivered,
                title: "读取信息".to_owned(),
                body: "Codex 读取了项目状态与检查规则".to_owned(),
                duration_ms: Some(16),
                links: vec![],
                wire_detail: Some(json!({ "tool": "helm_check_rule_list" })),
                context_tags: vec![],
            },
        )
        .unwrap();
        assert_eq!(e2.id, e1.id);
        assert_eq!(e2.call_count, 2);
        assert_eq!(e2.duration_ms, Some(14));

        let snap = build_comm_snapshot(dir.path(), Some("p1"), None);
        assert_eq!(snap.events.len(), 1);
        assert_eq!(snap.stats.reads_today, 2);
        assert_eq!(snap.stats.total_today, 2);
    }

    #[test]
    fn comm_bus_pending_notice_lifecycle_and_policy_persistence() {
        let dir = tempdir().unwrap();
        let (n, _) = upsert_pending_notice(
            dir.path(),
            PendingNoticeInput {
                dedupe_key: "dirty:p1:3".to_owned(),
                agent: "codex".to_owned(),
                project_id: Some("p1".to_owned()),
                project_name: Some("helm".to_owned()),
                title: "待确认通知 · 工作区 3 处改动".to_owned(),
                body: "请只读复核窄屏与深浅色排版，不修改代码。".to_owned(),
                suggested_delivery: DeliveryMode::Inbox,
                context_tags: vec!["代码检查".to_owned(), "空间发现".to_owned()],
                source_reason: "工作区 3 处改动".to_owned(),
            },
        )
        .unwrap();
        let snap1 = build_comm_snapshot(dir.path(), Some("p1"), Some("codex"));
        assert_eq!(snap1.pending_notices.len(), 1);

        assert!(dismiss_pending_notice(dir.path(), &n.id).unwrap());
        let snap2 = build_comm_snapshot(dir.path(), Some("p1"), Some("codex"));
        assert_eq!(snap2.pending_notices.len(), 0);

        let pol = update_comm_policy(
            dir.path(),
            CommPolicyPatch {
                auto_sync_enabled: Some(false),
                auto_alert_quota: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!pol.auto_sync_enabled);
        assert!(!pol.auto_alert_quota);
        assert!(pol.auto_alert_governance);
    }

    #[test]
    fn comm_bus_inbox_ack_updates_unread_count() {
        let dir = tempdir().unwrap();
        let (ev, _) = record_comm_event(
            dir.path(),
            RecordCommEventInput {
                agent: "codex".to_owned(),
                project_id: None,
                project_name: None,
                direction: CommDirection::ManualNotice,
                kind: CommKind::ManualNotice,
                delivery: DeliveryMode::Inbox,
                status: CommStatus::Delivered,
                title: "手动通知".to_owned(),
                body: "请复核右侧概览栏".to_owned(),
                duration_ms: None,
                links: vec![],
                wire_detail: None,
                context_tags: vec!["代码检查".to_owned()],
            },
        )
        .unwrap();
        assert_eq!(load_unread_inbox_for_agent(dir.path(), Some("codex"), None, 10).0, 1);
        assert_eq!(load_unread_inbox_for_agent(dir.path(), None, None, 10).0, 1);
        let acked = ack_comm_events(dir.path(), Some("codex"), &[ev.id]).unwrap();
        assert_eq!(acked, 1);
        assert_eq!(load_unread_inbox_for_agent(dir.path(), Some("codex"), None, 10).0, 0);
    }

    #[test]
    fn comm_bus_signal_dismiss_broadcast_ack_failed_isolation_and_inbox_revision() {
        use crate::health_signals::{HealthSignal, SignalSeverity};
        let dir = tempdir().unwrap();

        // 1. ReadAggregate must NOT bump inbox_revision
        let rev0 = load_comm_inbox_revision(dir.path());
        record_comm_event(
            dir.path(),
            RecordCommEventInput {
                agent: "codex".to_owned(),
                project_id: Some("p1".to_owned()),
                project_name: None,
                direction: CommDirection::ReadAggregate,
                kind: CommKind::ReadInfo,
                delivery: DeliveryMode::Inbox,
                status: CommStatus::Delivered,
                title: "读取信息".to_owned(),
                body: "读状态".to_owned(),
                duration_ms: Some(10),
                links: vec![],
                wire_detail: Some(json!({ "x-api-key": "topsecret", "private-key": "pem" })),
                context_tags: vec![],
            },
        )
        .unwrap();
        assert_eq!(load_comm_inbox_revision(dir.path()), rev0);

        // 2. Stable signal dedupe_key survives occurrence_count changes after dismiss
        let mut sig = HealthSignal {
            id: "sig-quota-1".to_owned(),
            dedupe_key: "quota:low".to_owned(),
            category: SignalCategory::QuotaAlert,
            severity: SignalSeverity::P1,
            title: "额度偏低".to_owned(),
            summary: "剩余不足 15%".to_owned(),
            source: "quota".to_owned(),
            project_id: Some("p1".to_owned()),
            suggested_action: None,
            first_seen_at: now_iso(),
            last_seen_at: now_iso(),
            occurrence_count: 1,
            acked: false,
            resolved: false,
        };
        assert_eq!(sync_pending_notices_from_signals(dir.path(), &[sig.clone()], "codex"), 1);
        assert_eq!(sync_pending_notices_from_signals(dir.path(), &[sig.clone()], "codex"), 0);
        let snap = build_comm_snapshot(dir.path(), Some("p1"), None);
        assert_eq!(snap.pending_notices.len(), 1);
        assert!(dismiss_pending_notice(dir.path(), &snap.pending_notices[0].id).unwrap());

        sig.occurrence_count = 7;
        assert_eq!(sync_pending_notices_from_signals(dir.path(), &[sig], "codex"), 0);
        assert_eq!(build_comm_snapshot(dir.path(), Some("p1"), None).pending_notices.len(), 0);

        // 3. Failed outbound event must NOT count as unread or get acked into Read
        let (failed_ev, _) = record_comm_event(
            dir.path(),
            RecordCommEventInput {
                agent: "codex".to_owned(),
                project_id: Some("p1".to_owned()),
                project_name: None,
                direction: CommDirection::ManualNotice,
                kind: CommKind::ManualNotice,
                delivery: DeliveryMode::CliTrigger,
                status: CommStatus::Failed,
                title: "失败记录".to_owned(),
                body: "触发失败".to_owned(),
                duration_ms: None,
                links: vec![],
                wire_detail: None,
                context_tags: vec![],
            },
        )
        .unwrap();
        assert_eq!(load_unread_inbox_for_agent(dir.path(), Some("codex"), Some("p1"), 10).0, 0);
        assert_eq!(ack_comm_events(dir.path(), Some("codex"), &[failed_ev.id]).unwrap(), 0);

        // 4. Broadcast `all` notice is readable & ackable by `codex`, isolated by project_id, reports total_unread
        for i in 0..3 {
            record_comm_event(
                dir.path(),
                RecordCommEventInput {
                    agent: "all".to_owned(),
                    project_id: Some("p1".to_owned()),
                    project_name: None,
                    direction: CommDirection::ManualNotice,
                    kind: CommKind::ManualNotice,
                    delivery: DeliveryMode::Inbox,
                    status: CommStatus::Delivered,
                    title: format!("广播 {i}"),
                    body: format!("通知内容 {i}"),
                    duration_ms: None,
                    links: vec![],
                    wire_detail: None,
                    context_tags: vec![],
                },
            )
            .unwrap();
        }
        assert!(load_comm_inbox_revision(dir.path()) > rev0);
        let (total_p1, page_p1) = load_unread_inbox_for_agent(dir.path(), Some("codex"), Some("p1"), 2);
        assert_eq!(total_p1, 3);
        assert_eq!(page_p1.len(), 2);
        assert_eq!(load_unread_inbox_for_agent(dir.path(), Some("codex"), Some("p2"), 10).0, 0);
        assert_eq!(ack_comm_events(dir.path(), Some("codex"), &[]).unwrap(), 3);
        assert_eq!(load_unread_inbox_for_agent(dir.path(), Some("codex"), Some("p1"), 10).0, 0);

        // 5. Dirty workspace notice respects auto_draft_dirty_review policy
        assert!(sync_dirty_workspace_pending_notice(dir.path(), "p1", "helm", 3, "fp-abc123", "codex"));
        assert!(!sync_dirty_workspace_pending_notice(dir.path(), "p1", "helm", 3, "fp-abc123", "codex"));
        update_comm_policy(dir.path(), CommPolicyPatch { auto_draft_dirty_review: Some(false), ..Default::default() }).unwrap();
        assert!(!sync_dirty_workspace_pending_notice(dir.path(), "p1", "helm", 4, "fp-def456", "codex"));
    }
}
