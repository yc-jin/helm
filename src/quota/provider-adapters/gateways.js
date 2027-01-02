'use strict';
const { record, fail, cents, amount } = require('../provider-adapter-helpers');
const { instant } = require('../resource-contract');

function doubleDecimal(normalized) {
  const [whole, frac = ''] = normalized.split('.');
  const digits = [...(whole + frac)].map(ch => ch.charCodeAt(0) - 48);
  if (digits.some(d => d < 0 || d > 9)) return null;
  let carry = 0;
  for (let i = digits.length - 1; i >= 0; i--) {
    const v = digits[i] * 2 + carry;
    digits[i] = v % 10;
    carry = Math.floor(v / 10);
  }
  let out = carry > 0 ? String(carry) : '';
  const split = digits.length - frac.length;
  for (let i = 0; i < digits.length; i++) {
    if (i === split && frac.length) out += '.';
    out += String(digits[i]);
  }
  return amount(out);
}

function scaledAmount(normalized, scale) {
  const [whole, frac = ''] = normalized.split('.');
  const padded = whole.padStart(scale + 1, '0');
  return amount(padded.slice(0, -scale) + '.' + padded.slice(-scale) + frac);
}

function quotaUnitsToUsd(raw) {
  const normalized = amount(raw);
  if (normalized === null) fail();
  const doubled = doubleDecimal(normalized);
  if (doubled === null) fail();
  const res = scaledAmount(doubled, 6);
  if (res === null) fail();
  return res;
}

function addDecimals(values) {
  if (!values.length) return '0';
  let maxFrac = 0;
  const parts = values.map(v => {
    const [w, f = ''] = v.split('.');
    if (f.length > maxFrac) maxFrac = f.length;
    return [w, f];
  });
  let sum = 0n;
  for (const [w, f] of parts) sum += BigInt(w + f.padEnd(maxFrac, '0'));
  const raw = sum.toString().padStart(maxFrac + 1, '0');
  return amount(maxFrac ? raw.slice(0, -maxFrac) + '.' + raw.slice(-maxFrac) : raw);
}

function parsePercentFlex(value) {
  if (typeof value === 'number') return Number.isFinite(value) && value >= 0 && value <= 100 ? value : null;
  if (typeof value !== 'string') return null;
  const trimmed = value.trim().replace(/%$/, '').trim();
  if (!trimmed) return null;
  const n = Number(trimmed);
  return Number.isFinite(n) && n >= 0 && n <= 100 ? n : null;
}

function parseEpochIso(value) {
  if (value === undefined || value === null) return null;
  if (typeof value === 'string') {
    const trimmed = value.trim();
    if (!trimmed) return null;
    const iso = instant(trimmed);
    if (iso) return iso;
    if (/^\d{10,13}$/.test(trimmed)) {
      const n = Number(trimmed), ms = trimmed.length <= 10 ? n * 1000 : n;
      return ms > 0 && ms <= 8640000000000000 ? new Date(ms).toISOString() : null;
    }
    return null;
  }
  if (typeof value === 'number' && Number.isFinite(value) && value > 0) {
    const ms = value < 1e11 ? Math.trunc(value * 1000) : Math.trunc(value);
    return ms > 0 && ms <= 8640000000000000 ? new Date(ms).toISOString() : null;
  }
  return null;
}

function currencyCode(value, fallback = 'USD') {
  if (typeof value === 'string') {
    const up = value.trim().toUpperCase();
    if (/^[A-Z]{3}$/.test(up)) return up;
  }
  return fallback;
}

function pool(id, label, scope, windows, balances) {
  return { id, label, scope, windows, balances };
}

