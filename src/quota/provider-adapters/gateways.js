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

function expandEmbeddedJson(value, depth = 0) {
  if (depth >= 6 || value == null) return value;
  if (typeof value === 'string') {
    const trimmed = value.trim();
    if ((trimmed.startsWith('{') && trimmed.endsWith('}')) || (trimmed.startsWith('[') && trimmed.endsWith(']'))) {
      try { return expandEmbeddedJson(JSON.parse(trimmed), depth + 1); } catch { return value; }
    }
    return value;
  }
  if (Array.isArray(value)) return value.slice(0, 64).map(v => expandEmbeddedJson(v, depth + 1));
  if (record(value)) {
    const out = {};
    for (const [k, v] of Object.entries(value)) out[k] = expandEmbeddedJson(v, depth + 1);
    return out;
  }
  return value;
}

function findDeepKey(node, keys, depth = 0) {
  if (depth >= 8 || node == null) return undefined;
  if (Array.isArray(node)) {
    for (const item of node) { const found = findDeepKey(item, keys, depth + 1); if (found !== undefined) return found; }
    return undefined;
  }
  if (!record(node)) return undefined;
  for (const k of keys) if (Object.hasOwn(node, k) && node[k] !== undefined && node[k] !== null) return node[k];
  for (const v of Object.values(node)) {
    const found = findDeepKey(v, keys, depth + 1);
    if (found !== undefined) return found;
  }
  return undefined;
}

function findDeepObjectWithAny(node, keys, depth = 0) {
  if (depth >= 8 || node == null) return null;
  if (Array.isArray(node)) {
    for (const item of node) { const found = findDeepObjectWithAny(item, keys, depth + 1); if (found) return found; }
    return null;
  }
  if (!record(node)) return null;
  if (keys.some(k => Object.hasOwn(node, k) && node[k] !== undefined && node[k] !== null)) return node;
  for (const v of Object.values(node)) {
    const found = findDeepObjectWithAny(v, keys, depth + 1);
    if (found) return found;
  }
  return null;
}

function nonNegNum(v) {
  if (typeof v === 'number') return Number.isFinite(v) && v >= 0 ? v : null;
  if (typeof v === 'string' && v.trim()) {
    const n = Number(v.trim().replace(/,/g, ''));
    return Number.isFinite(n) && n >= 0 ? n : null;
  }
  return null;
}

