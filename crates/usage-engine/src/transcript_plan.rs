use crate::{
    normalize::truthy,
    transcript_changes::antigravity_created_path,
    transcript_events::{array, string, RowEvents},
    transcript_lines::{JsonlReader, LineSpan},
    transcript_model::{Format, ReaderError, TranscriptControl},
    transcript_more,
};
use indexmap::IndexMap;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    ops::ControlFlow,
    path::Path,
};

#[derive(Clone, Copy)]
pub enum Pick {
    Whole,
    Set(usize),
    Header(usize),
    Call(usize),
}

#[derive(Clone, Copy)]
pub struct RowRef {
    pub span: LineSpan,
    pick: Pick,
}

impl RowRef {
    pub fn select(self, raw: &Value) -> &Value {
        match self.pick {
            Pick::Whole => raw,
            Pick::Set(index) => &raw["$set"]["messages"][index],
            Pick::Header(index) => &raw["messages"][index],
            Pick::Call(index) => &raw["tool_calls"][index],
        }
    }
}

#[derive(Default)]
struct Links {
    call: Option<RowRef>,
    written: Option<RowRef>,
    fragments: Vec<LineSpan>,
}

pub struct Plan {
    pub rows: Vec<RowRef>,
    links: HashMap<usize, Links>,
    pub matched: bool,
}

const CALL_CACHE_CAP: usize = 64;
const STREAM_WRITTEN_MEM_CAP: usize = 32 * 1024 * 1024;

fn promote_or_insert_cache(
    call_cache: &mut VecDeque<(LineSpan, Value)>,
    span: LineSpan,
    val: Value,
) -> usize {
    if let Some(pos) = call_cache.iter().position(|(s, _)| *s == span) {
        if pos + 1 < call_cache.len() {
            if let Some(entry) = call_cache.remove(pos) {
                call_cache.push_back(entry);
            }
        }
        return call_cache.len() - 1;
    }
    if call_cache.len() >= CALL_CACHE_CAP {
        call_cache.pop_front();
    }
    call_cache.push_back((span, val));
    call_cache.len() - 1
}

fn read_cached_span(
    reader: &mut JsonlReader,
    span: LineSpan,
    call_cache: &mut VecDeque<(LineSpan, Value)>,
) -> Result<Option<usize>, ReaderError> {
    if let Some(pos) = call_cache.iter().position(|(s, _)| *s == span) {
        if pos + 1 < call_cache.len() {
            if let Some(entry) = call_cache.remove(pos) {
                call_cache.push_back(entry);
            }
        }
        return Ok(Some(call_cache.len() - 1));
    }
    let Some(val) = reader.read_indexed(span)? else {
        return Ok(None);
    };
    Ok(Some(promote_or_insert_cache(call_cache, span, val)))
}