function droidApi(raw) {
  const entitlementState = raw.hasActiveSubscription === true ? 'active' : 'unknown';
  if (!record(raw.limits)) throw Error('PROVIDER_QUOTA_UNAVAILABLE');
  const pools = [];
  for (const [poolKey, poolLabel] of [['standard', '标准池'], ['droidCore', 'Droid Core']]) {
    const bucket = raw.limits[poolKey];
    if (!record(bucket)) continue;
    const windows = [];
    for (const [winKey, winLabel, duration, role] of [
      ['fiveHour', '5 小时', 300, 'primary'],
      ['sevenDay', '7 天', 10080, 'secondary'],
      ['thirtyDay', '30 天', 43200, 'secondary']
    ]) {
      const meter = bucket[winKey];
      if (!record(meter)) continue;
      const used = parsePercentFlex(meter.usedPercent);
      if (used === null) fail();
      windows.push({ id: winKey, label: winLabel, role, cadence: 'rolling', durationMins: duration, unit: 'percent', usedPercent: used, resetsAt: parseEpochIso(meter.windowEnd) });
    }
    if (windows.length) pools.push(pool(poolKey, poolLabel, 'account', windows, []));
  }
  return { pools, incomplete: false, entitlementState };
}

function openrouterCredits(raw) {
  if (!record(raw.data)) fail();
  const total = amount(raw.data.total_credits), used = amount(raw.data.total_usage);
  if (total === null || used === null) fail();
  return {
    pools: [pool('openrouter-credits', 'OpenRouter 账户余额', 'account', [], [{ id: 'credits', label: '账户余额', kind: 'purchased', unit: 'currency', currency: 'USD', total, used, remainingMode: 'total-minus-used' }])],
    incomplete: false
  };
}

function openrouterKey(raw) {
  if (!record(raw.data)) fail();
  const d = raw.data, windows = [], balances = [];
  const resetsAt = parseEpochIso(d.limit_reset);
  if (d.limit !== undefined && d.limit !== null) {
    const total = amount(d.limit); if (total === null) fail();
    const used = d.usage !== undefined && d.usage !== null ? amount(d.usage) : null;
    const rem = d.limit_remaining !== undefined && d.limit_remaining !== null ? amount(d.limit_remaining) : null;
    windows.push({ id: 'key-limit', label: 'Key 额度上限', unit: 'currency', currency: 'USD', total, resetsAt, ...(used !== null ? { used } : {}), ...(rem !== null ? { remaining: rem } : { remainingMode: 'total-minus-used' }) });
  }
  for (const [field, id, label] of [['usage_daily', 'daily-spend', '今日消费'], ['usage_weekly', 'weekly-spend', '本周消费'], ['usage_monthly', 'monthly-spend', '本月消费']]) {
    if (d[field] !== undefined && d[field] !== null) {
      const used = amount(d[field]); if (used === null) fail();
      balances.push({ id, label, kind: 'unknown', unit: 'currency', currency: 'USD', used, remainingMode: 'reported-only' });
    }
  }
  if (!windows.length && !balances.length && d.usage !== undefined && d.usage !== null) {
    const used = amount(d.usage); if (used === null) fail();
    balances.push({ id: 'total-spend', label: 'Key 累计消费', kind: 'unknown', unit: 'currency', currency: 'USD', used, remainingMode: 'reported-only' });
  }
  return { pools: [pool('openrouter-key', 'OpenRouter 单 Key 额度', 'account', windows, balances)], incomplete: true, ...(d.is_free_tier === true ? { plan: 'Free' } : {}) };
}

function ollamaCloud(raw) {
  const pools = [];
  if (record(raw.included)) {
    const rem = raw.included.balance_usd != null ? amount(raw.included.balance_usd) : null;
    const total = raw.included.allowance_usd != null ? amount(raw.included.allowance_usd) : null;
    if (rem !== null || total !== null) {
      const resetsAt = parseEpochIso(raw.included.period?.until);
      pools.push(pool('included', '订阅包含额度', 'account', [{ id: 'included', label: '周期包含额度', unit: 'currency', currency: 'USD', resetsAt, ...(total !== null ? { total } : {}), ...(rem !== null ? { remaining: rem } : {}) }], []));
    }
  }
  if (record(raw.purchased) && raw.purchased.balance_usd != null) {
    const rem = amount(raw.purchased.balance_usd);
    if (rem !== null) pools.push(pool('purchased', '预付余额', 'account', [], [{ id: 'purchased', label: '预付余额', kind: 'purchased', unit: 'currency', currency: 'USD', remaining: rem }]));
  }
  return { pools, incomplete: false };
}

