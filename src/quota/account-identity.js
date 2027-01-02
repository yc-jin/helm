'use strict';

const SECRET_PREFIXES = [
  'sk-', 'sk_', 'ghp_', 'gho_', 'ghu_', 'ghs_', 'github_pat_', 'bearer ',
  'dca:', 'eyj', 'sgamp_', 'xai-', 'aiza', 'ya29.', 'sess-', 'ant-', 'ak-',
  'llm|', 'cog_', 'cc_'
];
const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const OPAQUE_ID_RE = /^(?:usr|user|org|wrk|acct|acc|uid|cus|sub|team|ws|proj|cli|id)[_-][a-z0-9]{8,}$/i;
const HEX_HASH_RE = /^[0-9a-f]{24,}$/i;
const AMP_SIGNED_IN_RE = /^\s*Signed\s+in\s+as\s+([^\r\n(]+)/im;

const record = value => value !== null && typeof value === 'object' && !Array.isArray(value);

function sanitizeAccountName(raw) {
  if (typeof raw !== 'string') return null;
  const cleaned = raw.replace(/\s+/g, ' ').trim();
  if (!cleaned || cleaned.length > 96) return null;
  for (let i = 0; i < cleaned.length; i++) {
    const code = cleaned.charCodeAt(i);
    if (code < 0x20 || code === 0x7f) return null;
  }
  const low = cleaned.toLowerCase();
  if (SECRET_PREFIXES.some(prefix => low.startsWith(prefix))) return null;
  if (UUID_RE.test(cleaned) || OPAQUE_ID_RE.test(cleaned) || HEX_HASH_RE.test(cleaned)) return null;
  if (/^(?:null|undefined|none|unknown|anonymous|guest|n\/a)$/i.test(cleaned)) return null;
  return cleaned;
}

function decodeBase64UrlJson(segment) {
  if (typeof segment !== 'string' || segment.length < 8 || segment.length > 16384) return null;
  if (!/^[A-Za-z0-9_-]+={0,2}$/.test(segment)) return null;
  try {
    const padded = segment.replace(/-/g, '+').replace(/_/g, '/') + '='.repeat((4 - (segment.length % 4)) % 4);
    const parsed = JSON.parse(Buffer.from(padded, 'base64').toString('utf8'));
    return record(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

function extractJwtAccountName(token) {
  if (typeof token !== 'string' || !token) return null;
  let candidate = token.trim();
  // Cursor cookie format: WorkosCursorSessionToken=<sub%3A%3Ajwt>
  const cursorMatch = /(?:^|;\s*)WorkosCursorSessionToken=([^;]+)/.exec(candidate);
  if (cursorMatch) {
    try { candidate = decodeURIComponent(cursorMatch[1]); } catch { candidate = cursorMatch[1]; }
    const sep = candidate.indexOf('::');
    if (sep >= 0) candidate = candidate.slice(sep + 2);
  }
  const parts = candidate.split('.');
  if (parts.length !== 3) return null;
  const payload = decodeBase64UrlJson(parts[1]);
  if (!payload) return null;
  for (const key of ['email', 'preferred_username', 'upn', 'name', 'nickname', 'given_name', 'username', 'login']) {
    const hit = sanitizeAccountName(payload[key]);
    if (hit) return hit;
  }
  return null;
}

const IDENTITY_KEYS = [
  'email', 'userEmail', 'user_email', 'emailAddress', 'email_address', 'billingEmail', 'customerEmail',
  'login', 'githubLogin', 'github_login',
  'username', 'userName', 'user_name',
  'nickName', 'nickname', 'NickName', 'UserName',
  'displayName', 'display_name', 'DisplayName',
  'accountName', 'account_name', 'AccountName',
  'fullName', 'full_name',
  'organizationName', 'organization_name', 'orgName', 'org_name',
  'workspaceName', 'workspace_name',
  'mobile', 'phone', 'name'
];

const IDENTITY_CONTAINERS = [
  '_authMe', '_user', 'userStatus', 'userInfo', 'user_info', 'user', 'account',
  'profile', 'viewer', 'me', 'member', 'owner', 'settings', 'biz_data',
  'subscriptions', 'credits', 'data', 'result', 'Response', 'Data', 'organization', 'workspace'
];

const SKIP_KEYS = new Set([
  'pools', 'windows', 'balances', 'buckets', 'models', 'limits', 'items',
  'packages', 'Packages', 'Accounts', 'accounts', 'groups', 'clientModelConfigs',
  'codingPlanInstanceInfos', 'planInfo', 'plans', 'subscriptions_list', 'quotas', 'QuotaUsage'
]);

function pickDirect(obj, allowBareName) {
  if (!record(obj)) return null;
  for (const key of IDENTITY_KEYS) {
    if (key === 'name' && !allowBareName) continue;
    const hit = sanitizeAccountName(obj[key]);
    if (hit) return hit;
  }
  return null;
}

function searchIdentity(node, depth = 0, insideUserContainer = false) {
  if (depth > 4 || node == null) return null;
  if (Array.isArray(node)) {
    if (node.length === 1) return searchIdentity(node[0], depth + 1, insideUserContainer);
    return null;
  }
  if (!record(node)) return null;
  const direct = pickDirect(node, insideUserContainer);
  if (direct) return direct;
  for (const containerKey of IDENTITY_CONTAINERS) {
    if (!Object.hasOwn(node, containerKey) || SKIP_KEYS.has(containerKey)) continue;
    const child = node[containerKey];
    if (child == null) continue;
    const isUserObj = ['_authMe', '_user', 'userStatus', 'userInfo', 'user_info', 'user', 'account', 'profile', 'viewer', 'me', 'member', 'owner', 'organization', 'workspace'].includes(containerKey);
    const hit = searchIdentity(child, depth + 1, insideUserContainer || isUserObj);
    if (hit) return hit;
  }
  return null;
}

function extractAmpAccountName(raw) {
  const displayText = raw?.result?.displayText;
  if (typeof displayText !== 'string') return null;
  const ansiRe = new RegExp(String.fromCharCode(27) + '\\[[0-9;]*[A-Za-z]', 'g');
  const cleaned = displayText.replace(ansiRe, '').replace(/\*\*/g, '');
  const m = AMP_SIGNED_IN_RE.exec(cleaned);
  return m ? sanitizeAccountName(m[1]) : null;
}

function extractFromContext(context) {
  if (!record(context)) return null;
  const direct = sanitizeAccountName(context.accountName);
  if (direct) return direct;
  for (const nestedKey of ['desktop', 'cursor', 'console', 'zcode', 'antigravityProfile', 'oauth']) {
    const child = context[nestedKey];
    if (!record(child)) continue;
    for (const k of ['accountName', 'displayName', 'email', 'orgName', 'name', 'nickname', 'nickName', 'username']) {
      const hit = sanitizeAccountName(child[k]);
      if (hit) return hit;
    }
    const idTok = child.id_token || child.idToken || child.token?.id_token || child.token?.idToken;
    const jwtHit = extractJwtAccountName(idTok);
    if (jwtHit) return jwtHit;
  }
  return null;
}

function extractAccountName(adapter, raw, credential = null, context = null) {
  if (adapter === 'amp-api') {
    const amp = extractAmpAccountName(raw);
    if (amp) return amp;
  }
  if (adapter === 'openrouter-key') {
    const label = sanitizeAccountName(raw?.data?.label);
    if (label) return label;
  }
  if (adapter === 'copilot-api') {
    const hit = sanitizeAccountName(raw?._user?.login)
      || sanitizeAccountName(raw?.login)
      || sanitizeAccountName(raw?._user?.name)
      || sanitizeAccountName(raw?._user?.email);
    if (hit) return hit;
  }
  if (adapter === 'cursor-web') {
    const hit = sanitizeAccountName(raw?._authMe?.email)
      || sanitizeAccountName(raw?._authMe?.name)
      || sanitizeAccountName(raw?.email)
      || sanitizeAccountName(raw?._planInfo?.email)
      || sanitizeAccountName(raw?._planInfo?.userEmail);
    if (hit) return hit;
  }
  if (adapter === 'mistral-web') {
    const vibeEntry = Array.isArray(raw?.vibe) ? raw.vibe[0] : raw?.vibe;
    const vibeJson = vibeEntry?.result?.data?.json;
    const hit = searchIdentity(vibeJson, 0, false) || searchIdentity(raw?.credits, 0, false);
    if (hit) return hit;
  }
  if (adapter === 'gemini-web' && Array.isArray(raw)) {
    for (const item of raw.slice(0, 8)) {
      const hit = searchIdentity(item?.data?.viewer, 0, true);
      if (hit) return hit;
    }
  }
  const fromRaw = searchIdentity(raw, 0, false);
  if (fromRaw) return fromRaw;
  const fromCtx = extractFromContext(context);
  if (fromCtx) return fromCtx;
  if (typeof credential === 'string') {
    const fromJwt = extractJwtAccountName(credential);
    if (fromJwt) return fromJwt;
  }
  return null;
}

module.exports = {
  sanitizeAccountName,
  extractJwtAccountName,
  extractAccountName,
};
