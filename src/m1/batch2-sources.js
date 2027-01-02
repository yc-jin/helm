'use strict';
// Local usage parsers for batch-2 coding agents: Droid, Mistral Vibe, Grok Build,
// Command Code, Amp, and Muse Code. Pure field projection plus symlink-safe sibling meta.json lookup; no network.
const fs = require('node:fs');
const path = require('node:path');
const { normalize, number, timestamp } = require('./normalize');
const { readBytes } = require('./policy');
const sessions = require('./sessions');
const { selectUsageSnapshot } = require('./usage-snapshot');

const validId = value => typeof value === 'string' && value.length > 0 && value.length <= 512 && !/[\x00-\x1f\x7f]/.test(value) ? value : null;
const isObj = value => value !== null && typeof value === 'object' && !Array.isArray(value);
const stemOf = file => path.basename(file).replace(/\.(?:jsonl|json|ndjson)$/i, '');
const parentName = file => {
  const name = path.basename(path.dirname(file));
  return name && name !== '.' && name !== '/' && name !== '\\' ? name : null;
};

function percentDecode(raw) {
  try { return decodeURIComponent(raw); } catch { return raw; }
}

function extractUsage(row) {
  const nested = row?.message?.usage ?? row?.message?.tokenUsage;
  if (isObj(nested)) return nested;
  const direct = row?.usage ?? row?.tokenUsage ?? row?.token_usage ?? row?.data?.usage ?? row?.data?.token_usage;
  return isObj(direct) ? direct : null;
}

function projectUsage(u) {
  const hasAnthropicCache = u.cache_read_input_tokens !== undefined || u.cache_creation_input_tokens !== undefined || u.cacheReadInputTokens !== undefined || u.cacheCreationInputTokens !== undefined;
  const usage = {
    input: u.input_tokens ?? u.inputTokens ?? u.prompt_tokens ?? u.promptTokens ?? u.input,
    output: u.output_tokens ?? u.outputTokens ?? u.completion_tokens ?? u.completionTokens ?? u.output,
    cacheReadTokens: u.cache_read_input_tokens ?? u.cacheReadInputTokens ?? u.cached_tokens ?? u.prompt_tokens_details?.cached_tokens,
    cacheWriteTokens: u.cache_creation_input_tokens ?? u.cacheCreationInputTokens,
    reasoning: u.reasoning_tokens ?? u.reasoningTokens ?? u.completion_tokens_details?.reasoning_tokens,
    totalTokens: u.total_tokens ?? u.totalTokens ?? u.total
  };
  return [usage, hasAnthropicCache ? 'exclusive' : 'inclusive'];
}

function mergeSession(seen, agent, sid, cwd, title, at, salt) {
  const meta = sessions.observe(agent, sid, cwd, salt, title);
  if (!meta) return;
  if (at) meta.at = at;
  sessions.merge(seen, [meta]);
}

