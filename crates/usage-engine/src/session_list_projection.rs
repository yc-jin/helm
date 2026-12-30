pub use crate::session_list::SessionAttributionSummary;
use crate::{
    aggregate::KNOWN_FIELDS,
    ledger_db::CompactRecord,
    session_list::{
        self, CachedSessionProjection, InvalidSessionList, SessionDay, SessionList,
        SessionModelStat, SessionRow, ENTRIES, MAX_DAYS, MAX_MODEL_STATS, MAX_SESSIONS,
    },
    session_list_codec::{self, SessionListBytes},
    sessions::{project_name, resume_command},
    store::Store,
    time::now_ms,
    usage_math::{local_day, start_for},
    usage_projection::Calendar,
    valuation::Pricing,
};
use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

const INVALID_SELECTION: &str = "SESSION_SELECTION_INVALID";
const RECENT_PER_AGENT: usize = 5;
const MAX_PACKED_CACHE_ENTRIES: usize = 4;
const RENAME_CACHE_MAX: usize = 512;
const RENAME_CACHE_TTL: Duration = Duration::from_secs(120);

static RENAME_ROOT_CACHE: LazyLock<Mutex<HashMap<String, (Instant, Option<String>)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn clear_rename_root_cache() {
    if let Ok(mut guard) = RENAME_ROOT_CACHE.lock() {
        guard.clear();
    }
}

fn cached_renamed_repo_root(cwd: &str) -> Option<String> {
    let key = cwd.to_ascii_lowercase();
    if let Ok(guard) = RENAME_ROOT_CACHE.lock() {
        if let Some((at, value)) = guard.get(&key) {
            if at.elapsed() < RENAME_CACHE_TTL {
                return value.clone();
            }
        }
    }
    let resolved = project_workspace::resolve_renamed_repo_root(std::path::Path::new(cwd))
        .map(|(canonical, _)| canonical.to_string_lossy().to_string());
    if let Ok(mut guard) = RENAME_ROOT_CACHE.lock() {
        if guard.len() >= RENAME_CACHE_MAX {
            guard.clear();
        }
        guard.insert(key, (Instant::now(), resolved.clone()));
    }
    resolved
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub count: usize,
    pub agents: IndexMap<String, usize>,
    pub date: String,
    pub model: String,
}

fn day_shape(day: &str) -> bool {
    day.len() == 10
        && day.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 4 | 7) {
                byte == b'-'
            } else {
                byte.is_ascii_digit()
            }
        })
}

struct Selection<'a> {
    range: &'a str,
    recent: bool,
    global_recent_limit: Option<usize>,
}

impl<'a> TryFrom<&'a Value> for Selection<'a> {
    type Error = String;

    fn try_from(raw: &'a Value) -> Result<Self, Self::Error> {
        let rejected = || INVALID_SELECTION.to_owned();
        let fields = raw.as_object().ok_or_else(rejected)?;
        if fields
            .keys()
            .any(|key| !matches!(key.as_str(), "range" | "recent"))
        {
            return Err(rejected());
        }
        let range = match fields.get("range") {
            None => "all",
            Some(value) => value
                .as_str()
                .filter(|range| matches!(*range, "today" | "7" | "30" | "all"))
                .ok_or_else(rejected)?,
        };
        let recent = match fields.get("recent") {
            None => false,
            Some(value) => value.as_bool().ok_or_else(rejected)?,
        };
        Ok(Self {
            range,
            recent,
            global_recent_limit: None,
        })
    }
}

fn window(from: &str, to: &str, all: bool, day: &str) -> bool {
    all || (from <= day && day <= to)
}

fn lexical(left: &str, right: &str) -> std::cmp::Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

#[derive(Default, Clone, Copy)]
struct PerfAcc {
    duration_ms: f64,
    duration_records: f64,
    first_token_ms: f64,
    first_token_records: f64,
    e2e_ms: f64,
    e2e_records: f64,
    e2e_output_tokens: f64,
    decode_ms: f64,
    decode_records: f64,
    decode_output_tokens: f64,
}

impl PerfAcc {
    #[inline]
    fn add(
        &mut self,
        duration_ms: Option<f64>,
        first_token_ms: Option<f64>,
        output: Option<f64>,
        conflict: bool,
    ) {
        let Some(dur) = duration_ms
            .filter(|n| n.is_finite() && *n >= 1.0 && *n <= 3_600_000.0 && n.fract() == 0.0)
        else {
            return;
        };
        self.duration_ms += dur;
        self.duration_records += 1.0;
        let ft = first_token_ms
            .filter(|n| n.is_finite() && *n >= 1.0 && *n <= dur && n.fract() == 0.0);
        if let Some(ft) = ft {
            self.first_token_ms += ft;
            self.first_token_records += 1.0;
        }
        if conflict {
            return;
        }
        let Some(out) = output.filter(|n| n.is_finite() && *n >= 100.0) else {
            return;
        };
        if dur >= 1000.0 {
            self.e2e_ms += dur;
            self.e2e_records += 1.0;
            self.e2e_output_tokens += out;
        }
        let Some(ft) = ft else { return };
        if dur - ft < 1000.0 {
            return;
        }
        self.decode_ms += dur - ft;
        self.decode_records += 1.0;
        self.decode_output_tokens += out;
    }

    fn to_map(self) -> Map<String, Value> {
        let mut map = Map::new();
        let pairs: [(&str, f64); 10] = [
            ("durationMs", self.duration_ms),
            ("durationRecords", self.duration_records),
            ("firstTokenMs", self.first_token_ms),
            ("firstTokenRecords", self.first_token_records),
            ("e2eMs", self.e2e_ms),
            ("e2eRecords", self.e2e_records),
            ("e2eOutputTokens", self.e2e_output_tokens),
            ("decodeMs", self.decode_ms),
            ("decodeRecords", self.decode_records),
            ("decodeOutputTokens", self.decode_output_tokens),
        ];
        for (key, val) in pairs {
            if val.is_finite() && val > 0.0 {
                map.insert(key.to_owned(), json!(val));
            }
        }
        map
    }
}