function sanitizePoolId(rawName, idx, usedIds) {
  const cleaned = rawName.toLowerCase().replace(/[^a-z0-9_.-]+/g, '-').replace(/-+/g, '-').replace(/^-+|-+$/g, '').slice(0, 88);
  const base = cleaned || ('pool-' + idx);
  let candidate = base, suffix = 2;
  while (usedIds.has(candidate)) {
    candidate = base.slice(0, 84) + '-' + suffix;
    suffix += 1;
  }
  usedIds.add(candidate);
  return candidate;
}

function minimaxPlan(raw) {
  if (record(raw.base_resp)) {
    const code = Number(raw.base_resp.status_code ?? 0);
    if (code === 1004 || code === 2049 || code === 401) throw Error('PROVIDER_AUTH_REQUIRED');
    if (code !== 0) fail();
  }
  if (!Array.isArray(raw.model_remains) || raw.model_remains.length > 32) fail();
  const pools = [], usedIds = new Set();
  raw.model_remains.forEach((item, idx) => {
    if (!record(item)) fail();
    const modelName = typeof item.model_name === 'string' && item.model_name.trim() ? item.model_name.trim() : 'general';
    const poolId = sanitizePoolId(modelName, idx, usedIds);
    const poolLabel = modelName.toLowerCase() === 'general' ? '通用模型' : modelName;
    const windows = [];
    if (Number(item.current_interval_status) === 3) {
      windows.push({ id: 'interval', label: '5 小时', role: 'primary', unit: 'percent', availability: 'unlimited', resetsAt: null });
    } else {
      const rem = parsePercentFlex(item.current_interval_remaining_percent);
      const used = rem !== null ? Math.min(100, Math.max(0, 100 - rem)) : parsePercentFlex(item.current_interval_used_percent);
      if (used !== null) {
        const s = Number(item.start_time), e = Number(item.end_time);
        const dur = Number.isFinite(s) && Number.isFinite(e) && e > s ? Math.max(1, Math.trunc((e - s) / 60000)) : 300;
        windows.push({ id: 'interval', label: '短周期窗口', role: 'primary', cadence: 'rolling', durationMins: dur, unit: 'percent', usedPercent: used, resetsAt: parseEpochIso(item.end_time) });
      }
    }
    if (Number(item.current_weekly_status) === 3) {
      windows.push({ id: 'weekly', label: '每周', role: 'secondary', unit: 'percent', availability: 'unlimited', resetsAt: null });
    } else {
      const rem = parsePercentFlex(item.current_weekly_remaining_percent);
      const used = rem !== null ? Math.min(100, Math.max(0, 100 - rem)) : parsePercentFlex(item.current_weekly_used_percent);
      if (used !== null) {
        windows.push({ id: 'weekly', label: '每周', role: 'secondary', cadence: 'calendar', durationMins: 10080, unit: 'percent', usedPercent: used, resetsAt: parseEpochIso(item.weekly_end_time) });
      }
    }
    if (windows.length) pools.push(pool(poolId, poolLabel, 'account', windows, []));
  });
  return { pools, incomplete: false };
}