function qwenCodingPlan(raw) {
  const expanded = expandEmbeddedJson(raw);
  if (!record(expanded)) fail();
  const code = findDeepKey(expanded, ['statusCode', 'status_code', 'code']);
  const codeNum = typeof code === 'number' ? code : (typeof code === 'string' && /^\d+$/.test(code.trim()) ? Number(code.trim()) : null);
  const msg = String(findDeepKey(expanded, ['statusMessage', 'status_msg', 'message', 'msg', 'errorMsg']) || '');
  const lowMsg = msg.toLowerCase();
  if (codeNum === 401 || codeNum === 403 || /unauthorized|invalid.?api.?key|not.?login|login.?required|console session/.test(lowMsg)) {
    throw Error('PROVIDER_AUTH_REQUIRED');
  }
  if (codeNum !== null && codeNum !== 0 && codeNum !== 200) fail();
  const instancesRaw = findDeepKey(expanded, ['codingPlanInstanceInfos', 'coding_plan_instance_infos']);
  const instances = Array.isArray(instancesRaw) ? instancesRaw.filter(record) : [];
  let selected = instances[0] || null;
  for (const inst of instances) {
    const st = String(inst.status ?? inst.instanceStatus ?? '').toUpperCase();
    if (st === 'VALID' || st === 'ACTIVE' || inst.isActive === true || inst.active === true) { selected = inst; break; }
  }
  const quotaObj = (selected && findDeepObjectWithAny(selected, ['per5HourTotalQuota', 'perFiveHourTotalQuota', 'perWeekTotalQuota', 'perBillMonthTotalQuota', 'perMonthTotalQuota']))
    || findDeepObjectWithAny(expanded, ['per5HourTotalQuota', 'perFiveHourTotalQuota', 'perWeekTotalQuota', 'perBillMonthTotalQuota', 'perMonthTotalQuota']);
  if (!quotaObj) fail();
  const windows = [];
  const specs = [
    ['five-hour', '5 小时', 'primary', 300, ['per5HourUsedQuota', 'perFiveHourUsedQuota'], ['per5HourTotalQuota', 'perFiveHourTotalQuota'], ['per5HourQuotaNextRefreshTime', 'perFiveHourQuotaNextRefreshTime']],
    ['weekly', '每周', 'secondary', 10080, ['perWeekUsedQuota'], ['perWeekTotalQuota'], ['perWeekQuotaNextRefreshTime']],
    ['monthly', '每月', 'secondary', null, ['perBillMonthUsedQuota', 'perMonthUsedQuota'], ['perBillMonthTotalQuota', 'perMonthTotalQuota'], ['perBillMonthQuotaNextRefreshTime', 'perMonthQuotaNextRefreshTime']]
  ];
  for (const [id, label, role, duration, usedKeys, totalKeys, resetKeys] of specs) {
    const total = totalKeys.map(k => nonNegNum(quotaObj[k])).find(v => v !== null && v > 0);
    if (total == null) continue;
    const used = usedKeys.map(k => nonNegNum(quotaObj[k])).find(v => v !== null) ?? 0;
    const usedPercent = Math.min(100, Math.max(0, (used / total) * 100));
    const resetRaw = resetKeys.map(k => quotaObj[k]).find(v => v !== undefined && v !== null);
    windows.push({ id, label, role, cadence: duration === 300 ? 'rolling' : 'calendar', durationMins: duration, unit: 'percent', usedPercent, resetsAt: parseEpochIso(resetRaw) });
  }
  const planName = [selected, expanded].map(src => src && findDeepKey(src, ['planName', 'plan_name', 'packageName', 'package_name', 'instanceName', 'instance_name'])).find(v => typeof v === 'string' && v.trim());
  const stStr = String((selected && (selected.status ?? selected.instanceStatus)) || '').toUpperCase();
  const entitlementState = (stStr === 'VALID' || stStr === 'ACTIVE') ? 'active' : (stStr === 'EXPIRED' || stStr === 'INVALID') ? 'expired' : 'unknown';
  return { pools: [pool('qwen-coding-plan', '百炼 Coding Plan', 'account', windows, [])], incomplete: false, entitlementState, ...(planName ? { plan: planName.trim() } : {}) };
}

function mistralWeb(raw) {
  const pools = [];
  const vibeRoot = raw.vibe;
  const vibeEntry = Array.isArray(vibeRoot) ? vibeRoot[0] : vibeRoot;
  const vibeJson = vibeEntry?.result?.data?.json;
  if (record(vibeJson)) {
    const pct = parsePercentFlex(vibeJson.usagePercentage);
    if (pct !== null) {
      pools.push(pool('mistral-vibe', 'Mistral Vibe 订阅', 'account', [{ id: 'vibe-cycle', label: 'Vibe 周期额度', role: 'primary', cadence: 'calendar', durationMins: null, unit: 'percent', usedPercent: pct, resetsAt: parseEpochIso(vibeJson.resetAt) }], []));
    }
  }
  const cr = record(raw.credits) ? raw.credits : null;
  if (cr && cr.walletAmount !== undefined && cr.walletAmount !== null) {
    const wallet = Number(cr.walletAmount);
    const notes = cr.creditNotesAmount != null ? Number(cr.creditNotesAmount) : 0;
    const ongoing = cr.ongoingUsageBalance != null ? Number(cr.ongoingUsageBalance) : 0;
    if (Number.isFinite(wallet) && Number.isFinite(notes) && Number.isFinite(ongoing)) {
      const avail = Math.max(0, wallet + notes - ongoing);
      const remStr = amount(avail.toFixed(6));
      if (remStr !== null) {
        const cur = currencyCode(cr.currency, 'EUR');
        const balances = [{ id: 'wallet', label: '钱包可用余额', kind: 'purchased', unit: 'currency', currency: cur, remaining: remStr }];
        if (ongoing > 0) {
          const usedStr = amount(ongoing.toFixed(6));
          if (usedStr !== null) balances.push({ id: 'ongoing', label: '当期进行中消费', kind: 'unknown', unit: 'currency', currency: cur, used: usedStr, remainingMode: 'reported-only' });
        }
        pools.push(pool('mistral-credits', 'Mistral 钱包余额', 'account', [], balances));
      }
    }
  }
  return { pools, incomplete: !record(vibeJson) || !cr };
}