struct DayAcc {
    total_tokens: f64,
    records: f64,
    partial_records: f64,
    priced_tokens: f64,
    bounded_tokens: f64,
    buckets: [Option<f64>; 5],
    estimated_cost_usd: Option<f64>,
    estimated_cost_upper_usd: Option<f64>,
    known: [Option<f64>; 6],
    perf: PerfAcc,
}

impl DayAcc {
    fn new_meta_only() -> Self {
        Self {
            total_tokens: 0.0,
            records: 0.0,
            partial_records: 0.0,
            priced_tokens: 0.0,
            bounded_tokens: 0.0,
            buckets: [None; 5],
            estimated_cost_usd: None,
            estimated_cost_upper_usd: None,
            known: [None; 6],
            perf: PerfAcc::default(),
        }
    }

    fn new_recorded() -> Self {
        Self {
            total_tokens: 0.0,
            records: 0.0,
            partial_records: 0.0,
            priced_tokens: 0.0,
            bounded_tokens: 0.0,
            buckets: [Some(0.0); 5],
            estimated_cost_usd: None,
            estimated_cost_upper_usd: None,
            known: [None; 6],
            perf: PerfAcc::default(),
        }
    }

    #[inline]
    fn add_record(&mut self, record: &CompactRecord, estimate: &crate::usage_projection::FullEstimate) {
        let conflict = record.usage_conflict;
        let total = record.total_tokens;
        self.total_tokens += total;
        self.records += 1.0;
        if record.quality != "measured" || conflict {
            self.partial_records += 1.0;
        }
        let incoming_vals = [
            record.input_uncached,
            record.output,
            record.cache_read,
            record.cache_write,
            record.reasoning,
        ];
        for (idx, incoming) in incoming_vals.into_iter().enumerate() {
            let finite = incoming.filter(|v| v.is_finite());
            self.buckets[idx] = match (self.buckets[idx], finite) {
                (Some(a), Some(b)) if !conflict => Some(a + b),
                _ => None,
            };
            if !conflict {
                if let Some(value) = finite {
                    self.known[idx] = Some(self.known[idx].unwrap_or(0.0) + value);
                }
            }
        }
        if !conflict {
            if let (Some(o), Some(r)) = (
                record.output.filter(|v| v.is_finite()),
                record.reasoning.filter(|v| v.is_finite()),
            ) {
                if r <= o {
                    self.known[5] = Some(self.known[5].unwrap_or(0.0) + (o - r));
                }
            }
        }
        if let Some(lower) = estimate.eval.lower.filter(|v| v.is_finite()) {
            let upper = estimate.eval.upper.filter(|v| v.is_finite()).unwrap_or(0.0);
            self.estimated_cost_usd = Some(self.estimated_cost_usd.unwrap_or(0.0) + lower);
            self.estimated_cost_upper_usd =
                Some(self.estimated_cost_upper_usd.unwrap_or(0.0) + upper);
            self.priced_tokens += total;
            if upper > lower {
                self.bounded_tokens += total;
            }
        }
        self.perf.add(
            record.duration_ms,
            record.first_token_ms,
            record.output,
            conflict,
        );
    }

    fn into_session_day(self, date: String) -> Result<SessionDay, InvalidSessionList> {
        if !crate::time::is_iso_date(&date) {
            return Err(InvalidSessionList);
        }
        let check_req = |v: f64| -> Result<f64, InvalidSessionList> {
            if v.is_finite() && v >= 0.0 {
                Ok(v)
            } else {
                Err(InvalidSessionList)
            }
        };
        let check_opt = |v: Option<f64>| -> Result<Option<f64>, InvalidSessionList> {
            match v {
                None => Ok(None),
                Some(n) if n.is_finite() && n >= 0.0 => Ok(Some(n)),
                Some(_) => Err(InvalidSessionList),
            }
        };
        let mut known_usage = Map::new();
        for (idx, field) in KNOWN_FIELDS.iter().enumerate() {
            if let Some(val) = self.known[idx] {
                if val.is_finite() && val >= 0.0 {
                    known_usage.insert((*field).to_owned(), json!(val));
                }
            }
        }
        Ok(SessionDay {
            date,
            total_tokens: check_req(self.total_tokens)?,
            records: check_req(self.records)?,
            partial_records: check_req(self.partial_records)?,
            priced_tokens: check_req(self.priced_tokens)?,
            bounded_tokens: check_req(self.bounded_tokens)?,
            input_uncached: check_opt(self.buckets[0])?,
            output: check_opt(self.buckets[1])?,
            cache_read: check_opt(self.buckets[2])?,
            cache_write: check_opt(self.buckets[3])?,
            reasoning: check_opt(self.buckets[4])?,
            estimated_cost_usd: check_opt(self.estimated_cost_usd)?,
            estimated_cost_upper_usd: check_opt(self.estimated_cost_upper_usd)?,
            known_usage,
            perf: self.perf.to_map(),
        })
    }
}

struct ModelKeyRef<'a>(&'a str, &'a str);

impl std::hash::Hash for ModelKeyRef<'_> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.hash(state);
        self.1.hash(state);
    }
}

impl indexmap::Equivalent<(String, String)> for ModelKeyRef<'_> {
    fn equivalent(&self, key: &(String, String)) -> bool {
        self.0 == key.0 && self.1 == key.1
    }
}