function volcengineArk(raw) {
  if (record(raw.ResponseMetadata?.Error)) {
    const code = String(raw.ResponseMetadata.Error.Code || '');
    if (/Auth|Signature|AccessDenied/.test(code)) throw Error('PROVIDER_AUTH_REQUIRED');
    fail();
  }
  if (!record(raw.Result) || !Array.isArray(raw.Result.QuotaUsage) || raw.Result.QuotaUsage.length > 32) fail();
  const windows = raw.Result.QuotaUsage.map((row, idx) => {
    if (!record(row)) fail();
    const level = String(row.Level || '').trim().toLowerCase();
    const [id, label, duration, role] = level === 'session' || level === '5h' || level === 'five_hour'
      ? ['session', '会话窗口', 300, 'primary']
      : level === 'weekly' || level === 'week'
        ? ['weekly', '每周', 10080, 'secondary']
        : level === 'monthly' || level === 'month'
          ? ['monthly', '每月', null, 'secondary']
          : ['window-' + idx, '周期窗口', null, idx === 0 ? 'primary' : 'secondary'];
    const used = parsePercentFlex(row.Percent);
    if (used === null) fail();
    return { id, label, role, durationMins: duration, unit: 'percent', usedPercent: used, resetsAt: parseEpochIso(row.ResetTimestamp) };
  });
  const st = String(raw.Result.Status || '').toLowerCase();
  const entitlementState = st === 'running' || st === 'active' ? 'active' : st === 'expired' ? 'expired' : 'unknown';
  return { pools: [pool('ark-coding-plan', '方舟 Coding Plan', 'account', windows, [])], incomplete: false, entitlementState };
}

function openaiOrgCosts(raw) {
  if (!Array.isArray(raw.data) || raw.data.length > 100) fail();
  const byCur = new Map(), latestByCur = new Map();
  let latestStart = -1;
  for (const bucket of raw.data) {
    if (!record(bucket) || !Array.isArray(bucket.results) || bucket.results.length > 500) fail();
    const start = Number(bucket.start_time || 0);
    const isLatest = start >= latestStart;
    if (start > latestStart) { latestStart = start; latestByCur.clear(); }
    for (const row of bucket.results) {
      if (!record(row?.amount)) fail();
      const val = amount(row.amount.value); if (val === null) fail();
      const cur = currencyCode(row.amount.currency, 'USD');
      if (!byCur.has(cur)) byCur.set(cur, []);
      byCur.get(cur).push(val);
      if (isLatest) {
        if (!latestByCur.has(cur)) latestByCur.set(cur, []);
        latestByCur.get(cur).push(val);
      }
    }
  }
  if (!byCur.size) byCur.set('USD', ['0']);
  const pools = [];
  for (const [cur, vals] of [...byCur.entries()].sort(([a], [b]) => a < b ? -1 : a > b ? 1 : 0)) {
    const total30d = addDecimals(vals); if (total30d === null) fail();
    const balances = [{ id: '30d-spend', label: '近 30 天组织费用', kind: 'unknown', unit: 'currency', currency: cur, used: total30d, remainingMode: 'reported-only' }];
    const dayVals = latestByCur.get(cur);
    if (dayVals) {
      const daySum = addDecimals(dayVals);
      if (daySum !== null) balances.push({ id: 'latest-day-spend', label: '最近一天费用', kind: 'unknown', unit: 'currency', currency: cur, used: daySum, remainingMode: 'reported-only' });
    }
    pools.push(pool(cur, `OpenAI API 费用 · ${cur}`, 'workspace', [], balances));
  }
  return { pools, incomplete: true };
}

function zenmuxPayg(raw) {
  if (raw.success === false || !record(raw.data)) fail();
  const cur = currencyCode(raw.data.currency, 'USD');
  const balances = [];
  for (const [key, id, label, kind] of [['total_credits', 'total', '总可用余额', 'unknown'], ['top_up_credits', 'topup', '充值余额（总额组成）', 'purchased'], ['bonus_credits', 'bonus', '赠送余额（总额组成）', 'promotional']]) {
    if (raw.data[key] !== undefined && raw.data[key] !== null) {
      const val = amount(raw.data[key]); if (val === null) fail();
      balances.push({ id, label, kind, unit: 'currency', currency: cur, remaining: val });
    }
  }
  return { pools: [pool(cur, `${cur} · 总额与组成不可相加`, 'account', [], balances)], incomplete: false };
}

