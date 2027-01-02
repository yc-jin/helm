'use strict';
const https = require('node:https');
const crypto = require('node:crypto');
const { httpsRequest } = require('./http-client');
const { routes } = require('./provider-catalog');
const { normalizeCredential } = require('./provider-credentials');
const { validGatewayBaseUrl } = require('./provider-secret-store');
const { quotaJSON } = require('./quota-json');
const { defaults: protocolDefaults, claudeOAuthUserAgent, detectZCodeVersion } = require('./system-tools');
function credential(value) { return typeof value === 'string' && value.length >= 8 && value.length <= 16384 && !/[\x00-\x20\x7f-\uffff]/.test(value); }
const validProject = value => typeof value === 'string' && /^[a-z][a-z0-9-]{4,98}[a-z0-9]$/.test(value);
const ALLOWED_XAI_EDGE_ORIGIN = /^https:\/\/[a-z0-9-]+(?:\.[a-z0-9-]+)*\.(?:x\.ai|grok\.com|cursor\.sh|cursor\.com)$/i;
function extractCookieValue(cookie, target) {
  for (const part of String(cookie || '').split(';')) {
    const i = part.indexOf('=');
    if (i > 0 && part.slice(0, i).trim().toLowerCase() === target.toLowerCase()) {
      const val = part.slice(i + 1).trim();
      if (val && /^[\x21-\x7e]+$/.test(val)) return val;
    }
  }
  return null;
}
function mistralConsoleCookie(cookie) {
  const kept = [];
  for (const part of String(cookie || '').split(';')) {
    const i = part.indexOf('=');
    if (i <= 0) continue;
    const name = part.slice(0, i).trim(), val = part.slice(i + 1).trim();
    const low = name.toLowerCase();
    if (val && (low === 'csrftoken' || low.startsWith('ory_session_'))) kept.push(name + '=' + val);
  }
  return kept.length ? kept.join('; ') : cookie;
}
function volcengineSigV4(rawCred, rawUrl, body, nowMs = Date.now()) {
  const sep = rawCred.indexOf(':');
  if (sep <= 0 || sep >= rawCred.length - 1) return null;
  const ak = rawCred.slice(0, sep), sk = rawCred.slice(sep + 1);
  const parsed = new URL(rawUrl);
  const iso = new Date(nowMs).toISOString().replace(/[-:]/g, '').replace(/\.\d+Z$/, 'Z');
  const shortDate = iso.slice(0, 8);
  const payloadHash = crypto.createHash('sha256').update(body).digest('hex');
  const query = [...parsed.searchParams.entries()].sort(([a, av], [b, bv]) => a < b ? -1 : a > b ? 1 : av < bv ? -1 : av > bv ? 1 : 0).map(([k, v]) => `${k}=${v}`).join('&');
  const signedHeaders = 'content-type;host;x-content-sha256;x-date';
  const canonicalHeaders = `content-type:application/json\nhost:${parsed.hostname}\nx-content-sha256:${payloadHash}\nx-date:${iso}\n`;
  const canonicalRequest = `POST\n${parsed.pathname || '/'}\n${query}\n${canonicalHeaders}\n${signedHeaders}\n${payloadHash}`;
  const scope = `${shortDate}/cn-beijing/ark/request`;
  const stringToSign = `HMAC-SHA256\n${iso}\n${scope}\n${crypto.createHash('sha256').update(canonicalRequest).digest('hex')}`;
  const hmac = (key, data) => crypto.createHmac('sha256', key).update(data).digest();
  const kDate = hmac(Buffer.from(sk, 'utf8'), shortDate);
  const kRegion = hmac(kDate, 'cn-beijing');
  const kService = hmac(kRegion, 'ark');
  const kSigning = hmac(kService, 'request');
  const signature = hmac(kSigning, stringToSign).toString('hex');
  return { 'X-Date': iso, 'X-Content-Sha256': payloadHash, Authorization: `HMAC-SHA256 Credential=${ak}/${scope}, SignedHeaders=${signedHeaders}, Signature=${signature}` };
}
function extractCursorJwt(cookie) {
  if (typeof cookie !== 'string') return null;
  const match = /(?:^|;\s*)WorkosCursorSessionToken=([^;\s]+)/.exec(cookie);
  if (!match) return null;
  const raw = match[1];
  const sep = raw.includes('%3A%3A') ? '%3A%3A' : raw.includes('::') ? '::' : null;
  const jwt = sep ? raw.slice(raw.indexOf(sep) + sep.length) : raw;
  return /^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$/.test(jwt) ? jwt : null;
}
function validXaiEdgeOrigin(value) {
  if (typeof value !== 'string' || !ALLOWED_XAI_EDGE_ORIGIN.test(value)) return null;
  try {
    const parsed = new URL(value);
    return parsed.protocol === 'https:' && parsed.pathname === '/' && !parsed.search && !parsed.hash && !parsed.username && !parsed.password ? parsed.origin : null;
  } catch { return null; }
}
function readProvider(adapter, token, { signal, project, part, organization, pageNumber, workbuddyAt = Date.now(), get = https.get, post = https.request, timeoutMs = 15000 } = {}) {
  token = normalizeCredential(adapter, token);
  if (!Object.hasOwn(routes, adapter) || !routes[adapter].url || !token) return Promise.reject(new Error('PROVIDER_CREDENTIAL_REQUIRED'));
  if (part !== undefined && !Object.hasOwn(routes[adapter].extra || {}, part)) return Promise.reject(new Error('PROVIDER_ACTION_INVALID'));
  if (pageNumber !== undefined && (adapter !== 'workbuddy-desktop' || !Number.isInteger(pageNumber) || pageNumber < 1 || pageNumber > 10) || adapter === 'workbuddy-desktop' && (!Number.isSafeInteger(workbuddyAt) || workbuddyAt < 0 || workbuddyAt > 8000000000000000)) return Promise.reject(new Error('PROVIDER_ACTION_INVALID'));
  if (organization !== undefined && (adapter !== 'claude-web' || !/^[a-f0-9-]{36}$/i.test(organization))) return Promise.reject(new Error('PROVIDER_ACTION_INVALID'));
  if (adapter === 'opencode-web' && part && !/^(?:wrk_|org_)[A-Za-z0-9_-]{1,100}$/.test(project?.workspace || '')) return Promise.reject(new Error('PROVIDER_ACTION_INVALID'));
  if (adapter === 'workbuddy-web' && (typeof project?.userAgent !== 'string' || !project.userAgent.length || project.userAgent.length > 512 || /[^\x20-\x7e]/.test(project.userAgent))) return Promise.reject(new Error('PROVIDER_ACTION_INVALID'));
  if (adapter === 'workbuddy-desktop' && !require('./workbuddy-client').desktopContext(project?.desktop)) return Promise.reject(new Error('PROVIDER_ACTION_INVALID'));
  if (adapter === 'zcode-device' && !require('./zcode-login').zcodeContext(project?.zcode)) return Promise.reject(new Error('PROVIDER_ACTION_INVALID'));
  if (adapter === 'opencode-zen' && !require('./opencode-console-login').consoleContext(project?.console)) return Promise.reject(new Error('PROVIDER_ACTION_INVALID'));
  const route = routes[adapter];
  let customUrl = null;
  if (route.customBaseUrl === 'required' || (route.customBaseUrl === 'optional' && project?.baseUrl != null)) {
    const base = validGatewayBaseUrl(project?.baseUrl);
    if (!base) return Promise.reject(new Error('PROVIDER_ACTION_INVALID'));
    const template = new URL(part ? route.extra[part] : route.url);
    customUrl = base + template.pathname + template.search;
  }
  if (route.requiresUserId && (typeof project?.userId !== 'string' || !/^[A-Za-z0-9_-]{1,64}$/.test(project.userId))) return Promise.reject(new Error('PROVIDER_ACTION_INVALID'));
  if (adapter === 'droid-api' && project?.organization != null && (typeof project.organization !== 'string' || !/^[A-Za-z0-9._-]{1,128}$/.test(project.organization))) return Promise.reject(new Error('PROVIDER_ACTION_INVALID'));
  const cursorEvents = adapter === 'cursor-web' && part === 'usageEvents';
  const cursorAuthMe = adapter === 'cursor-web' && part === 'authMe';
  const cursorGrokGrpc = adapter === 'cursor-web' && part === 'grokCredits';
  const cursorRpc = adapter === 'cursor-web' && part !== undefined && !cursorEvents && !cursorAuthMe;
  const cursorJwt = cursorRpc && !cursorGrokGrpc ? extractCursorJwt(token) : null;
  const xaiEdge = cursorGrokGrpc ? validXaiEdgeOrigin(project?.edgeBaseUrl) : null;
  const xaiBearer = cursorGrokGrpc && credential(project?.xaiToken) ? project.xaiToken : null;
  if (cursorRpc && ((!cursorGrokGrpc && !cursorJwt) || (cursorGrokGrpc && (!xaiEdge || !xaiBearer)))) return Promise.reject(new Error('PROVIDER_ACTION_INVALID'));
  if (signal?.aborted) return Promise.reject(new Error('PROVIDER_CANCELED'));
  if (routes[adapter].kind === 'google-internal' && !validProject(project) && !(project?.discover === true || part === 'bootstrap')) return Promise.reject(new Error('PROVIDER_ACTION_INVALID'));
  // Fixed quota capability: no caller URLs, ambient cookies, proxy env, redirects or
  // response bodies in errors. Credentials never cross to another host.
  const fmt = date => { const p = value => String(value).padStart(2, '0'); return `${date.getFullYear()}-${p(date.getMonth() + 1)}-${p(date.getDate())} ${p(date.getHours())}:${p(date.getMinutes())}:${p(date.getSeconds())}`; };
  const desktopBody = adapter === 'workbuddy-desktop' ? { PageNumber: pageNumber ?? 1, PageSize: 100, ProductCode: 'p_tcaca', Status: [0, 3], PackageEndTimeRangeBegin: fmt(new Date(workbuddyAt)), PackageEndTimeRangeEnd: fmt(new Date(workbuddyAt + 365 * 101 * 86400000)) } : null;
  const desktopHeaders = adapter === 'workbuddy-desktop' ? { 'X-User-Id': project.desktop.uid, ...(project.desktop.domain ? { 'X-Domain': project.desktop.domain } : {}), ...(project.desktop.enterpriseId ? { 'X-Enterprise-Id': project.desktop.enterpriseId, 'X-Tenant-Id': project.desktop.enterpriseId } : {}) } : {};
  if (adapter === 'opencode-zen') desktopHeaders['x-org-id'] = project.console.orgId;
  const zcodeVersion = adapter === 'zcode-device' ? detectZCodeVersion() : null;
  if (adapter === 'zcode-device') Object.assign(desktopHeaders, { 'X-Device-Mid': project.zcode.deviceMid, 'X-ZCode-App-Version': zcodeVersion, 'HTTP-Referer': 'https://zcode.z.ai', 'X-Platform': 'win32', 'X-Os-Category': 'windows' });
  if (cursorGrokGrpc) Object.assign(desktopHeaders, { 'x-grpc-web': '1', 'x-user-agent': 'connect-es/2.2.0' });
  else if (cursorRpc) desktopHeaders['Connect-Protocol-Version'] = '1';
  const cursorBody = cursorEvents ? { teamId: 0, page: Number.isInteger(project?.page) && project.page >= 1 && project.page <= 20 ? project.page : 1, pageSize: Number.isInteger(project?.pageSize) && project.pageSize >= 1 && project.pageSize <= 200 ? project.pageSize : 100 } : cursorRpc && !cursorGrokGrpc ? (part === 'prepaid' ? { limit: 1 } : part === 'xaiToken' ? { purpose: 'XAI_COMMERCE_BEARER_PURPOSE_PREPAID_TOP_UP' } : {}) : null;
  const fixedPostBody = adapter === 'qwen-bailian-cn'
    ? { queryCodingPlanInstanceInfoRequest: { commodityCode: 'sfm_codingplan_public_cn' } }
    : adapter === 'qwen-bailian-intl'
      ? { queryCodingPlanInstanceInfoRequest: { commodityCode: 'sfm_codingplan_public_intl' } }
      : adapter === 'amp-api'
        ? { method: 'userDisplayBalanceInfo', params: {} }
        : adapter === 'muse-oauth'
          ? { onboard: false }
          : null;
  const body = cursorGrokGrpc ? Buffer.from([0x00, 0x00, 0x00, 0x00, 0x02, 0x08, 0x01]) : (routes[adapter].method === 'POST' || cursorRpc || cursorEvents) ? JSON.stringify(fixedPostBody || cursorBody || desktopBody || (['workbuddy-web', 'volcengine-ark-web', 'volcengine-ark-api'].includes(adapter) ? {} : part === 'bootstrap' ? { metadata: { ideType: 'GEMINI_CLI', pluginType: 'GEMINI' } } : typeof project === 'string' ? { project } : {})) : null;
  const baseTargetUrl = organization ? 'https://claude.ai/api/organizations/' + organization + '/usage' : cursorGrokGrpc ? xaiEdge + '/grok_api_v2.GrokBuildBilling/GetGrokCreditsConfig' : customUrl || (part ? routes[adapter].extra[part] : routes[adapter].url);
  const url = adapter === 'openai-org-costs' && !part ? `${baseTargetUrl}?start_time=${Math.max(0, Math.floor(Date.now() / 1000) - 30 * 86400)}&bucket_width=1d&limit=31` : (adapter === 'newapi-billing' || adapter === 'packyapi-billing') && part === 'usage' ? `${baseTargetUrl}?start_date=${new Date(Date.now() - 30 * 86400000).toISOString().slice(0, 10)}&end_date=${new Date(Date.now() + 86400000).toISOString().slice(0, 10)}` : baseTargetUrl;
  const volcHeaders = adapter === 'volcengine-ark-api' ? volcengineSigV4(token, url, body || '{}') : null;
  if (adapter === 'volcengine-ark-api' && !volcHeaders) return Promise.reject(new Error('PROVIDER_CREDENTIAL_REQUIRED'));
  const authHeader = adapter === 'volcengine-ark-api' ? volcHeaders : cursorRpc ? { Authorization: 'Bearer ' + (cursorGrokGrpc ? xaiBearer : cursorJwt) } : routes[adapter].kind === 'cookie' ? { Cookie: adapter === 'mistral-web' && !part ? mistralConsoleCookie(token) : token } : { Authorization: adapter === 'zai-global' ? token : 'Bearer ' + token };
  const mistralCsrf = adapter === 'mistral-web' ? extractCookieValue(token, 'csrftoken') : null;
  const extraGatewayHeaders = {
    ...(route.requiresUserId ? { 'New-Api-User': project.userId } : {}),
    ...(adapter === 'droid-api' && project?.organization ? { 'X-Factory-Org-Id': project.organization } : {}),
    ...(adapter === 'volcengine-ark-web' ? { Origin: 'https://console.volcengine.com', Referer: 'https://console.volcengine.com/ark', ...(extractCookieValue(token, 'csrfToken') || extractCookieValue(token, 'x-csrf-token') ? { 'X-Csrf-Token': extractCookieValue(token, 'csrfToken') || extractCookieValue(token, 'x-csrf-token') } : {}) } : {}),
    ...(adapter === 'qwen-bailian-cn' ? { 'x-api-key': token, 'X-DashScope-API-Key': token, Origin: 'https://bailian.console.aliyun.com', Referer: 'https://bailian.console.aliyun.com/cn-beijing/?tab=model' } : {}),
    ...(adapter === 'qwen-bailian-intl' ? { 'x-api-key': token, 'X-DashScope-API-Key': token, Origin: 'https://modelstudio.console.alibabacloud.com', Referer: 'https://modelstudio.console.alibabacloud.com/ap-southeast-1/?tab=coding-plan' } : {}),
    ...(adapter === 'mistral-web' ? (part === 'credits' ? { Origin: 'https://admin.mistral.ai', Referer: 'https://admin.mistral.ai/organization/billing' } : { Origin: 'https://console.mistral.ai', Referer: 'https://console.mistral.ai/' }) : {}),
    ...(mistralCsrf ? { 'X-CSRFToken': mistralCsrf } : {}),
    ...(adapter === 'grok-cli' ? { 'x-xai-token-auth': 'xai-grok-cli' } : {}),
    ...(adapter === 'commandcode-web' ? { Origin: 'https://commandcode.ai', Referer: 'https://commandcode.ai/' } : {}),
    ...(adapter === 'muse-oauth' ? { 'x-api-version': '1.0.0' } : {}),
    ...(adapter === 'aicodemirror-web' ? { Origin: 'https://www.aicodemirror.com', Referer: 'https://www.aicodemirror.com/dashboard' } : {})
  };
  const userAgent = adapter === 'workbuddy-web' ? project.userAgent : adapter === 'zcode-device' ? 'ZCode/' + zcodeVersion : adapter === 'claude-oauth' ? claudeOAuthUserAgent() : (adapter === 'cursor-web' && !cursorRpc) ? protocolDefaults.cursorWebUserAgent : protocolDefaults.quotaUserAgent;
  const headers = { Accept: cursorGrokGrpc ? 'application/grpc-web+proto' : 'application/json', ...desktopHeaders, ...extraGatewayHeaders, ...authHeader, 'User-Agent': userAgent, ...(adapter === 'workbuddy-web' ? { Origin: 'https://www.workbuddy.cn', Referer: 'https://www.workbuddy.cn/profile/plans-usage' } : {}), ...(adapter === 'cursor-web' && !cursorRpc ? { Origin: 'https://cursor.com', Referer: 'https://cursor.com/dashboard', 'Sec-Fetch-Site': 'same-origin', 'Sec-Fetch-Mode': 'cors', 'Sec-Fetch-Dest': 'empty' } : {}), ...(adapter === 'claude-oauth' ? { 'anthropic-beta': protocolDefaults.claudeOAuthBetaHeader } : {}), ...(adapter === 'deepseek-web' ? { 'x-client-platform': 'web' } : {}), ...(adapter === 'opencode-web' && part ? { 'x-org-id': project.workspace } : {}), ...(adapter === 'gemini-web' ? { Referer: 'https://gemini.google.com/usage' } : {}), ...(adapter === 'qoder-web' ? { Referer: 'https://qoder.com/account/usage' } : {}), ...(adapter === 'qoder-cn-web' ? { Referer: 'https://qoder.com.cn/account/usage' } : {}), ...(body ? { 'Content-Type': cursorGrokGrpc ? 'application/grpc-web+proto' : 'application/json', 'Content-Length': Buffer.byteLength(body) } : {}) };
  return httpsRequest(url, {
    method: body ? 'POST' : 'GET',
    headers,
    body,
    signal,
    timeoutMs,
    maxBytes: 512 * 1024,
    request: body ? post : get,
    endRequest: Boolean(body),
    parse: text => quotaJSON(adapter === 'gemini-web' ? text.trim().replace(/^\)\]\}'\s*/, '') : text),
  });
}
module.exports = { readProvider, credential, validProject };