async function readMistralWeb({ adapter, credential, signal, project, transport }) {
  const fatal = err => ['PROVIDER_CANCELED', 'PROVIDER_AUTH_REQUIRED', 'PROVIDER_ACCESS_DENIED', 'PROVIDER_RATE_LIMITED', 'PROVIDER_REDIRECT_REJECTED'].includes(err?.message);
  let vibeErr = null, creditsErr = null;
  const [vibe, credits] = await Promise.all([
    transport(adapter, credential, { signal, project }).catch(err => { vibeErr = err; return null; }),
    transport(adapter, credential, { signal, project, part: 'credits' }).catch(err => { creditsErr = err; return null; })
  ]);
  if (vibeErr?.message === 'PROVIDER_CANCELED' || creditsErr?.message === 'PROVIDER_CANCELED') throw vibeErr?.message === 'PROVIDER_CANCELED' ? vibeErr : creditsErr;
  if (vibe === null && credits === null) throw (vibeErr && fatal(vibeErr) ? vibeErr : creditsErr || vibeErr || Error('PROVIDER_REQUEST_FAILED'));
  return { raw: { vibe, credits } };
}

function grokCli(raw) {
  const billing = record(raw.billing) ? raw.billing : raw;
  const settings = record(raw.settings) ? raw.settings : null;
  const cfg = record(billing.config) ? billing.config : null;
  if (!cfg) fail();
  const pools = [];
  const startIso = parseEpochIso(cfg.currentPeriod?.start ?? cfg.billingPeriodStart);
  const endIso = parseEpochIso(cfg.currentPeriod?.end ?? cfg.billingPeriodEnd);
  let durationMins = null;
  if (startIso && endIso) {
    const mins = Math.floor((Date.parse(endIso) - Date.parse(startIso)) / 60000);
    if (mins > 0 && mins <= 525600) durationMins = mins;
  }
  let pct = parsePercentFlex(cfg.creditUsagePercent);
  if (pct === null) {
    const cap = nonNegNum(cfg.onDemandCap?.val), used = nonNegNum(cfg.onDemandUsed?.val);
    if (cap !== null && cap > 0 && used !== null) pct = Math.min(100, Math.max(0, (used / cap) * 100));
  }
  if (pct !== null) {
    pools.push(pool('grok-period', 'Grok 订阅周期额度', 'account', [{ id: 'credits-period', label: '周期额度', role: 'primary', cadence: 'calendar', durationMins, unit: 'percent', usedPercent: pct, resetsAt: endIso }], []));
  }
  if (record(cfg.prepaidBalance)) {
    const rawVal = cfg.prepaidBalance.val;
    const usd = rawVal === undefined ? '0' : cents(rawVal);
    if (usd !== null) {
      pools.push(pool('grok-prepaid', 'Grok 预付余额', 'account', [], [{ id: 'prepaid', label: '预付余额', kind: 'purchased', unit: 'currency', currency: 'USD', remaining: usd }]));
    }
  }
  const tier = [cfg.subscriptionTier, billing.subscriptionTier, settings?.subscriptionTier, settings?.plan].find(v => typeof v === 'string' && v.trim());
  return { pools, incomplete: false, ...(tier ? { plan: tier.trim() } : {}) };
}

async function readGrokCli({ adapter, credential, signal, project, transport }) {
  const [billing, settings] = await Promise.all([
    transport(adapter, credential, { signal, project }),
    transport(adapter, credential, { signal, project, part: 'settings' }).catch(err => {
      if (['PROVIDER_CANCELED', 'PROVIDER_AUTH_REQUIRED', 'PROVIDER_ACCESS_DENIED', 'PROVIDER_RATE_LIMITED', 'PROVIDER_REDIRECT_REJECTED'].includes(err?.message)) throw err;
      return null;
    })
  ]);
  return { raw: { billing, settings } };
}