function zenmuxSubscription(raw) {
  if (raw.success === false || !record(raw.data)) fail();
  const d = raw.data, windows = [];
  for (const [key, id, label, duration, role] of [['quota_5_hour', 'five-hour', '5 小时', 300, 'primary'], ['quota_7_day', 'seven-day', '7 天', 10080, 'secondary']]) {
    const meter = d[key];
    if (!record(meter)) continue;
    const rawPct = typeof meter.usage_percentage === 'number' && Number.isFinite(meter.usage_percentage) && meter.usage_percentage >= 0 ? meter.usage_percentage : null;
    if (rawPct === null || rawPct > 100) fail();
    const usedPct = rawPct > 0 && rawPct < 1 ? Math.min(100, Math.max(0, rawPct * 100)) : rawPct;
    windows.push({ id, label, role, cadence: 'rolling', durationMins: duration, unit: 'percent', usedPercent: usedPct, resetsAt: parseEpochIso(meter.resets_at) });
  }
  const st = String(d.account_status || '').toLowerCase();
  const entitlementState = st === 'healthy' || st === 'active' ? 'active' : st === 'expired' ? 'expired' : 'unknown';
  const validUntilIso = d.plan?.expires_at != null ? parseEpochIso(d.plan.expires_at) : null;
  return {
    pools: [pool('zenmux-sub', 'ZenMux 订阅窗口', 'account', windows, [])],
    incomplete: false,
    entitlementState,
    ...(typeof d.plan?.tier === 'string' && d.plan.tier ? { plan: d.plan.tier } : {}),
    ...(validUntilIso ? { validUntil: validUntilIso } : {})
  };
}

function newapiSelf(raw) {
  if (raw.success === false) {
    const msg = String(raw.message || '').toLowerCase();
    if (/auth|token|未登录|无效/.test(msg)) throw Error('PROVIDER_AUTH_REQUIRED');
    fail();
  }
  if (!record(raw.data)) fail();
  const d = raw.data, balances = [];
  if (d.quota !== undefined && d.quota !== null) {
    const rem = quotaUnitsToUsd(d.quota);
    const used = d.used_quota !== undefined && d.used_quota !== null ? quotaUnitsToUsd(d.used_quota) : null;
    balances.push({ id: 'quota', label: '账户余额', kind: 'purchased', unit: 'currency', currency: 'USD', remaining: rem, ...(used !== null ? { used } : {}) });
  }
  if (record(d.details)) {
    for (const [key, id, label, kind] of [['wallet_quota', 'wallet', '钱包余额', 'purchased'], ['subscription_quota', 'subscription', '订阅余额', 'subscription']]) {
      if (d.details[key] !== undefined && d.details[key] !== null) {
        const rem = quotaUnitsToUsd(d.details[key]);
        if (rem !== '0') balances.push({ id, label, kind, unit: 'currency', currency: 'USD', remaining: rem });
      }
    }
  }
  return { pools: [pool('account-balance', '账户余额', 'account', [], balances)], incomplete: false };
}

function aihubmixKey(raw) {
  if (raw.success === false) throw Error('PROVIDER_AUTH_REQUIRED');
  const src = record(raw.data) ? raw.data : raw;
  const balances = [];
  const q = src.quota ?? src.remain_quota;
  if (q !== undefined && q !== null) {
    const rem = quotaUnitsToUsd(q);
    const used = src.used_quota !== undefined && src.used_quota !== null ? quotaUnitsToUsd(src.used_quota) : null;
    balances.push({ id: 'key-balance', label: 'Key 剩余余额', kind: 'purchased', unit: 'currency', currency: 'USD', remaining: rem, ...(used !== null ? { used } : {}) });
  } else {
    const direct = src.total_available ?? src.balance ?? src.remain;
    if (direct !== undefined && direct !== null) {
      const rem = amount(direct); if (rem === null) fail();
      balances.push({ id: 'key-balance', label: 'Key 剩余余额', kind: 'purchased', unit: 'currency', currency: 'USD', remaining: rem });
    }
  }
  return { pools: [pool('aihubmix-key', 'AIHubMix Key 余额', 'account', [], balances)], incomplete: false };
}