impl Plan {
    pub fn read(
        &self,
        index: usize,
        path: &Path,
        decode_row: impl FnOnce(&Value) -> RowEvents,
        reader: &mut JsonlReader,
        cache: &mut Option<(LineSpan, Value)>,
        call_cache: &mut VecDeque<(LineSpan, Value)>,
        control: &TranscriptControl<'_>,
    ) -> Result<RowEvents, ReaderError> {
        control.check()?;
        let chosen = self.rows.get(index).copied().ok_or(ReaderError::Changed)?;
        if cache.as_ref().is_none_or(|(span, _)| *span != chosen.span) {
            // Retain outgoing line (typically PLANNER_RESPONSE) in LRU so immediately following tool results
            // resolve in O(1) without backward disk seeks or BufReader buffer flushes.
            if let Some((prev_span, prev_val)) = cache.take() {
                promote_or_insert_cache(call_cache, prev_span, prev_val);
            }
            if let Some(pos) = call_cache.iter().position(|(s, _)| *s == chosen.span) {
                let (_, val) = &call_cache[pos];
                *cache = Some((chosen.span, val.clone()));
            } else {
                *cache = Some((
                    chosen.span,
                    reader
                        .read_indexed(chosen.span)?
                        .ok_or(ReaderError::Changed)?,
                ));
            }
        }
        let (_, raw) = cache.as_ref().ok_or(ReaderError::Changed)?;
        let row = chosen.select(raw);
        if matches!(chosen.pick, Pick::Call(_)) {
            return Ok(transcript_more::antigravity_pending(row));
        }
        let Some(links) = self.links.get(&index) else {
            return Ok(decode_row(row));
        };
        let mut read = |reader: &mut JsonlReader, reference: Option<RowRef>| {
            reference
                .map(|reference| -> Result<Value, ReaderError> {
                    if reference.span == chosen.span {
                        Ok(reference.select(raw).to_owned())
                    } else {
                        let pos = read_cached_span(reader, reference.span, call_cache)?
                            .ok_or(ReaderError::Changed)?;
                        Ok(reference.select(&call_cache[pos].1).to_owned())
                    }
                })
                .transpose()
        };
        if !links.fragments.is_empty() {
            let args = &row["message"]["payload"]["function"]["arguments"];
            let mut args = if args.is_null() {
                String::new()
            } else if let Some(text) = args.as_str() {
                text.to_owned()
            } else {
                crate::js_json::stringify(args)
            };
            for span in &links.fragments {
                control.check()?;
                let part = reader.read_indexed(*span)?.ok_or(ReaderError::Changed)?;
                args.push_str(string(&part["message"]["payload"]["arguments_part"]));
            }
            return Ok(transcript_more::kimi(row, Some(&args)));
        }
        let call = read(reader, links.call)?;
        let written = match (links.written, links.call) {
            (Some(written), Some(call_ref))
                if written.span == call_ref.span
                    && matches!((written.pick, call_ref.pick), (Pick::Call(left), Pick::Call(right)) if left == right) =>
            {
                return Ok(transcript_more::antigravity(
                    row,
                    call.as_ref(),
                    call.as_ref(),
                    Some(path),
                ));
            }
            _ => read(reader, links.written)?,
        };
        Ok(transcript_more::antigravity(
            row,
            call.as_ref(),
            written.as_ref(),
            Some(path),
        ))
    }
}

struct Record {
    row: RowRef,
    id: Option<String>,
    parent: Option<String>,
    side: bool,
}

fn branch(records: &[Record]) -> Option<Vec<usize>> {
    let mut keyed = HashMap::new();
    let mut last = None;
    for (index, record) in records.iter().enumerate() {
        if !record.side {
            if let Some(id) = record.id.as_deref() {
                keyed.insert(id, index);
                last = Some(index);
            }
        }
    }
    let mut chain = Vec::new();
    let mut visited = HashSet::new();
    let mut current = last?;
    loop {
        if !visited.insert(current) {
            break;
        }
        chain.push(current);
        let Some(next) = records[current]
            .parent
            .as_deref()
            .and_then(|key| keyed.get(key))
        else {
            break;
        };
        current = *next;
    }
    chain.reverse();
    Some(chain)
}

struct AntigravityStepMeta {
    row: RowRef,
    calls: Vec<(RowRef, Option<String>)>,
    is_result: bool,
    created_path: Option<String>,
}