struct ModelStatAcc {
    provider: String,
    model: String,
    total_tokens: f64,
    records: f64,
    buckets: [Option<f64>; 5],
    estimated_cost_usd: Option<f64>,
    estimated_cost_upper_usd: Option<f64>,
    perf: PerfAcc,
}

struct GroupAcc {
    agent: String,
    start: String,
    end: String,
    entries: IndexSet<String>,
    models: IndexSet<String>,
    days: IndexMap<String, DayAcc>,
    row_perf: PerfAcc,
    model_acc: IndexMap<(String, String), ModelStatAcc>,
    meta_only: bool,
}

impl GroupAcc {
    fn new(agent: String, start: String, end: String, meta_only: bool) -> Self {
        Self {
            agent,
            start,
            end,
            entries: IndexSet::new(),
            models: IndexSet::new(),
            days: IndexMap::new(),
            row_perf: PerfAcc::default(),
            model_acc: IndexMap::new(),
            meta_only,
        }
    }

    #[inline]
    fn ingest_record(
        &mut self,
        record: &CompactRecord,
        pricing: &mut Pricing,
        calendar: &mut Calendar,
        day_filter: Option<(&str, &str)>,
    ) {
        if !record.entry.is_empty() {
            if !self.entries.contains(record.entry.as_str()) {
                self.entries.insert(record.entry.clone());
            }
        }
        if !record.model.is_empty() {
            if !self.models.contains(record.model.as_str()) {
                self.models.insert(record.model.clone());
            }
        }
        let estimate = pricing.estimate_compact(record);
        let conflict = record.usage_conflict;
        self.row_perf.add(
            record.duration_ms,
            record.first_token_ms,
            record.output,
            conflict,
        );
        let prov = if record.provider.is_empty() {
            "unknown"
        } else {
            record.provider.as_str()
        };
        let mdl = if record.model.is_empty() {
            "模型未记录"
        } else {
            record.model.as_str()
        };
        let acc = match self.model_acc.get_mut(&ModelKeyRef(prov, mdl)) {
            Some(existing) => existing,
            None => self
                .model_acc
                .entry((prov.to_owned(), mdl.to_owned()))
                .or_insert_with(|| ModelStatAcc {
                    provider: prov.to_owned(),
                    model: mdl.to_owned(),
                    total_tokens: 0.0,
                    records: 0.0,
                    buckets: [Some(0.0); 5],
                    estimated_cost_usd: None,
                    estimated_cost_upper_usd: None,
                    perf: PerfAcc::default(),
                }),
        };
        acc.total_tokens += record.total_tokens;
        acc.records += 1.0;
        for (slot, incoming) in acc.buckets.iter_mut().zip([
            record.input_uncached,
            record.output,
            record.cache_read,
            record.cache_write,
            record.reasoning,
        ]) {
            let incoming = incoming.filter(|v| v.is_finite());
            *slot = match (*slot, incoming) {
                (Some(a), Some(b)) if !conflict => Some(a + b),
                _ => None,
            };
        }
        if let Some(lower) = estimate.eval.lower.filter(|v| v.is_finite()) {
            let upper = estimate.eval.upper.filter(|v| v.is_finite()).unwrap_or(0.0);
            acc.estimated_cost_usd = Some(acc.estimated_cost_usd.unwrap_or(0.0) + lower);
            acc.estimated_cost_upper_usd =
                Some(acc.estimated_cost_upper_usd.unwrap_or(0.0) + upper);
        }
        acc.perf.add(
            record.duration_ms,
            record.first_token_ms,
            record.output,
            conflict,
        );
        let date = calendar.at_ms(record.ts_ms).0;
        let include_day = match day_filter {
            None => true,
            Some((from, to)) => from <= date.as_str() && date.as_str() <= to,
        };
        if include_day {
            let day_acc = self
                .days
                .entry(date)
                .or_insert_with(DayAcc::new_recorded);
            day_acc.add_record(record, &estimate);
        }
    }
}