function commandcodeBilling(raw) {
  const root = record(raw.credits) && record(raw.credits.credits) ? raw.credits : raw;
  const cr = record(root.credits) ? root.credits : null;
  if (!cr) fail();
  const wl = record(root.windowLimits) ? root.windowLimits : (record(cr.windowLimits) ? cr.windowLimits : null);
  const windows = [];
  if (wl) {
    for (const [k, id, label, role, dur] of [['fiveHour', 'five-hour', '5 小时', 'primary', 300], ['weekly', 'weekly', '每周', 'secondary', 10080]]) {
      const w = wl[k];
      if (!record(w)) continue;
      const cap = nonNegNum(w.cap);
      if (cap === null || cap <= 0) continue;
      const used = nonNegNum(w.used) ?? 0;
      windows.push({ id, label, role, cadence: 'rolling', durationMins: dur, unit: 'percent', usedPercent: Math.min(100, Math.max(0, (used / cap) * 100)), resetsAt: parseEpochIso(w.resetAt) });
    }
  }
  const balances = [];
  const monthlyRem = cr.monthlyCredits != null ? amount(cr.monthlyCredits) : null;
  const monthlyGranted = cr.monthlyCreditsGranted != null ? amount(cr.monthlyCreditsGranted) : null;
  if (monthlyRem !== null) {
    balances.push({ id: 'monthly', label: '月度剩余积分', kind: 'subscription', unit: 'currency', currency: 'USD', remaining: monthlyRem, ...(monthlyGranted !== null ? { total: monthlyGranted } : {}) });
  }
  const purchased = cr.purchasedCredits != null ? amount(cr.purchasedCredits) : null;
  if (purchased !== null && purchased !== '0') {
    balances.push({ id: 'purchased', label: '加购积分余额', kind: 'purchased', unit: 'currency', currency: 'USD', remaining: purchased });
  }
  const pools = [];
  if (windows.length || balances.length) pools.push(pool('commandcode-credits', 'Command Code 额度', 'account', windows, balances));
  const sub = record(raw.subscriptions) && raw.subscriptions.success === true && record(raw.subscriptions.data) ? raw.subscriptions.data : null;
  const plan = typeof sub?.planId === 'string' && sub.planId.trim() ? sub.planId.trim() : null;
  const st = String(sub?.status || '').toLowerCase();
  const entitlementState = st === 'active' || st === 'trialing' ? 'active' : st === 'canceled' || st === 'expired' ? 'expired' : 'unknown';
  const validUntil = sub?.currentPeriodEnd != null ? parseEpochIso(sub.currentPeriodEnd) : null;
  return { pools, incomplete: !record(raw.subscriptions), entitlementState, ...(plan ? { plan } : {}), ...(validUntil ? { validUntil } : {}) };
}

async function readCommandcodeBilling({ adapter, credential, signal, project, transport }) {
  const [credits, subscriptions] = await Promise.all([
    transport(adapter, credential, { signal, project }),
    transport(adapter, credential, { signal, project, part: 'subscriptions' }).catch(err => {
      if (['PROVIDER_CANCELED', 'PROVIDER_AUTH_REQUIRED', 'PROVIDER_ACCESS_DENIED', 'PROVIDER_RATE_LIMITED', 'PROVIDER_REDIRECT_REJECTED'].includes(err?.message)) throw err;
      return null;
    })
  ]);
  return { raw: { credits, subscriptions } };
}