function newapiBilling(raw) {
  const sub = record(raw.subscription) ? raw.subscription : raw;
  const usageObj = record(raw.usage) ? raw.usage : null;
  const balances = [];
  if (record(sub.balances)) {
    const total = sub.balances.total_granted != null ? amount(sub.balances.total_granted) : null;
    const used = sub.balances.total_used != null ? amount(sub.balances.total_used) : null;
    const rem = sub.balances.total_available != null ? amount(sub.balances.total_available) : null;
    if (total !== null || rem !== null) {
      balances.push({ id: 'billing', label: '账单额度', kind: 'purchased', unit: 'currency', currency: 'USD', ...(total !== null ? { total } : {}), ...(used !== null ? { used } : {}), ...(rem !== null ? { remaining: rem } : { remainingMode: 'total-minus-used' }) });
    }
  } else {
    const limit = sub.hard_limit_usd ?? sub.system_hard_limit_usd;
    if (limit !== undefined && limit !== null) {
      const total = amount(limit); if (total === null) fail();
      const used = usageObj?.total_usage != null ? cents(usageObj.total_usage) : null;
      if (usageObj?.total_usage != null && used === null) fail();
      balances.push({ id: 'billing', label: '兼容账单额度', kind: 'purchased', unit: 'currency', currency: 'USD', total, ...(used !== null ? { used, remainingMode: 'total-minus-used' } : { remainingMode: 'reported-only' }) });
    }
  }
  return {
    pools: [pool('gateway-billing', '网关账单额度', 'account', [], balances)],
    incomplete: !usageObj && !record(sub.balances)
  };
}

async function readNewapiBilling({ adapter, credential, signal, project, transport }) {
  const [sub, usage] = await Promise.all([
    transport(adapter, credential, { signal, project }),
    transport(adapter, credential, { signal, project, part: 'usage' }).catch(err => {
      if (['PROVIDER_CANCELED', 'PROVIDER_AUTH_REQUIRED', 'PROVIDER_ACCESS_DENIED', 'PROVIDER_RATE_LIMITED', 'PROVIDER_REDIRECT_REJECTED'].includes(err?.message)) throw err;
      return null;
    })
  ]);
  return { raw: { subscription: sub, usage } };
}