fn finalize_groups(
    groups: IndexMap<String, GroupAcc>,
    saved: &Map<String, Value>,
    catalog: &Map<String, Value>,
    calendar: &mut Calendar,
    day_filter: Option<(&str, &str)>,
) -> Result<Vec<(SessionRow, bool)>, String> {
    if groups.len() > MAX_SESSIONS {
        return Err(InvalidSessionList.to_string());
    }
    let mut rows = Vec::with_capacity(groups.len());
    for (key, mut group) in groups {
        if !session_list::valid_key(&key) || !catalog.contains_key(&group.agent) {
            return Err(InvalidSessionList.to_string());
        }
        let start = session_list::valid_time_str(&group.start)
            .ok_or_else(|| InvalidSessionList.to_string())?;
        let end = session_list::valid_time_str(&group.end)
            .ok_or_else(|| InvalidSessionList.to_string())?;

        if group.meta_only {
            let date = calendar.at(&group.start).0;
            let include_day = match day_filter {
                None => true,
                Some((from, to)) => from <= date.as_str() && date.as_str() <= to,
            };
            if include_day {
                group.days.entry(date).or_insert_with(DayAcc::new_meta_only);
            }
        }
        if group.days.len() > MAX_DAYS {
            return Err(InvalidSessionList.to_string());
        }

        let mut raw_entries: Vec<String> = group.entries.into_iter().collect();
        raw_entries.sort_by(|l, r| lexical(l, r));
        let mut entries = Vec::with_capacity(raw_entries.len());
        for raw_entry in raw_entries {
            let normalized = if ENTRIES.contains(&raw_entry.as_str()) {
                raw_entry
            } else {
                "unknown".to_owned()
            };
            if !entries.iter().any(|prev| prev == &normalized) {
                entries.push(normalized);
            }
        }

        let mut raw_models: Vec<String> = group.models.into_iter().collect();
        raw_models.sort_by(|l, r| lexical(l, r));
        let models: Vec<String> = raw_models
            .into_iter()
            .take(24)
            .map(|m| {
                session_list::text_str(&m, 180)
                    .unwrap_or("模型未记录")
                    .to_owned()
            })
            .collect();

        let mut day_pairs: Vec<(String, DayAcc)> = group.days.into_iter().collect();
        day_pairs.sort_by(|(l, _), (r, _)| l.cmp(r));
        let mut days = Vec::with_capacity(day_pairs.len());
        for (date, acc) in day_pairs {
            days.push(
                acc.into_session_day(date)
                    .map_err(|e| e.to_string())?,
            );
        }

        let mut model_stats_vec: Vec<ModelStatAcc> = group.model_acc.into_values().collect();
        if model_stats_vec.len() > MAX_MODEL_STATS {
            return Err(InvalidSessionList.to_string());
        }
        model_stats_vec.sort_by(|left, right| {
            right
                .total_tokens
                .partial_cmp(&left.total_tokens)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| lexical(&left.provider, &right.provider))
                .then_with(|| lexical(&left.model, &right.model))
        });
        let mut model_stats = Vec::with_capacity(model_stats_vec.len());
        for acc in model_stats_vec {
            let check_req = |v: f64| -> Result<f64, String> {
                if v.is_finite() && v >= 0.0 {
                    Ok(v)
                } else {
                    Err(InvalidSessionList.to_string())
                }
            };
            let check_opt = |v: Option<f64>| -> Result<Option<f64>, String> {
                match v {
                    None => Ok(None),
                    Some(n) if n.is_finite() && n >= 0.0 => Ok(Some(n)),
                    Some(_) => Err(InvalidSessionList.to_string()),
                }
            };
            model_stats.push(SessionModelStat {
                provider: session_list::text_str(&acc.provider, 180)
                    .unwrap_or("unknown")
                    .to_owned(),
                model: session_list::text_str(&acc.model, 180)
                    .unwrap_or("模型未记录")
                    .to_owned(),
                total_tokens: check_req(acc.total_tokens)?,
                records: check_req(acc.records)?,
                input_uncached: check_opt(acc.buckets[0])?,
                output: check_opt(acc.buckets[1])?,
                cache_read: check_opt(acc.buckets[2])?,
                cache_write: check_opt(acc.buckets[3])?,
                reasoning: check_opt(acc.buckets[4])?,
                estimated_cost_usd: check_opt(acc.estimated_cost_usd)?,
                estimated_cost_upper_usd: check_opt(acc.estimated_cost_upper_usd)?,
                perf: acc.perf.to_map(),
            });
        }

        let meta = saved
            .get(&key)
            .filter(|meta| meta["agent"] == group.agent)
            .unwrap_or(&Value::Null);
        let raw_parent_key = meta["parentKey"]
            .as_str()
            .filter(|pk| !pk.is_empty() && *pk != key);
        // Break any direct or short cycle (e.g. legacy poisoned parent <-> child pointers).
        let valid_parent_key = raw_parent_key.filter(|pk| {
            let mut cursor = Some(*pk);
            for _ in 0..8 {
                let Some(cur) = cursor else { break };
                if cur == key {
                    return false;
                }
                cursor = saved
                    .get(cur)
                    .filter(|m| m["agent"] == group.agent)
                    .and_then(|m| m["parentKey"].as_str())
                    .filter(|next| !next.is_empty());
            }
            true
        });
        let parent_meta = valid_parent_key
            .and_then(|pk| saved.get(pk))
            .filter(|pm| pm["agent"] == group.agent);
        let raw_cwd = meta["cwd"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                parent_meta
                    .and_then(|pm| pm["cwd"].as_str())
                    .filter(|s| !s.is_empty())
            });
        let remapped_cwd = raw_cwd.and_then(cached_renamed_repo_root);
        let effective_cwd = remapped_cwd.as_deref().or(raw_cwd);
        let project = project_name(effective_cwd);

        let parent_key = valid_parent_key
            .filter(|pk| session_list::valid_key(pk) && *pk != key)
            .map(str::to_owned);
        let is_subagent = meta["isSubagent"].as_bool() == Some(true) || parent_key.is_some();
        let parent_id = if parent_key.is_some() || meta["isSubagent"].as_bool() == Some(true) {
            meta["parentId"]
                .as_str()
                .and_then(|s| session_list::text_str(s, 200))
                .map(str::to_owned)
        } else {
            None
        };
        let subagent_role = if parent_key.is_some() || meta["isSubagent"].as_bool() == Some(true) {
            meta["subagentRole"]
                .as_str()
                .and_then(|s| session_list::text_str(s, 120))
                .map(str::to_owned)
        } else {
            None
        };

        let meta_only = group.meta_only;
        let resumable = resume_command(&group.agent, Some(meta)).is_some();
        rows.push((
            SessionRow {
                key,
                agent: group.agent,
                entries,
                models,
                start,
                end,
                id: meta["id"]
                    .as_str()
                    .and_then(|s| session_list::text_str(s, 200))
                    .map(str::to_owned),
                cwd: effective_cwd
                    .and_then(|s| session_list::text_str(s, 1024))
                    .map(str::to_owned),
                title: meta["title"]
                    .as_str()
                    .and_then(|s| session_list::text_str(s, 200))
                    .map(str::to_owned),
                project: project
                    .as_deref()
                    .and_then(|s| session_list::text_str(s, 260))
                    .map(str::to_owned),
                resumable,
                days,
                perf: group.row_perf.to_map(),
                model_stats,
                is_subagent,
                parent_key,
                parent_id,
                subagent_role,
            },
            meta_only,
        ));
    }
    Ok(rows)
}