pub fn build(
    format: Format,
    reader: &mut JsonlReader,
    prefilter: Option<&[String]>,
    control: &TranscriptControl<'_>,
) -> Result<Plan, ReaderError> {
    let mut gemini = IndexMap::<String, RowRef>::new();
    let mut chain = Vec::<Record>::new();
    let mut steps = BTreeMap::<i64, AntigravityStepMeta>::new();
    let mut rows = Vec::new();
    let mut links = HashMap::<usize, Links>::new();
    let mut pending_kimi = None;
    let mut matched = prefilter.is_none();
    reader.visit(|span, raw, row| {
        if control.check().is_err() {
            return ControlFlow::Break(());
        }
        if !matched {
            if let Some(forms) = prefilter {
                let lower = raw.to_lowercase();
                matched = forms.iter().any(|form| lower.contains(form));
            }
        }
        let Some(row) = row.filter(Value::is_object) else {
            return ControlFlow::Continue(());
        };
        let full = RowRef {
            span,
            pick: Pick::Whole,
        };
        match format {
            Format::Gemini => {
                if let Some(rewind) = row["$rewindTo"].as_str() {
                    gemini.truncate(gemini.get_index_of(rewind).unwrap_or(0));
                } else if let Some(id) = row["id"].as_str() {
                    gemini.insert(id.to_owned(), full);
                } else if truthy(&row["$set"]) {
                    if let Some(messages) = row["$set"]["messages"].as_array() {
                        gemini.clear();
                        for (index, message) in messages.iter().enumerate() {
                            if let Some(id) = message["id"].as_str() {
                                gemini.insert(
                                    id.to_owned(),
                                    RowRef {
                                        span,
                                        pick: Pick::Set(index),
                                    },
                                );
                            }
                        }
                    }
                } else if row["sessionId"].is_string() {
                    for (index, message) in array(&row["messages"]).iter().enumerate() {
                        if let Some(id) = message["id"].as_str() {
                            gemini.insert(
                                id.to_owned(),
                                RowRef {
                                    span,
                                    pick: Pick::Header(index),
                                },
                            );
                        }
                    }
                }
            }
            Format::Pi | Format::Qwen => {
                let kind = string(&row["type"]);
                let (id, parent, side) = if format == Format::Pi {
                    if matches!(kind, "session" | "label") {
                        return ControlFlow::Continue(());
                    }
                    ("id", "parentId", false)
                } else {
                    if !matches!(kind, "user" | "assistant" | "tool_result" | "system") {
                        return ControlFlow::Continue(());
                    }
                    ("uuid", "parentUuid", truthy(&row["isSidechain"]))
                };
                let key = |field| {
                    row[field]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned)
                };
                chain.push(Record {
                    row: full,
                    id: key(id),
                    parent: key(parent),
                    side,
                });
            }
            Format::Antigravity => {
                if let Some(index) = row["step_index"]
                    .as_f64()
                    .filter(|index| index.fract() == 0.0)
                {
                    let kind = string(&row["type"]);
                    let mut calls = Vec::new();
                    let mut is_result = false;
                    let mut created_path = None;
                    if kind == "PLANNER_RESPONSE" {
                        for (call_idx, call) in array(&row["tool_calls"]).iter().enumerate() {
                            let Some(name) = call["name"].as_str() else {
                                continue;
                            };
                            let reference = RowRef {
                                span,
                                pick: Pick::Call(call_idx),
                            };
                            let written_path = if name == "write_to_file" || name == "write_file" {
                                transcript_more::extract_antigravity_written(call)
                                    .map(|(path, _)| path.replace('\\', "/").to_lowercase())
                            } else {
                                None
                            };
                            calls.push((reference, written_path));
                        }
                    } else if transcript_more::antigravity_result(kind) {
                        is_result = true;
                        if kind == "CODE_ACTION"
                            && !string(&row["content"]).contains("[diff_block_start]")
                        {
                            created_path = antigravity_created_path(string(&row["content"]))
                                .map(|path| path.replace('\\', "/").to_lowercase());
                        }
                    }
                    steps.insert(
                        index as i64,
                        AntigravityStepMeta {
                            row: full,
                            calls,
                            is_result,
                            created_path,
                        },
                    );
                }
            }
            Format::Kimi => match string(&row["message"]["type"]) {
                "ToolCallPart" => {
                    if let Some(index) = pending_kimi
                        .filter(|_| row["message"]["payload"]["arguments_part"].is_string())
                    {
                        links.entry(index).or_default().fragments.push(span);
                    }
                }
                "" => {}
                kind => {
                    pending_kimi = (kind == "ToolCall").then_some(rows.len());
                    rows.push(full);
                }
            },
            _ => {}
        }
        ControlFlow::Continue(())
    })?;
    control.check()?;
    if !matched {
        return Ok(Plan {
            rows: Vec::new(),
            links: HashMap::new(),
            matched,
        });
    }
    let rows = match format {
        Format::Gemini => gemini.into_values().collect(),
        Format::Kimi => rows,
        Format::Antigravity => {
            let metas: Vec<_> = steps.into_values().collect();
            let mut out = Vec::with_capacity(metas.len());
            link_antigravity_in_memory(metas, &mut out, &mut links, control)?;
            reader.verify()?;
            out
        }
        Format::Pi | Format::Qwen => match branch(&chain) {
            None => chain.into_iter().map(|record| record.row).collect(),
            Some(path) if format == Format::Pi => {
                path.into_iter().map(|index| chain[index].row).collect()
            }
            Some(path) => {
                let selected: HashSet<_> = path.into_iter().collect();
                chain
                    .into_iter()
                    .enumerate()
                    .filter_map(|(index, record)| {
                        (record.side || selected.contains(&index)).then_some(record.row)
                    })
                    .collect()
            }
        },
        _ => Vec::new(),
    };
    Ok(Plan {
        rows,
        links,
        matched,
    })
}