function parseJsonlTurns(agent, objects, salt, file, fallbackSessionOverride = null) {
  const records = [], warnings = new Set();
  const fallbackSession = fallbackSessionOverride || stemOf(file);
  let fileSession = null, fileCwd = null, fileTitle = null, latestAt = null;
  const byKey = new Map();

  for (let idx = 0; idx < objects.length; idx++) {
    const row = objects[idx];
    if (!isObj(row)) continue;
    const sid = validId(row.sessionId ?? row.session_id);
    if (sid && !fileSession) fileSession = sid;
    if (!fileCwd && typeof row.cwd === 'string' && row.cwd) fileCwd = row.cwd;
    if (!fileTitle) {
      const t = row.type === 'summary' ? (row.summary ?? row.title) : row.title;
      if (typeof t === 'string' && t.trim()) fileTitle = t;
    }
    const ts = timestamp(row.timestamp ?? row.createdAt ?? row.created_at);
    if (ts) latestAt = ts;
    const u = extractUsage(row);
    if (!u) continue;
    const isAssistant = ['assistant', 'result', 'turn_completed', 'completion_succeeded'].includes(row.type) || row.role === 'assistant' || row.message?.role === 'assistant';
    if (!isAssistant) continue;
    const session = sid || fileSession || fallbackSession;
    if (!ts) { warnings.add('SOURCE_ROW_INVALID'); continue; }
    const msgId = validId(row.message?.id ?? row.requestId ?? row.uuid ?? row.id);
    const dedupKey = msgId || `${session}:${idx}`;
    const model = row.message?.model ?? row.model;
    const [usageVal, semantics] = projectUsage(u);
    const rec = normalize(agent, usageVal, { id: JSON.stringify([session, dedupKey]), session, model, provider: row.provider, time: ts, entry: 'cli' }, salt, semantics);
    if (rec) {
      if (Object.values(usageVal).some(v => v !== undefined && v !== null && number(v) === null)) {
        rec.quality = 'partial';
        warnings.add('SOURCE_ROW_INVALID');
      }
      if (!byKey.has(dedupKey)) byKey.set(dedupKey, []);
      byKey.get(dedupKey).push(rec);
    } else {
      warnings.add('SOURCE_ROW_INVALID');
    }
  }
  for (const group of byKey.values()) {
    let best = null;
    for (const item of group) {
      const selected = selectUsageSnapshot(best, item);
      if (selected.issue) warnings.add(selected.issue);
      best = selected.record;
    }
    if (best) records.push(best);
  }
  const seen = new Map();
  const sid = fileSession || fallbackSession;
  if (sid && (records.length || latestAt)) mergeSession(seen, agent, sid, fileCwd, fileTitle, latestAt, salt);
  records.sessions = [...seen.values()];
  if (warnings.size) records.warnings = [...warnings];
  return records;
}

function grok(objects, salt, file) {
  const records = [], warnings = new Set();
  const sessionDir = parentName(file) || stemOf(file);
  const grand = parentName(path.dirname(file));
  let fileCwd = grand && grand !== 'sessions' ? percentDecode(grand) : null;
  if (fileCwd && !/[\\/:]/.test(fileCwd)) fileCwd = null;
  let latestAt = null;
  const byKey = new Map();

  for (let idx = 0; idx < objects.length; idx++) {
    const row = objects[idx];
    if (!isObj(row)) continue;
    if (!fileCwd && typeof row.cwd === 'string' && row.cwd) fileCwd = row.cwd;
    const ts = timestamp(row.timestamp ?? row.ts ?? row.created_at);
    if (ts) latestAt = ts;
    const u = extractUsage(row);
    if (!u) continue;
    if (!ts) { warnings.add('SOURCE_ROW_INVALID'); continue; }
    const turnId = validId(row.turn_id ?? row.message_id ?? row.id) || `${sessionDir}:${idx}`;
    const model = row.model ?? row.data?.model;
    const [usageVal, semantics] = projectUsage(u);
    const rec = normalize('grok', usageVal, { id: JSON.stringify([sessionDir, turnId]), session: sessionDir, model, provider: 'xai', time: ts, entry: 'cli' }, salt, semantics);
    if (rec) {
      if (!byKey.has(turnId)) byKey.set(turnId, []);
      byKey.get(turnId).push(rec);
    } else warnings.add('SOURCE_ROW_INVALID');
  }
  for (const group of byKey.values()) {
    let best = null;
    for (const item of group) {
      const selected = selectUsageSnapshot(best, item);
      if (selected.issue) warnings.add(selected.issue);
      best = selected.record;
    }
    if (best) records.push(best);
  }
  const seen = new Map();
  if (sessionDir && (records.length || latestAt)) mergeSession(seen, 'grok', sessionDir, fileCwd, null, latestAt, salt);
  records.sessions = [...seen.values()];
  if (warnings.size) records.warnings = [...warnings];
  return records;
}