fn build_header(
    sequence: &Value,
    timezone: &str,
    today: &str,
    unattributed: &IndexMap<String, IndexMap<String, u64>>,
    catalog: &Map<String, Value>,
    day_filter: Option<(&str, &str)>,
) -> Result<SessionList, String> {
    let seq = if sequence.is_null() {
        0.0
    } else {
        sequence
            .as_f64()
            .filter(|n| n.is_finite() && *n >= 0.0)
            .ok_or_else(|| InvalidSessionList.to_string())?
    };
    let mut unattr_map = Map::new();
    for (agent, days) in unattributed {
        if !catalog.contains_key(agent) {
            continue;
        }
        let mut day_map = Map::new();
        for (date, count) in days {
            if !crate::time::is_iso_date(date) || *count == 0 {
                continue;
            }
            if let Some((from, to)) = day_filter {
                if date.as_str() < from || date.as_str() > to {
                    continue;
                }
            }
            day_map.insert(date.clone(), json!(*count));
        }
        if !day_map.is_empty() {
            unattr_map.insert(agent.clone(), Value::Object(day_map));
        }
    }
    Ok(SessionList {
        schema_version: "SessionListV1".to_owned(),
        sequence: seq,
        timezone: session_list::text_str(timezone, 64)
            .map(str::to_owned)
            .unwrap_or_else(crate::time::system_timezone),
        today: crate::time::is_iso_date(today).then(|| today.to_owned()),
        sessions: Vec::new(),
        unattributed: unattr_map,
    })
}

fn build_full_projection(
    store: &Store,
    mut pricing: Pricing,
    catalog: &Map<String, Value>,
    timezone: &str,
) -> Result<CachedSessionProjection, String> {
    let mut calendar = Calendar::new(timezone);
    let mut groups = IndexMap::<String, GroupAcc>::new();
    let mut unattributed = IndexMap::<String, IndexMap<String, u64>>::new();
    let saved = store.db().all_sessions()?;
    store.db().stream_active_compact(|rec| {
        if let Some(key) = rec.session_key.as_deref().filter(|k| !k.is_empty()) {
            let group = match groups.get_mut(key) {
                Some(existing) => existing,
                None => groups.entry(key.to_owned()).or_insert_with(|| {
                    GroupAcc::new(
                        rec.agent.clone(),
                        rec.timestamp.clone(),
                        rec.timestamp.clone(),
                        false,
                    )
                }),
            };
            if rec.timestamp < group.start {
                group.start = rec.timestamp.clone();
            }
            if rec.timestamp > group.end {
                group.end = rec.timestamp.clone();
            }
            group.ingest_record(&rec, &mut pricing, &mut calendar, None);
        } else {
            let date = calendar.at_ms(rec.ts_ms).0;
            *unattributed
                .entry(rec.agent)
                .or_default()
                .entry(date)
                .or_default() += 1;
        }
    })?;
    for (key, meta) in &saved {
        let Some(stamp) = meta["at"].as_str().filter(|stamp| !stamp.is_empty()) else {
            continue;
        };
        groups.entry(key.clone()).or_insert_with(|| {
            GroupAcc::new(
                meta["agent"].as_str().unwrap_or_default().to_owned(),
                stamp.to_owned(),
                stamp.to_owned(),
                true,
            )
        });
    }
    store.db().shrink_memory();
    let sessions = finalize_groups(groups, &saved, catalog, &mut calendar, None)?;
    Ok(CachedSessionProjection {
        unattributed,
        sessions,
    })
}

fn project_recent_partial(
    store: &Store,
    mut pricing: Pricing,
    catalog: &Map<String, Value>,
    timezone: &str,
    today: &str,
    selection: Selection<'_>,
) -> Result<(SessionList, Vec<SessionRow>), String> {
    let from = start_for(today, selection.range, None);
    let day_filter = (selection.range != "all").then_some((from.as_str(), today));
    let mut calendar = Calendar::new(timezone);
    let mut groups = IndexMap::<String, GroupAcc>::new();
    let mut unattributed = IndexMap::<String, IndexMap<String, u64>>::new();

    if selection.global_recent_limit.is_none() {
        store.db().stream_unattributed_timestamps(|ag, ts_ms| {
            let date = calendar.at_ms(ts_ms).0;
            if window(&from, today, selection.range == "all", &date) {
                *unattributed.entry(ag).or_default().entry(date).or_default() += 1;
            }
        })?;
    }
    for span in store.db().query_session_spans()? {
        groups.insert(
            span.session_key,
            GroupAcc::new(span.agent, span.start, span.end, false),
        );
    }
    if let Some(limit) = selection.global_recent_limit {
        for (key, agent, stamp) in store.db().query_recent_meta_sessions(limit)? {
            groups
                .entry(key)
                .or_insert_with(|| GroupAcc::new(agent, stamp.clone(), stamp, true));
        }
    }
    let mut ordered: Vec<_> = groups.into_iter().collect();
    ordered.sort_by(|(_, left), (_, right)| right.end.cmp(&left.end));
    if let Some(limit) = selection.global_recent_limit {
        groups = ordered.into_iter().take(limit).collect();
    } else {
        let mut counts = HashMap::<String, usize>::new();
        groups = ordered
            .into_iter()
            .filter(|(_, group)| {
                let count = counts.entry(group.agent.clone()).or_default();
                *count += 1;
                *count <= RECENT_PER_AGENT
            })
            .collect();
    }
    let all_selected_keys: Vec<String> = groups.keys().cloned().collect();
    let record_keys: Vec<String> = groups
        .iter()
        .filter(|(_, g)| !g.meta_only)
        .map(|(k, _)| k.clone())
        .collect();
    store
        .db()
        .stream_active_compact_for_sessions(&record_keys, |rec| {
            if let Some(sk) = rec.session_key.as_deref() {
                if let Some(group) = groups.get_mut(sk) {
                    group.ingest_record(&rec, &mut pricing, &mut calendar, day_filter);
                }
            }
        })?;
    let saved = store.db().get_sessions_by_keys(&all_selected_keys)?;
    let header = build_header(
        &store.state["sequence"],
        timezone,
        today,
        &unattributed,
        catalog,
        day_filter,
    )?;
    let rows = finalize_groups(groups, &saved, catalog, &mut calendar, day_filter)?
        .into_iter()
        .map(|(row, _)| row)
        .collect();
    Ok((header, rows))
}