fn link_antigravity_in_memory(
    metas: Vec<AntigravityStepMeta>,
    steps: &mut Vec<RowRef>,
    links: &mut HashMap<usize, Links>,
    control: &TranscriptControl<'_>,
) -> Result<(), ReaderError> {
    let mut pending = VecDeque::new();
    let mut written = HashMap::<String, RowRef>::new();
    for (index, meta) in metas.into_iter().enumerate() {
        control.check()?;
        steps.push(meta.row);
        if !meta.calls.is_empty() {
            for (reference, written_path) in meta.calls {
                pending.push_back(reference);
                if let Some(path) = written_path {
                    written.insert(path, reference);
                }
            }
        } else if meta.is_result {
            let call = pending.pop_front();
            let written_ref = meta
                .created_path
                .as_deref()
                .and_then(|path| written.get(path).copied());
            if call.is_some() || written_ref.is_some() {
                links.insert(
                    index,
                    Links {
                        call,
                        written: written_ref,
                        fragments: Vec::new(),
                    },
                );
            }
        }
    }
    steps.extend(pending);
    Ok(())
}

/// Single-pass streaming decoder for monotonically ordered Antigravity logs:
/// parses each JSONL line once, builds `Plan` (`rows` + `links`) AND emits decoded `RowEvents`
/// in memory with zero Pass-2 seeks, zero `Value` clones, and pre-canonicalized image roots.
/// Returns `Ok(None)` if duplicate or out-of-order `step_index` values appear so caller cleanly
/// falls back to the two-pass `BTreeMap` path.
pub fn stream_antigravity(
    path: &Path,
    reader: &mut JsonlReader,
    control: &TranscriptControl<'_>,
    mut on_row: impl FnMut(usize, RowEvents) -> bool,
) -> Result<Option<Plan>, ReaderError> {
    use crate::transcript_events::{antigravity_image_roots, ResolvedImageRoots};
    let mut image_roots = ResolvedImageRoots::from_roots(&antigravity_image_roots(path));
    let mut rows = Vec::new();
    let mut links = HashMap::<usize, Links>::new();
    let mut pending = VecDeque::<(RowRef, Value)>::new();
    let mut written = HashMap::<String, (RowRef, Option<String>)>::new();
    let mut written_mem = 0usize;
    let mut last_step_index: Option<i64> = None;
    let mut out_of_order = false;
    let mut hit_full = false;

    reader.visit_raw(|span, raw| {
        if control.check().is_err() {
            return ControlFlow::Break(());
        }
        let parsed: Option<Value> = serde_json::from_slice(raw)
            .ok()
            .or_else(|| serde_json::from_str(&String::from_utf8_lossy(raw)).ok());
        let Some(mut row) = parsed.filter(Value::is_object) else {
            return ControlFlow::Continue(());
        };
        let Some(index) = row["step_index"]
            .as_f64()
            .filter(|index| index.fract() == 0.0)
        else {
            return ControlFlow::Continue(());
        };
        let step_idx = index as i64;
        if last_step_index.is_some_and(|prev| step_idx <= prev) {
            out_of_order = true;
            return ControlFlow::Break(());
        }
        last_step_index = Some(step_idx);
        if hit_full {
            return ControlFlow::Break(());
        }

        let full = RowRef {
            span,
            pick: Pick::Whole,
        };
        let offset = rows.len();
        rows.push(full);
        let kind = string(&row["type"]).to_owned();
        if kind == "PLANNER_RESPONSE" {
            let events =
                transcript_more::antigravity_fast(&row, None, None, &mut image_roots, false);
            if on_row(offset, events) {
                hit_full = true;
            }
            if let Some(Value::Array(calls)) =
                row.as_object_mut().and_then(|obj| obj.remove("tool_calls"))
            {
                for (call_idx, call_val) in calls.into_iter().enumerate() {
                    let Some(name) = call_val["name"].as_str() else {
                        continue;
                    };
                    let reference = RowRef {
                        span,
                        pick: Pick::Call(call_idx),
                    };
                    if name == "write_to_file" || name == "write_file" {
                        if let Some((wpath, wbody)) =
                            transcript_more::extract_antigravity_written(&call_val)
                        {
                            let key = wpath.replace('\\', "/").to_lowercase();
                            let body_opt = if written_mem + wbody.len() <= STREAM_WRITTEN_MEM_CAP {
                                written_mem += wbody.len();
                                Some(wbody)
                            } else {
                                None
                            };
                            written.insert(key, (reference, body_opt));
                        }
                    }
                    pending.push_back((reference, call_val));
                }
            }
        } else if transcript_more::antigravity_result(&kind) {
            let popped = pending.pop_front();
            let (call_ref, call_val) = match popped {
                Some((r, v)) => (Some(r), Some(v)),
                None => (None, None),
            };
            let mut written_ref = None;
            let mut written_pair: Option<(String, String)> = None;
            if kind == "CODE_ACTION" && !string(&row["content"]).contains("[diff_block_start]") {
                if let Some(created) = antigravity_created_path(string(&row["content"]))
                    .map(|p| p.replace('\\', "/").to_lowercase())
                {
                    if let Some((wref, wbody)) = written.get(&created) {
                        written_ref = Some(*wref);
                        if let Some(body) = wbody {
                            written_pair = Some((created, body.clone()));
                        } else {
                            // Exceeded 32MB written body cap; fall back to two-pass reader for exact diff length.
                            out_of_order = true;
                            return ControlFlow::Break(());
                        }
                    }
                }
            }
            if call_ref.is_some() || written_ref.is_some() {
                links.insert(
                    offset,
                    Links {
                        call: call_ref,
                        written: written_ref,
                        fragments: Vec::new(),
                    },
                );
            }
            let wref_borrowed = written_pair
                .as_ref()
                .map(|(p, b)| (p.as_str(), b.as_str()));
            let events = transcript_more::antigravity_fast(
                &row,
                call_val.as_ref(),
                wref_borrowed,
                &mut image_roots,
                false,
            );
            if on_row(offset, events) {
                hit_full = true;
            }
        } else {
            let events =
                transcript_more::antigravity_fast(&row, None, None, &mut image_roots, false);
            if on_row(offset, events) {
                hit_full = true;
            }
        }
        ControlFlow::Continue(())
    })?;
    control.check()?;
    if out_of_order {
        return Ok(None);
    }
    if !hit_full {
        for (reference, call_val) in pending {
            control.check()?;
            let offset = rows.len();
            rows.push(reference);
            if on_row(offset, transcript_more::antigravity_pending(&call_val)) {
                break;
            }
        }
    }
    Ok(Some(Plan {
        rows,
        links,
        matched: true,
    }))
}