function sub2apiAccount(raw) {
  const accRoot = record(raw.account) ? raw.account : raw;
  if (accRoot.success === false) throw Error('PROVIDER_AUTH_REQUIRED');
  const acc = record(accRoot.data) ? accRoot.data : accRoot;
  const pools = [], walletBalances = [];
  if (acc.balance !== undefined && acc.balance !== null) {
    const rem = amount(acc.balance); if (rem === null) fail();
    walletBalances.push({ id: 'balance', label: '钱包余额', kind: 'purchased', unit: 'currency', currency: currencyCode(acc.currency, 'USD'), remaining: rem });
  } else if (acc.quota !== undefined && acc.quota !== null) {
    const rem = quotaUnitsToUsd(acc.quota);
    const used = acc.used_quota !== undefined && acc.used_quota !== null ? quotaUnitsToUsd(acc.used_quota) : null;
    walletBalances.push({ id: 'quota', label: '账户额度', kind: 'purchased', unit: 'currency', currency: 'USD', remaining: rem, ...(used !== null ? { used } : {}) });
  }
  if (walletBalances.length) pools.push(pool('wallet', '钱包余额', 'account', [], walletBalances));
  const st = String(acc.status || '').toLowerCase();
  const entitlementState = st === 'active' ? 'active' : st === 'expired' ? 'expired' : 'unknown';
  let plan, validUntil;
  if (record(raw.subscriptions)) {
    const subData = record(raw.subscriptions.data) ? raw.subscriptions.data : raw.subscriptions;
    if (record(subData.quota_summary)) {
      const windows = [];
      for (const [key, label, duration] of [['daily', '每日订阅额度', 1440], ['weekly', '每周订阅额度', 10080], ['monthly', '每月订阅额度', null]]) {
        const row = subData.quota_summary[key];
        if (!record(row)) continue;
        const total = row.limit != null ? amount(row.limit) : null;
        const used = row.used != null ? amount(row.used) : null;
        const rem = row.remaining != null ? amount(row.remaining) : null;
        if (total === null && rem === null) continue;
        windows.push({ id: key, label, unit: 'tokens', durationMins: duration, resetsAt: null, ...(total !== null ? { total } : {}), ...(used !== null ? { used } : {}), ...(rem !== null ? { remaining: rem } : { remainingMode: 'total-minus-used' }) });
      }
      if (windows.length) pools.push(pool('subscriptions', '订阅窗口', 'account', windows, []));
    }
    const first = Array.isArray(subData.subscriptions) ? subData.subscriptions[0] : null;
    if (typeof first?.group_name === 'string' && first.group_name) plan = first.group_name;
    if (first?.expires_at != null) { const iso = parseEpochIso(first.expires_at); if (iso) validUntil = iso; }
  }
  return { pools, incomplete: !record(raw.subscriptions), entitlementState, ...(plan ? { plan } : {}), ...(validUntil !== undefined ? { validUntil } : {}) };
}

async function readSub2apiAccount({ adapter, credential, signal, project, transport }) {
  const [account, subscriptions] = await Promise.all([
    transport(adapter, credential, { signal, project }),
    transport(adapter, credential, { signal, project, part: 'subscriptions' }).catch(err => {
      if (['PROVIDER_CANCELED', 'PROVIDER_AUTH_REQUIRED', 'PROVIDER_ACCESS_DENIED', 'PROVIDER_RATE_LIMITED', 'PROVIDER_REDIRECT_REJECTED'].includes(err?.message)) throw err;
      return null;
    })
  ]);
  return { raw: { account, subscriptions } };
}

function devinEnterprise(raw) {
  const totalAcus = amount(raw.total_acus);
  if (totalAcus === null) fail();
  const balances = [{ id: 'total-acus', label: '企业累计 ACU 消耗', kind: 'unknown', unit: 'credits', used: totalAcus, remainingMode: 'reported-only' }];
  if (record(raw.consumption_by_date)) {
    const keys = Object.keys(raw.consumption_by_date).sort();
    const latestDay = keys[keys.length - 1];
    if (latestDay) {
      const dayAcus = amount(raw.consumption_by_date[latestDay]);
      if (dayAcus !== null) balances.push({ id: 'latest-day-acus', label: `最近一天 (${latestDay})`, kind: 'unknown', unit: 'credits', used: dayAcus, remainingMode: 'reported-only' });
    }
  }
  if (record(raw.acus_by_product)) {
    for (const [key, label] of [['devin', 'Devin 会话'], ['automation', '自动化任务'], ['terminal', 'Terminal'], ['review', 'Devin Review']]) {
      if (raw.acus_by_product[key] != null) {
        const acus = amount(raw.acus_by_product[key]);
        if (acus !== null && acus !== '0') balances.push({ id: 'product-' + key, label, kind: 'unknown', unit: 'credits', used: acus, remainingMode: 'reported-only' });
      }
    }
  }
  return { pools: [pool('devin-acus', 'Devin 企业 ACU 消耗', 'workspace', [], balances)], incomplete: true };
}

module.exports = {
  droidApi, openrouterCredits, openrouterKey, ollamaCloud, minimaxPlan, volcengineArk,
  openaiOrgCosts, zenmuxPayg, zenmuxSubscription, newapiSelf, aihubmixKey,
  newapiBilling, readNewapiBilling, sub2apiAccount, readSub2apiAccount, devinEnterprise
};