fn slice_from_projection(
    cached: &CachedSessionProjection,
    sequence: &Value,
    timezone: &str,
    today: &str,
    catalog: &Map<String, Value>,
    selection: Selection<'_>,
) -> Result<(SessionList, Vec<SessionRow>), String> {
    let from = start_for(today, selection.range, None);
    let all = selection.range == "all";
    let day_filter = (!all).then_some((from.as_str(), today));
    let header = build_header(
        sequence,
        timezone,
        today,
        &cached.unattributed,
        catalog,
        day_filter,
    )?;

    let indices: Vec<usize> = if selection.recent || selection.global_recent_limit.is_some() {
        let mut order: Vec<usize> = (0..cached.sessions.len())
            .filter(|&idx| selection.global_recent_limit.is_some() || !cached.sessions[idx].1)
            .collect();
        order.sort_by(|&a, &b| cached.sessions[b].0.end.cmp(&cached.sessions[a].0.end));
        if let Some(limit) = selection.global_recent_limit {
            order.truncate(limit);
            order
        } else {
            let mut counts = HashMap::<&str, usize>::new();
            order
                .into_iter()
                .filter(|&idx| {
                    let count = counts
                        .entry(cached.sessions[idx].0.agent.as_str())
                        .or_default();
                    *count += 1;
                    *count <= RECENT_PER_AGENT
                })
                .collect()
        }
    } else {
        (0..cached.sessions.len()).collect()
    };

    let mut rows = Vec::with_capacity(indices.len());
    for idx in indices {
        let mut row = cached.sessions[idx].0.clone();
        if !all {
            row.days
                .retain(|d| window(&from, today, false, d.date.as_str()));
        }
        rows.push(row);
    }
    Ok((header, rows))
}

fn current_local_day() -> (String, String) {
    let timezone = crate::time::normalize_timezone_name(
        iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".to_owned()),
    );
    let today = local_day(&timezone, now_ms());
    (timezone, today)
}

impl Store {
    fn get_or_build_session_projection(
        &mut self,
        timezone: &str,
        catalog: &Map<String, Value>,
    ) -> Result<Arc<CachedSessionProjection>, String> {
        let seq_bits = self.state["sequence"].as_f64().unwrap_or(0.0).to_bits();
        let price_key = self.price_basis_key();
        if let Some(((c_seq, c_pk, c_tz), cached)) = &self.session_projection_cache {
            if *c_seq == seq_bits && c_pk == &price_key && c_tz == timezone {
                return Ok(Arc::clone(cached));
            }
        }
        let pricing = self.current_pricing();
        let built = Arc::new(build_full_projection(self, pricing, catalog, timezone)?);
        self.session_projection_cache = Some((
            (seq_bits, price_key, timezone.to_owned()),
            Arc::clone(&built),
        ));
        Ok(built)
    }

    fn resolve_session_selection_at(
        &mut self,
        selected: Selection<'_>,
        timezone: &str,
        today: &str,
    ) -> Result<(SessionList, Vec<SessionRow>), String> {
        let catalog_val = self.catalog();
        let catalog = catalog_val
            .as_object()
            .ok_or_else(|| InvalidSessionList.to_string())?;

        // Cold `recent` / `mini` reads avoid scanning the full ledger when no full projection is cached.
        if selected.recent || selected.global_recent_limit.is_some() {
            let seq_bits = self.state["sequence"].as_f64().unwrap_or(0.0).to_bits();
            let price_key = self.price_basis_key();
            let cached_hit = self.session_projection_cache.as_ref().and_then(
                |((c_seq, c_pk, c_tz), cached)| {
                    (*c_seq == seq_bits && c_pk == &price_key && c_tz == timezone)
                        .then(|| Arc::clone(cached))
                },
            );
            if let Some(cached) = cached_hit {
                return slice_from_projection(
                    &cached,
                    &self.state["sequence"],
                    timezone,
                    today,
                    catalog,
                    selected,
                );
            }
            let pricing = self.current_pricing();
            return project_recent_partial(self, pricing, catalog, timezone, today, selected);
        }

        let cached = self.get_or_build_session_projection(timezone, catalog)?;
        slice_from_projection(
            &cached,
            &self.state["sequence"],
            timezone,
            today,
            catalog,
            selected,
        )
    }

    pub fn session_summary(&self, selection: &Value) -> Result<SessionSummary, String> {
        let rejected = || INVALID_SELECTION.to_owned();
        let selection = selection.as_object().ok_or_else(rejected)?;
        let option = |key| {
            selection
                .get(key)
                .map(|value| value.as_str().ok_or_else(rejected))
                .transpose()
        };
        let (timezone, today) = current_local_day();
        let date = option("date")?.unwrap_or(&today);
        let selected_agent = option("agent")?.unwrap_or("all");
        let model = option("model")?.unwrap_or("all");
        if !day_shape(date)
            || model.encode_utf16().count() > 180
            || (selected_agent != "all" && self.catalog().get(selected_agent).is_none())
        {
            return Err(rejected());
        }
        // The model filter applies to the session across its lifetime. The date
        // still needs at least one ledger row for that session, of any model.
        let by_agent = self
            .db()
            .query_session_summary(&timezone, date, selected_agent, model)?;
        Ok(SessionSummary {
            count: by_agent.values().sum(),
            agents: by_agent,
            date: date.to_owned(),
            model: model.to_owned(),
        })
    }