function ampApi(raw) {
  if (raw.ok === false) {
    if (raw.error?.code === 'auth-required') throw Error('PROVIDER_AUTH_REQUIRED');
    fail();
  }
  const rawText = raw.result?.displayText;
  if (typeof rawText !== 'string' || !rawText.trim()) fail();
  const ansiRe = new RegExp(String.fromCharCode(27) + '\\[[0-9;]*[A-Za-z]', 'g');
  const text = rawText.replace(ansiRe, '').replace(/\*\*/g, '');
  const pools = [], balances = [];
  let plan = null;
  const num = s => { const n = Number(String(s || '').replace(/,/g, '')); return Number.isFinite(n) && n >= 0 ? n : null; };
  const tierMatch = /^\s*Amp\s+([^\r\n]+?)\s+Tier:\s*agent\s+usage\s+\$?([0-9][0-9,]*(?:\.[0-9]+)?)\s+of\s+\$?([0-9][0-9,]*(?:\.[0-9]+)?)\s+remaining([^\r\n]*)/im.exec(text);
  if (tierMatch) {
    plan = tierMatch[1].trim();
    const rem = num(tierMatch[2]), lim = num(tierMatch[3]), rest = tierMatch[4] || '';
    const windows = [];
    if (rem !== null && lim !== null && lim > 0) {
      const periodEnd = /\bperiod\s+\d{4}-\d{2}-\d{2}\s+to\s+(\d{4}-\d{2}-\d{2})\b/i.exec(rest);
      const resetsAt = periodEnd ? parseEpochIso(periodEnd[1] + 'T00:00:00Z') : null;
      windows.push({ id: 'agent', label: 'Agent 额度', role: 'primary', cadence: 'calendar', durationMins: null, unit: 'percent', usedPercent: Math.min(100, Math.max(0, ((lim - rem) / lim) * 100)), resetsAt });
      const orbM = /\borb\s+usage\s+([0-9][0-9,]*(?:\.[0-9]+)?)h\s+of\s+([0-9][0-9,]*(?:\.[0-9]+)?)h\b/i.exec(rest);
      if (orbM) {
        const oRem = num(orbM[1]), oLim = num(orbM[2]);
        if (oRem !== null && oLim !== null && oLim > 0) {
          windows.push({ id: 'orb', label: 'Orb 小时', role: 'secondary', cadence: 'calendar', durationMins: null, unit: 'percent', usedPercent: Math.min(100, Math.max(0, ((oLim - oRem) / oLim) * 100)), resetsAt });
        }
      }
    }
    if (windows.length) pools.push(pool('amp-subscription', `Amp ${plan} 订阅`, 'account', windows, []));
  } else {
    const subM = /^\s*(?:Subscription\s+(.+?)|Amp\s+(.+?)\s+Subscription):\s*([0-9][0-9,]*(?:\.[0-9]+)?)\s*%\s+other\s+usage\s+and\s+([0-9][0-9,]*(?:\.[0-9]+)?)\s*%\s+orb\s+usage\s+remaining/im.exec(text);
    if (subM) {
      plan = (subM[1] || subM[2] || '').trim();
      const oRem = num(subM[3]), orbRem = num(subM[4]);
      const windows = [];
      if (oRem !== null) windows.push({ id: 'other', label: '订阅额度', role: 'primary', unit: 'percent', usedPercent: Math.min(100, Math.max(0, 100 - oRem)), resetsAt: null });
      if (orbRem !== null) windows.push({ id: 'orb', label: 'Orb 额度', role: 'secondary', unit: 'percent', usedPercent: Math.min(100, Math.max(0, 100 - orbRem)), resetsAt: null });
      if (windows.length) pools.push(pool('amp-subscription', `Amp ${plan} 订阅`, 'account', windows, []));
    }
  }
  const freeUsd = /^\s*Amp Free:\s*\$?([0-9][0-9,]*(?:\.[0-9]+)?)\s*\/\s*\$?([0-9][0-9,]*(?:\.[0-9]+)?)\s+remaining/im.exec(text);
  const freePct = /^\s*Amp Free:\s*([0-9][0-9,]*(?:\.[0-9]+)?)\s*%\s+remaining/im.exec(text);
  if (freeUsd) {
    const rem = num(freeUsd[1]), q = num(freeUsd[2]);
    if (rem !== null && q !== null && q > 0) {
      pools.push(pool('amp-free', 'Amp Free', 'account', [{ id: 'free', label: 'Amp Free', role: pools.length ? 'secondary' : 'primary', cadence: 'rolling', durationMins: 1440, unit: 'percent', usedPercent: Math.min(100, Math.max(0, ((q - rem) / q) * 100)), resetsAt: null }], []));
    }
  } else if (freePct) {
    const rem = num(freePct[1]);
    if (rem !== null) {
      pools.push(pool('amp-free', 'Amp Free', 'account', [{ id: 'free', label: 'Amp Free', role: pools.length ? 'secondary' : 'primary', cadence: 'rolling', durationMins: 1440, unit: 'percent', usedPercent: Math.min(100, Math.max(0, 100 - rem)), resetsAt: null }], []));
    }
  }
  const indM = /^\s*Individual credits:\s*\$?([0-9][0-9,]*(?:\.[0-9]+)?)\s+remaining/im.exec(text);
  if (indM) {
    const val = amount(indM[1].replace(/,/g, ''));
    if (val !== null) balances.push({ id: 'individual', label: '个人 Credits', kind: 'purchased', unit: 'currency', currency: 'USD', remaining: val });
  }
  const wsRe = /^\s*Workspace\s+(.+?):\s*\$?([0-9][0-9,]*(?:\.[0-9]+)?)\s+remaining/gim;
  let wsM, wsIdx = 0;
  while ((wsM = wsRe.exec(text)) !== null && wsIdx < 16) {
    const val = amount(wsM[2].replace(/,/g, ''));
    if (val !== null) balances.push({ id: 'ws-' + wsIdx, label: `工作区 · ${wsM[1].trim().slice(0, 40)}`, kind: 'purchased', unit: 'currency', currency: 'USD', remaining: val });
    wsIdx++;
  }
  if (balances.length) pools.push(pool('amp-credits', 'Amp Credits 余额', 'account', [], balances));
  return { pools, incomplete: false, ...(plan ? { plan } : {}) };
}