function mistralMetaInfo(sessionDir) {
  try {
    const metaFile = path.join(sessionDir, 'meta.json');
    const st = fs.lstatSync(metaFile);
    if (!st.isFile() || st.isSymbolicLink() || st.size > 1024 * 1024) return null;
    const raw = JSON.parse(readBytes(metaFile, { reads: 0 }).toString('utf8'));
    if (!isObj(raw)) return null;
    const sessionId = validId(raw.session_id);
    const ts = timestamp(raw.end_time ?? raw.start_time ?? raw.updated_at);
    const hasAggregateStats = Boolean(
      isObj(raw.stats) && ts && ((number(raw.stats.session_prompt_tokens) || 0) > 0 || (number(raw.stats.session_completion_tokens) || 0) > 0)
    );
    return { sessionId, hasAggregateStats };
  } catch { return null; }
}

function mistral(objects, salt, file) {
  const base = path.basename(file);
  const parentDir = path.dirname(file);
  const p = parentName(file);
  const sessionDirPath = p === 'journal' ? path.dirname(parentDir) : parentDir;
  const sessionDir = path.basename(sessionDirPath) || stemOf(file);
  if (base.toLowerCase() === 'meta.json') {
    const records = [];
    const meta = isObj(objects[0]) ? objects[0] : null;
    if (!meta) { records.sessions = []; return records; }
    const sid = validId(meta.session_id) || sessionDir;
    const cwd = meta.environment?.working_directory ?? meta.cwd;
    const model = meta.config?.active_model ?? meta.model;
    const ts = timestamp(meta.end_time ?? meta.start_time ?? meta.updated_at);
    if (isObj(meta.stats) && ts) {
      const prompt = meta.stats.session_prompt_tokens, completion = meta.stats.session_completion_tokens;
      if ((number(prompt) || 0) > 0 || (number(completion) || 0) > 0) {
        const rec = normalize('mistral', { input: prompt, output: completion }, { id: JSON.stringify(['meta', sid]), session: sid, model, provider: 'mistral', time: ts, entry: 'cli' }, salt, 'inclusive');
        if (rec) { rec.accountingKind = 'session-aggregate'; records.push(rec); }
      }
    }
    const seen = new Map();
    if (sid && (records.length || ts)) mergeSession(seen, 'mistral', sid, cwd, meta.title, ts, salt);
    records.sessions = [...seen.values()];
    return records;
  }
  const metaInfo = mistralMetaInfo(sessionDirPath);
  if (metaInfo?.hasAggregateStats) {
    const empty = [];
    empty.sessions = [];
    return empty;
  }
  const effectiveSession = metaInfo?.sessionId || sessionDir;
  return parseJsonlTurns('mistral', objects, salt, file, effectiveSession);
}

function amp(objects, salt, file) {
  if (/\.json$/i.test(file) && objects.length === 1 && Array.isArray(objects[0]?.messages)) {
    const root = objects[0];
    const sid = validId(root.id) || stemOf(file);
    const defaultTs = timestamp(root.created ?? root.updated);
    const rows = root.messages.filter(isObj).map(msg => ({
      ...msg,
      sessionId: msg.sessionId ?? sid,
      ...(root.title && !msg.title ? { title: root.title } : {}),
      ...(!msg.timestamp && defaultTs ? { timestamp: defaultTs } : {})
    }));
    return parseJsonlTurns('amp', rows, salt, file);
  }
  return parseJsonlTurns('amp', objects, salt, file);
}

function parse(agent, objects, salt, file) {
  if (agent === 'droid' || agent === 'commandcode' || agent === 'muse') return parseJsonlTurns(agent, objects, salt, file);
  if (agent === 'grok') return grok(objects, salt, file);
  if (agent === 'mistral') return mistral(objects, salt, file);
  if (agent === 'amp') return amp(objects, salt, file);
  const empty = []; empty.sessions = []; return empty;
}

module.exports = { parse, grok, mistral, amp, droid: (o, s, f) => parseJsonlTurns('droid', o, s, f), commandcode: (o, s, f) => parseJsonlTurns('commandcode', o, s, f), muse: (o, s, f) => parseJsonlTurns('muse', o, s, f) };