    /// Project saved session facts only; never open a transcript or export the raw identity.
    pub fn session_list(&mut self, selection: &Value) -> Result<SessionList, String> {
        let selected = Selection::try_from(selection)?;
        let (timezone, today) = current_local_day();
        let (mut header, rows) = self.resolve_session_selection_at(selected, &timezone, &today)?;
        header.sessions = rows;
        Ok(header)
    }

    /// Fast top-N global recent session projection for compact mini-window cache without scanning all sessions.
    pub fn recent_sessions_for_mini(&mut self, max_sessions: usize) -> Result<SessionList, String> {
        let selected = Selection {
            range: "all",
            recent: false,
            global_recent_limit: Some(max_sessions),
        };
        let (timezone, today) = current_local_day();
        let (mut header, rows) = self.resolve_session_selection_at(selected, &timezone, &today)?;
        header.sessions = rows;
        Ok(header)
    }

    /// Encode projected rows directly with bounded `(sequence, price_key, today, timezone, range, recent)` caching.
    pub fn session_list_packed(&mut self, selection: &Value) -> Result<SessionListBytes, String> {
        let selected = Selection::try_from(selection)?;
        let (timezone, today) = current_local_day();
        let seq_bits = self.state["sequence"].as_f64().unwrap_or(0.0).to_bits();
        let price_key = self.price_basis_key();
        let cache_key = format!(
            "{seq_bits}|{price_key}|{today}|{timezone}|{}|{}",
            selected.range, selected.recent
        );
        if let Some((_, bytes)) = self
            .session_list_packed_cache
            .iter()
            .find(|(k, _)| k == &cache_key)
        {
            return Ok(SessionListBytes {
                schema_version: "SessionListBytesV1",
                session_bytes: (**bytes).clone(),
            });
        }
        let (header, rows) = self.resolve_session_selection_at(selected, &timezone, &today)?;
        let wire = session_list_codec::pack_selected(header, rows)
            .map_err(|error| error.to_string())?;
        if self.session_list_packed_cache.len() >= MAX_PACKED_CACHE_ENTRIES {
            self.session_list_packed_cache.remove(0);
        }
        self.session_list_packed_cache
            .push((cache_key, Arc::new(wire.session_bytes.clone())));
        Ok(wire)
    }

    /// Cached lightweight single-pass aggregation of sessions that carry a `cwd` for project
    /// commit/worktree attribution without constructing full day-by-day `SessionList` rows.
    /// Memoized on `(sequence, price_basis_key)` so repeated board/collaboration calls are O(1).
    pub fn session_attribution_summaries_arc(
        &mut self,
    ) -> Result<std::sync::Arc<Vec<SessionAttributionSummary>>, String> {
        let sequence = self.state["sequence"].as_i64().unwrap_or(0);
        let price_key = self.price_basis_key();
        if let Some(((cached_seq, cached_pk), cached)) = &self.attribution_cache {
            if *cached_seq == sequence && cached_pk == &price_key {
                return Ok(std::sync::Arc::clone(cached));
            }
        }
        let cwd_map = self.db().session_cwd_map()?;
        if cwd_map.is_empty() {
            let empty = std::sync::Arc::new(Vec::new());
            self.attribution_cache = Some(((sequence, price_key), std::sync::Arc::clone(&empty)));
            return Ok(empty);
        }
        let mut pricing = self.current_pricing();
        struct Acc {
            agent: String,
            cwd: String,
            first_model: Option<String>,
            start_ms: i64,
            end_ms: i64,
            tokens: f64,
            cost_usd: f64,
        }
        let mut by_key: HashMap<String, Acc> = HashMap::new();
        self.db().stream_active_compact(|record| {
            let Some(ref key) = record.session_key else {
                return;
            };
            let Some((meta_agent, Some(cwd))) = cwd_map.get(key) else {
                return;
            };
            if cwd.is_empty() || meta_agent != &record.agent {
                return;
            }
            let est = pricing.estimate_compact(&record);
            let cost = est.eval.lower.filter(|v| v.is_finite() && *v > 0.0).unwrap_or(0.0);
            let entry = by_key.entry(key.clone()).or_insert_with(|| Acc {
                agent: record.agent.clone(),
                cwd: cwd.clone(),
                first_model: None,
                start_ms: record.ts_ms,
                end_ms: record.ts_ms,
                tokens: 0.0,
                cost_usd: 0.0,
            });
            if record.ts_ms < entry.start_ms {
                entry.start_ms = record.ts_ms;
            }
            if record.ts_ms > entry.end_ms {
                entry.end_ms = record.ts_ms;
            }
            entry.tokens += record.total_tokens;
            entry.cost_usd += cost;
            if !record.model.is_empty() {
                match &mut entry.first_model {
                    None => entry.first_model = Some(record.model.clone()),
                    Some(cur) if lexical(&record.model, cur) == std::cmp::Ordering::Less => {
                        *cur = record.model.clone();
                    }
                    _ => {}
                }
            }
        })?;
        self.db().shrink_memory();
        let out = std::sync::Arc::new(
            by_key
                .into_iter()
                .map(|(session_key, acc)| SessionAttributionSummary {
                    session_key,
                    agent: acc.agent,
                    model: acc.first_model.unwrap_or_default(),
                    cwd: acc.cwd,
                    start_ms: acc.start_ms,
                    end_ms: acc.end_ms,
                    tokens: acc.tokens.round().max(0.0) as u64,
                    cost_usd: acc.cost_usd,
                })
                .collect(),
        );
        self.attribution_cache = Some(((sequence, price_key), std::sync::Arc::clone(&out)));
        Ok(out)
    }