function museOauth(raw) {
  // Security: strictly project subscription usage fields only; never read or expose any model API key.
  const usage = record(raw.subs_usage) ? raw.subs_usage : null;
  const windows = [];
  if (usage) {
    for (const [k, id, label, role, dur] of [['window', 'five-hour', '5 小时', 'primary', 300], ['weekly', 'weekly', '每周', 'secondary', 10080]]) {
      const w = usage[k];
      if (!record(w)) continue;
      const pct = parsePercentFlex(w.used_percent);
      if (pct === null) continue;
      windows.push({ id, label, role, cadence: 'rolling', durationMins: dur, unit: 'percent', usedPercent: pct, resetsAt: parseEpochIso(w.resets_at) });
    }
  }
  const plan = typeof raw.subs_tier_name === 'string' && raw.subs_tier_name.trim() ? raw.subs_tier_name.trim() : null;
  const entitlementState = raw.is_subs_active === true ? 'active' : raw.is_subs_active === false ? 'expired' : 'unknown';
  return { pools: windows.length ? [pool('muse-sub', 'Muse Code 订阅额度', 'account', windows, [])] : [], incomplete: false, entitlementState, ...(plan ? { plan } : {}) };
}

function aicodemirrorWeb(raw) {
  const crRoot = record(raw.credits) ? raw.credits : raw;
  const profRoot = record(raw.profile) ? raw.profile : null;
  if (typeof crRoot.error === 'string' && /unauth|forbidden|login/i.test(crRoot.error)) throw Error('PROVIDER_AUTH_REQUIRED');
  const cr = record(crRoot.data) ? crRoot.data : crRoot;
  const prof = profRoot && record(profRoot.data) ? profRoot.data : profRoot;
  const balances = [], windows = [];
  const remRaw = cr.remainingCredits ?? cr.remaining_credits ?? cr.credits ?? cr.availableCredits ?? cr.available_credits ?? cr.balance;
  const totalRaw = cr.totalCredits ?? cr.total_credits ?? cr.monthlyCredits ?? cr.monthly_credits;
  const usedRaw = cr.usedCredits ?? cr.used_credits;
  if (remRaw !== undefined && remRaw !== null) {
    const rem = amount(remRaw); if (rem === null) fail();
    const total = totalRaw != null ? amount(totalRaw) : null;
    const used = usedRaw != null ? amount(usedRaw) : null;
    balances.push({ id: 'credits', label: '剩余积分', kind: 'purchased', unit: 'credits', remaining: rem, ...(total !== null ? { total } : {}), ...(used !== null ? { used } : {}) });
  }
  for (const [keys, id, label, kind] of [[['paygoCredits', 'paygo_credits'], 'paygo', '按量积分（PAYGO）', 'purchased'], [['subscriptionCredits', 'subscription_credits', 'planCredits', 'plan_credits'], 'subscription', '套餐积分', 'subscription']]) {
    const v = keys.map(k => cr[k]).find(x => x !== undefined && x !== null);
    if (v !== undefined) {
      const rem = amount(v);
      if (rem !== null && rem !== '0') balances.push({ id, label, kind, unit: 'credits', remaining: rem });
    }
  }
  for (const [usedKey, limitKey, resetKey, id, label, role, dur] of [['dailyUsed', 'dailyLimit', 'dailyResetAt', 'daily', '每日额度', 'primary', 1440], ['weeklyUsed', 'weeklyLimit', 'weeklyResetAt', 'weekly', '每周额度', 'secondary', 10080]]) {
    const lim = nonNegNum(cr[limitKey]);
    if (lim !== null && lim > 0) {
      const used = nonNegNum(cr[usedKey]) ?? 0;
      windows.push({ id, label, role, cadence: 'calendar', durationMins: dur, unit: 'percent', usedPercent: Math.min(100, Math.max(0, (used / lim) * 100)), resetsAt: parseEpochIso(cr[resetKey]) });
    }
  }
  const pools = [];
  if (windows.length || balances.length) pools.push(pool('aicodemirror-credits', 'AICodeMirror 积分额度', 'account', windows, balances));
  const plan = [cr.plan, cr.planName, cr.plan_name, cr.tier, cr.subscriptionTier, prof?.plan, prof?.planName, prof?.tier, prof?.subscription?.plan].find(v => typeof v === 'string' && v.trim());
  const exp = [cr.expiresAt, cr.expires_at, cr.subscriptionExpiresAt, prof?.expiresAt, prof?.expires_at, prof?.subscription?.expiresAt].find(v => v !== undefined && v !== null);
  const validUntil = exp !== undefined ? parseEpochIso(exp) : null;
  const stStr = String(cr.status ?? prof?.status ?? prof?.subscription?.status ?? '').toLowerCase();
  const entitlementState = stStr === 'active' || stStr === 'valid' ? 'active' : stStr === 'expired' ? 'expired' : 'unknown';
  return { pools, incomplete: !prof, entitlementState, ...(plan ? { plan: plan.trim() } : {}), ...(validUntil ? { validUntil } : {}) };
}

async function readAicodemirrorWeb({ adapter, credential, signal, project, transport }) {
  const [credits, profile] = await Promise.all([
    transport(adapter, credential, { signal, project }),
    transport(adapter, credential, { signal, project, part: 'profile' }).catch(err => {
      if (['PROVIDER_CANCELED', 'PROVIDER_AUTH_REQUIRED', 'PROVIDER_ACCESS_DENIED', 'PROVIDER_RATE_LIMITED', 'PROVIDER_REDIRECT_REJECTED'].includes(err?.message)) throw err;
      return null;
    })
  ]);
  return { raw: { credits, profile } };
}

module.exports = {
  droidApi, openrouterCredits, openrouterKey, ollamaCloud, minimaxPlan, volcengineArk,
  openaiOrgCosts, zenmuxPayg, zenmuxSubscription, newapiSelf, aihubmixKey,
  newapiBilling, readNewapiBilling, sub2apiAccount, readSub2apiAccount, devinEnterprise,
  qwenCodingPlan, mistralWeb, readMistralWeb, grokCli, readGrokCli,
  commandcodeBilling, readCommandcodeBilling, ampApi, museOauth, aicodemirrorWeb, readAicodemirrorWeb
};