    pub fn session_attribution_summaries(&mut self) -> Result<Vec<SessionAttributionSummary>, String> {
        let arc = self.session_attribution_summaries_arc()?;
        Ok((*arc).clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_list_codec;
    use tempfile::tempdir;

    fn make_synthetic_store() -> (tempfile::TempDir, Store, String) {
        let dir = tempdir().expect("tempdir");
        let usage = dir.path().join("usage");
        let mut store = Store::new(usage.to_str().unwrap(), &json!({})).expect("store");
        let timezone = crate::time::normalize_timezone_name(
            iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".to_owned()),
        );
        let today = local_day(&timezone, now_ms());
        let mut records = Map::new();
        let mut sessions = Map::new();
        for (idx, (agent, id, ts)) in [
            ("codex", "s-today-1", format!("{today}T10:00:00.000Z")),
            ("claude", "s-today-2", format!("{today}T11:00:00.000Z")),
            ("codex", "s-old-3", "2020-01-05T10:00:00.000Z".to_owned()),
        ]
        .into_iter()
        .enumerate()
        {
            let key = format!("{:064x}", idx + 1);
            let rec_id = format!("rec-{idx}");
            records.insert(
                rec_id.clone(),
                json!({
                    "id": rec_id,
                    "agent": agent,
                    "provider": "openai",
                    "model": "synthetic-unpriced",
                    "entry": "cli",
                    "timestamp": ts,
                    "sessionKey": key,
                    "totalTokens": 100,
                    "inputUncached": 60,
                    "output": 40,
                    "cacheRead": 0,
                    "cacheWrite": 0,
                    "reasoning": 0,
                    "quality": "measured",
                    "durationMs": 2000,
                    "firstTokenMs": 500
                }),
            );
            sessions.insert(
                key,
                json!({
                    "agent": agent,
                    "id": id,
                    "cwd": "E:\\synthetic\\nonexistent-helm-test",
                    "title": format!("Title {idx}")
                }),
            );
        }
        // Add a second record on session 0 with the same (provider, model) to verify ModelKeyRef aggregation.
        let key0 = format!("{:064x}", 1);
        records.insert(
            "rec-0b".to_owned(),
            json!({
                "id": "rec-0b",
                "agent": "codex",
                "provider": "openai",
                "model": "synthetic-unpriced",
                "entry": "cli",
                "timestamp": format!("{today}T10:05:00.000Z"),
                "sessionKey": key0,
                "totalTokens": 50,
                "inputUncached": 30,
                "output": 20,
                "cacheRead": 0,
                "cacheWrite": 0,
                "reasoning": 0,
                "quality": "measured",
                "durationMs": 1500,
                "firstTokenMs": 400
            }),
        );
        store
            .replace_state_for_test(&json!({
                "records": records,
                "duplicateIds": {},
                "sessions": sessions,
                "sequence": 1
            }))
            .expect("seed state");
        (dir, store, today)
    }

    #[test]
    fn session_list_packed_caches_and_invalidates_on_reprice_and_sequence() {
        let (_dir, mut store, _today) = make_synthetic_store();

        let first = store.session_list_packed(&json!({"range": "today"})).expect("first");
        assert!(store.session_projection_cache.is_some());
        assert_eq!(store.session_list_packed_cache.len(), 1);

        let second = store.session_list_packed(&json!({"range": "today"})).expect("cached");
        assert_eq!(first.session_bytes, second.session_bytes);

        let all = store.session_list_packed(&json!({"range": "all"})).expect("all");
        assert_eq!(store.session_list_packed_cache.len(), 2);
        let decoded_today =
            session_list_codec::unpack(first.schema_version, &first.session_bytes).expect("unpack today");
        let decoded_all =
            session_list_codec::unpack(all.schema_version, &all.session_bytes).expect("unpack all");
        assert_eq!(decoded_today.sessions.len(), 3);
        assert_eq!(decoded_all.sessions.len(), 3);
        let today_days: usize = decoded_today.sessions.iter().map(|s| s.days.len()).sum();
        let all_days: usize = decoded_all.sessions.iter().map(|s| s.days.len()).sum();
        assert_eq!(today_days, 2);
        assert_eq!(all_days, 3);
        let key0 = format!("{:064x}", 1);
        let s0 = decoded_all
            .sessions
            .iter()
            .find(|s| s.key == key0)
            .expect("session 0");
        assert_eq!(s0.model_stats.len(), 1);
        assert_eq!(s0.model_stats[0].records, 2.0);
        assert_eq!(s0.model_stats[0].total_tokens, 150.0);
        assert!(decoded_today.sessions[0].days[0].estimated_cost_usd.is_none());
        clear_rename_root_cache();

        // Repricing must invalidate packed & projection caches immediately.
        store
            .set_price(&json!({
                "provider": "openai",
                "model": "synthetic-unpriced",
                "inputUncached": 1.0,
                "output": 2.0,
                "cacheRead": 0.0,
                "cacheWrite": 0.0
            }), false)
            .expect("set price");
        let repriced = store.session_list_packed(&json!({"range": "today"})).expect("repriced");
        let decoded_repriced =
            session_list_codec::unpack(repriced.schema_version, &repriced.session_bytes)
                .expect("unpack repriced");
        assert!(decoded_repriced
            .sessions
            .iter()
            .flat_map(|s| s.days.iter())
            .any(|d| d.estimated_cost_usd.is_some()));

        // Recent query matches active sessions ordered by end descending.
        let recent = store.session_list(&json!({"recent": true})).expect("recent");
        assert_eq!(recent.sessions.len(), 3);
        assert!(recent.sessions[0].end >= recent.sessions[1].end);
    }
}
