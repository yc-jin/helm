'use strict';
require('./experimental-on');
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { EventEmitter } = require('node:events');

const catalog = require('../../src/m1/agent-catalog');
const policy = require('../../src/m1/policy');
const { scanSources } = require('../../src/m1/sources');
const { transcript } = require('../../src/m1/transcript');
const { capabilities, routes } = require('../../src/quota/provider-catalog');
const { validGatewayBaseUrl } = require('../../src/quota/provider-secret-store');
const { readProvider } = require('../../src/quota/provider-http');
const { quotaJSON } = require('../../src/quota/quota-json');
const { fromProvider } = require('../../src/quota/provider-resources');
const { readClientCredential } = require('../../src/quota/provider-client-login');
const { ProviderQuotaService, guideUrlFor } = require('../../src/quota/provider-service');
const { remove } = require('./temp');

const QUOTA_ONLY_IDS = [
  'glm', 'minimax', 'ollama', 'openrouter', 'openaiapi', 'volcengine',
  'zenmux', 'aihubmix', 'aicodemirror', 'packyapi', 'newapi', 'sub2api', 'devin'
];
const BATCH2_AGENTS = ['droid', 'mistral', 'grok', 'commandcode', 'amp', 'muse'];

function makeTransport(status, body, capture) {
  return (url, options, callback) => {
    const req = new EventEmitter();
    let sentBody = null;
    req.end = chunk => { sentBody = chunk ?? null; };
    req.destroy = () => {};
    capture.push({ url, options, get body() { return sentBody; } });
    setTimeout(() => {
      const res = new EventEmitter();
      res.statusCode = status;
      res.destroy = () => {};
      callback(res);
      res.emit('data', Buffer.from(body));
      res.emit('end');
    }, 0);
    return req;
  };
}

function writeFile(file, content) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, typeof content === 'string' ? content : JSON.stringify(content));
}

test('quotaOnly platforms stay isolated from local sources while exposed in quota capabilities', () => {
  const localSources = new Set(catalog.sources);
  const rootKeys = new Set(Object.keys(policy.roots('C:\\synthetic-home', {})));
  const capByProvider = new Map(capabilities().map(item => [item.provider, item]));

  for (const id of QUOTA_ONLY_IDS) {
    assert.equal(catalog.isQuotaOnly(id), true, `${id} must be quotaOnly`);
    assert.equal(localSources.has(id), false, `${id} must not appear in local sources`);
    assert.equal(rootKeys.has(id), false, `${id} must not appear in local discovery roots`);
    const cap = capByProvider.get(id);
    assert.ok(cap, `${id} must appear in provider capabilities`);
    assert.equal(cap.quotaOnly, true, `${id} capability must flag quotaOnly=true`);
  }

  for (const id of BATCH2_AGENTS) {
    assert.equal(catalog.isQuotaOnly(id), false, `${id} is a local coding agent`);
    assert.equal(localSources.has(id), true, `${id} must appear in local sources`);
    assert.equal(rootKeys.has(id), true, `${id} must appear in local discovery roots`);
  }

  assert.equal(routes['zai-cn'].provider, 'glm');
  assert.equal(routes['zai-global'].provider, 'glm');
  assert.equal(routes['zcode-device'].provider, 'zcode');

  // Guard every UI/model agent filter against leaking quotaOnly platforms into local usage/session/source pickers
  const guardedFiles = [
    'design/desktop-reference/usage-model.js',
    'design/desktop-reference/preview.js',
    'ui/src/pages/sources/index.tsx',
    'ui/src/pages/sessions/index.tsx',
    'ui/src/pages/stats/request-logs.tsx',
    'ui/src/pages/widgets/index.tsx'
  ];
  for (const rel of guardedFiles) {
    const src = fs.readFileSync(path.join(__dirname, '..', '..', rel), 'utf8');
    assert.match(src, /quotaOnly/, `${rel} must explicitly filter out quotaOnly platforms (add !meta.quotaOnly)`);
  }
});

test('validGatewayBaseUrl enforces strict HTTPS and SSRF defenses', () => {
  assert.equal(validGatewayBaseUrl('https://gw.example.com/'), 'https://gw.example.com');
  assert.equal(validGatewayBaseUrl('https://gw.example.com:8443/api/v1///'), 'https://gw.example.com:8443/api/v1');

  const blocked = [
    '',
    'http://gw.example.com',
    'https://localhost/api',
    'https://foo.localhost/api',
    'https://printer.local',
    'https://metadata.internal',
    'https://127.0.0.1/api',
    'https://10.0.0.1',
    'https://172.16.5.10',
    'https://192.168.1.1',
    'https://169.254.169.254/latest/meta-data',
    'https://100.64.0.1',
    'https://[::1]/api',
    'https://[fd00::1]/api',
    'https://[fe80::1]/api',
    'https://[::ffff:127.0.0.1]/api',
    'https://[::ffff:8.8.8.8]/api',
    'https://[::127.0.0.1]/api',
    'https://[64:ff9b::127.0.0.1]/api',
    'https://[64:ff9b:1::127.0.0.1]/api',
    'https://[2002:7f00:1::1]/api',
    'https://[2001:0::1]/api',
    'https://user:pass@gw.example.com',
    'https://gw.example.com?a=1',
    'https://gw.example.com#frag',
    'https://gw.example.com/a/../b',
    'https://gw.example.com/%2e%2e/admin',
    'https://gw.example.com/a%2fb',
    'https://gw.example.com./api',
    'https://127.0.0.1../api',
    'https://gw.example.com:0/api',
    'https://intranet',
  ];
  for (const url of blocked) {
    assert.equal(validGatewayBaseUrl(url), null, `must reject unsafe URL: ${url}`);
  }
});

test('gateway HTTP transport wires custom baseUrl, New-Api-User, Factory org, Volcengine SigV4, CSRF, and OpenAI costs window', async () => {
  const calls = [];
  const transport = makeTransport(200, '{"success":true,"data":{"quota":"500000"}}', calls);

  await readProvider('newapi-self', 'SYNTHETIC_SYS_TOKEN', {
    get: transport,
    project: { baseUrl: 'https://relay.example.com/sub', userId: '42' }
  });
  assert.equal(calls[0].url, 'https://relay.example.com/sub/api/user/self');
  assert.equal(calls[0].options.headers['New-Api-User'], '42');
  assert.equal(calls[0].options.headers.Authorization, 'Bearer SYNTHETIC_SYS_TOKEN');

  await assert.rejects(
    readProvider('newapi-self', 'SYNTHETIC_SYS_TOKEN', {
      get: transport,
      project: { baseUrl: 'https://127.0.0.1', userId: '42' }
    }),
    /PROVIDER_ACTION_INVALID/
  );

  calls.length = 0;
  await readProvider('droid-api', 'SYNTHETIC_FACTORY_TOKEN', {
    get: makeTransport(200, '{"limits":{}}', calls),
    project: { organization: 'org_synthetic_01' }
  });
  assert.equal(calls[0].options.headers['X-Factory-Org-Id'], 'org_synthetic_01');

  calls.length = 0;
  await readProvider('volcengine-ark-api', 'AKLT_SYNTHETIC:SK_SYNTHETIC_VALUE', {
    post: makeTransport(200, '{"Result":{"Status":"Running","QuotaUsage":[]}}', calls)
  });
  assert.equal(calls[0].options.method, 'POST');
  assert.match(calls[0].options.headers.Authorization, /^HMAC-SHA256 Credential=AKLT_SYNTHETIC\/\d{8}\/cn-beijing\/ark\/request, SignedHeaders=/);
  assert.ok(calls[0].options.headers['X-Date']);
  assert.ok(calls[0].options.headers['X-Content-Sha256']);
  assert.equal(calls[0].body, '{}');

  await assert.rejects(
    readProvider('volcengine-ark-api', 'MISSING_COLON_CREDENTIAL', {
      post: makeTransport(200, '{}', [])
    }),
    /PROVIDER_CREDENTIAL_REQUIRED/
  );

  calls.length = 0;
  await readProvider('volcengine-ark-web', 'sessionid=abc; csrfToken=SYNTHETIC_CSRF', {
    post: makeTransport(200, '{"Result":{"QuotaUsage":[]}}', calls)
  });
  assert.equal(calls[0].options.headers['X-Csrf-Token'], 'SYNTHETIC_CSRF');
  assert.equal(calls[0].options.headers.Authorization, undefined);

  calls.length = 0;
  await readProvider('openai-org-costs', 'sk-admin-synthetic', {
    get: makeTransport(200, '{"data":[]}', calls)
  });
  assert.match(calls[0].url, /^https:\/\/api\.openai\.com\/v1\/organization\/costs\?start_time=\d+&bucket_width=1d&limit=31$/);

  const envCred = readClientCredential('volcengine-ark-api', os.tmpdir(), {
    VOLCENGINE_ACCESS_KEY: 'AK_ENV_SYN',
    VOLCENGINE_SECRET_KEY: 'SK_ENV_SYN'
  });
  assert.equal(envCred.credential, 'AK_ENV_SYN:SK_ENV_SYN');
});

test('legacy saved zai-cn and zai-global connections migrate seamlessly from zcode to glm', async t => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'helm-glm-migrate-'));
  t.after(() => remove(root));
  const at = '2026-10-23T00:00:00.000Z';
  const legacyQuota = fromProvider('zai-cn', { code: 200, data: { limits: [{ type: 'CREDIT_LIMIT', percentage: 25 }] } }, at);
  legacyQuota.provider = 'zcode'; // simulate pre-upgrade cache file on disk
  writeFile(path.join(root, 'connections.json'), {
    schemaVersion: 'ProviderQuotaCacheV1',
    connections: [{
      id: '11111111-2222-4333-8444-555555555555',
      adapter: 'zai-cn',
      provider: 'zcode',
      alias: 'BigModel Legacy',
      quota: legacyQuota,
      status: 'ready',
      lastAttempt: at,
      errorCode: null,
      nextRefreshAt: null
    }]
  });

  const service = new ProviderQuotaService(root, { now: () => Date.parse(at), run: () => assert.fail('NO_STARTUP_NETWORK') });
  t.after(() => service.close());
  const acc = service.state().accounts[0];
  assert.equal(acc.adapter, 'zai-cn');
  assert.equal(acc.provider, 'glm');
  assert.equal(acc.quota.provider, 'glm');
  assert.equal(acc.quota.pools[0].windows[0].remainingPercent, 75);
});

test('batch-2 coding agents parse local usage (including streaming dedup) and readable transcripts', async t => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'helm-batch2-local-'));
  t.after(() => remove(home));
  const selected = policy.roots(home, {});
  const t1 = '2026-11-10T10:00:00.000Z';
  const t2 = '2026-11-10T10:00:05.000Z';

  // 1. Droid: two streaming snapshots with the same message.id must deduplicate to the higher snapshot
  writeFile(
    path.join(selected.droid[0], 'proj-a', 'droid-sess-1.jsonl'),
    [
      JSON.stringify({ type: 'user', sessionId: 'droid-sess-1', cwd: 'C:\\work\\alpha', timestamp: t1, message: { role: 'user', content: 'Run tests' } }),
      JSON.stringify({ type: 'assistant', sessionId: 'droid-sess-1', timestamp: t1, message: { id: 'msg-d1', role: 'assistant', model: 'claude-sonnet-4-5', content: [{ type: 'text', text: 'Checking' }], usage: { input_tokens: 100, output_tokens: 20, cache_read_input_tokens: 50 } } }),
      JSON.stringify({ type: 'assistant', sessionId: 'droid-sess-1', timestamp: t2, message: { id: 'msg-d1', role: 'assistant', model: 'claude-sonnet-4-5', content: [{ type: 'text', text: 'All tests pass' }], usage: { input_tokens: 100, output_tokens: 80, cache_read_input_tokens: 50 } } })
    ].join('\n') + '\n'
  );

  // 2. Mistral Vibe: two separate sessions verifying meta.json + messages.jsonl dedup (no 2x double count, no cross-session collision)
  const vibeSession = path.join(selected.mistral[0], 'session_20261110_vibe1');
  writeFile(path.join(vibeSession, 'meta.json'), {
    session_id: 'vibe-sess-1',
    title: 'Fix parser',
    start_time: t1,
    end_time: t2,
    environment: { working_directory: 'C:\\work\\beta' },
    config: { active_model: 'devstral-small-2505' },
    stats: { session_prompt_tokens: 400, session_completion_tokens: 120 }
  });
  writeFile(
    path.join(vibeSession, 'messages.jsonl'),
    [
      JSON.stringify({ role: 'user', timestamp: t1, content: 'Fix the parser bug' }),
      JSON.stringify({ role: 'assistant', timestamp: t2, content: 'Updated parser logic', model: 'devstral-small-2505', usage: { prompt_tokens: 400, completion_tokens: 120 } })
    ].join('\n') + '\n'
  );
  const vibeSession2 = path.join(selected.mistral[0], 'session_20261110_vibe2');
  writeFile(
    path.join(vibeSession2, 'messages.jsonl'),
    [
      JSON.stringify({ role: 'user', timestamp: t1, content: 'Second vibe session' }),
      JSON.stringify({ role: 'assistant', timestamp: t2, content: 'Done second', model: 'devstral-small-2505', usage: { prompt_tokens: 100, completion_tokens: 50 } })
    ].join('\n') + '\n'
  );

  // 3. Grok Build: updates.jsonl inside URL-encoded workspace dir
  const grokDir = path.join(selected.grok[0], encodeURIComponent('C:\\work\\gamma'), 'grok-sess-1');
  writeFile(
    path.join(grokDir, 'updates.jsonl'),
    [
      JSON.stringify({ role: 'user', timestamp: t1, content: 'Explain architecture' }),
      JSON.stringify({ role: 'assistant', turn_id: 'g1', model: 'grok-code-fast-1', timestamp: t2, content: 'Here is the overview.', usage: { prompt_tokens: 300, completion_tokens: 90, total_tokens: 390 } })
    ].join('\n') + '\n'
  );

  // 4. Command Code
  writeFile(
    path.join(selected.commandcode[0], 'demo', 'cmd-sess-1.jsonl'),
    [
      JSON.stringify({ type: 'user', sessionId: 'cmd-sess-1', cwd: 'C:\\work\\delta', timestamp: t1, message: { role: 'user', content: 'Scaffold CLI' } }),
      JSON.stringify({ type: 'assistant', sessionId: 'cmd-sess-1', timestamp: t2, message: { id: 'c1', role: 'assistant', model: 'claude-sonnet-4-5', content: 'Created scaffold', usage: { input_tokens: 210, output_tokens: 60 } } })
    ].join('\n') + '\n'
  );

  // 5. Amp exported thread .json
  writeFile(
    path.join(selected.amp[0], 'T-amp-001.json'),
    {
      id: 'T-amp-001',
      title: 'Refactor auth',
      created: t1,
      messages: [
        { role: 'user', timestamp: t1, content: 'Clean up auth middleware' },
        { role: 'assistant', id: 'a1', model: 'claude-sonnet-4-5', timestamp: t2, content: 'Refactored middleware', usage: { input_tokens: 500, output_tokens: 150 } }
      ]
    }
  );

  // 6. Muse Code
  writeFile(
    path.join(selected.muse[0], 'muse-sess-1.jsonl'),
    [
      JSON.stringify({ type: 'user', sessionId: 'muse-sess-1', cwd: 'C:\\work\\epsilon', timestamp: t1, message: { role: 'user', content: 'Audit routes' } }),
      JSON.stringify({ type: 'assistant', sessionId: 'muse-sess-1', timestamp: t2, message: { id: 'm1', role: 'assistant', model: 'muse-code-1', content: 'Audited 12 routes', usage: { input_tokens: 320, output_tokens: 110 } } })
    ].join('\n') + '\n'
  );

  const result = await scanSources(selected, 'synthetic-salt', { reads: 0, networkAttempts: 0 });

  assert.equal(result.droid.records.length, 1, 'droid streaming snapshots dedupe to 1 record');
  assert.equal(result.droid.records[0].output, 80);
  assert.equal(result.droid.records[0].cacheRead, 50);

  assert.equal(result.mistral.records.length, 2, 'two mistral sessions stay distinct without double-counting meta.json + messages.jsonl');
  const mistralTotals = result.mistral.records.map(r => r.totalTokens).sort((a, b) => a - b);
  assert.deepEqual(mistralTotals, [150, 520]);
  assert.equal(new Set(result.mistral.records.map(r => r.sessionKey)).size, 2);

  assert.equal(result.grok.records.length, 1);
  assert.equal(result.grok.records[0].totalTokens, 390);
  assert.equal(result.grok.sessions[0].cwd, 'C:\\work\\gamma');

  assert.equal(result.commandcode.records.length, 1);
  assert.equal(result.commandcode.records[0].totalTokens, 270);

  assert.equal(result.amp.records.length, 1);
  assert.equal(result.amp.records[0].totalTokens, 650);

  assert.equal(result.muse.records.length, 1);
  assert.equal(result.muse.records[0].totalTokens, 430);

  // Verify transcript readers for all 6 new coding agents
  const tDroid = await transcript('droid', 'droid-sess-1', selected.droid);
  assert.ok(tDroid.items.some(i => i.kind === 'user' && i.text.includes('Run tests')));
  assert.ok(tDroid.items.some(i => i.kind === 'assistant' && i.text.includes('All tests pass')));

  const tMistral = await transcript('mistral', 'vibe-sess-1', selected.mistral);
  assert.ok(tMistral.items.some(i => i.kind === 'user' && i.text.includes('Fix the parser bug')));

  const tGrok = await transcript('grok', 'grok-sess-1', selected.grok);
  assert.ok(tGrok.items.some(i => i.kind === 'assistant' && i.text.includes('overview')));

  const tCmd = await transcript('commandcode', 'cmd-sess-1', selected.commandcode);
  assert.ok(tCmd.items.some(i => i.kind === 'user' && i.text.includes('Scaffold CLI')));

  const tAmp = await transcript('amp', 'T-amp-001', selected.amp);
  assert.ok(tAmp.items.some(i => i.kind === 'assistant' && i.text.includes('Refactored middleware')));

  const tMuse = await transcript('muse', 'muse-sess-1', selected.muse);
  assert.ok(tMuse.items.some(i => i.kind === 'assistant' && i.text.includes('Audited 12 routes')));
});

test('gateway adapter edge contracts: honest null usage, sanitized MiniMax pool ids, ZenMux 1% scale, context clearing', async t => {
  const at = '2026-10-23T00:00:00.000Z';

  // newapi-billing with usage: null must NEVER fabricate remaining === total
  const newapiNoUsage = fromProvider('newapi-billing', { subscription: { hard_limit_usd: '100' }, usage: null }, at);
  assert.equal(newapiNoUsage.incomplete, true);
  assert.equal(newapiNoUsage.pools[0].balances[0].total, '100');
  assert.equal(newapiNoUsage.pools[0].balances[0].used, null);
  assert.equal(newapiNoUsage.pools[0].balances[0].remaining, null);
  assert.equal(newapiNoUsage.pools[0].balances[0].remainingMode, 'reported-only');

  // MiniMax spaced/duplicate/whitespace model_name and numeric-string status_code
  assert.throws(
    () => fromProvider('minimax-cn', { base_resp: { status_code: '1004' }, model_remains: [] }, at),
    /PROVIDER_AUTH_REQUIRED/
  );
  const mm = fromProvider('minimax-cn', {
    base_resp: { status_code: '0' },
    model_remains: [
      { model_name: 'MiniMax M2.5 / Pro', current_interval_status: 1, current_interval_remaining_percent: 80 },
      { model_name: 'MiniMax M2.5 : Pro', current_interval_status: 1, current_interval_remaining_percent: 60 },
      { model_name: '   ', current_interval_status: 1, current_interval_remaining_percent: 90 }
    ]
  }, at);
  assert.deepEqual(mm.pools.map(p => p.id), ['minimax-m2.5-pro', 'minimax-m2.5-pro-2', 'general']);
  assert.equal(mm.pools[2].label, '通用模型');

  // ZenMux usage_percentage: 1 must stay 1% (not 100%)
  const zm = fromProvider('zenmux-subscription', {
    success: true,
    data: { quota_5_hour: { usage_percentage: 1 } }
  }, at);
  assert.equal(zm.pools[0].windows[0].usedPercent, 1);
  assert.equal(zm.pools[0].windows[0].remainingPercent, 99);

  // supply() without optional org/baseUrl clears stale browser context
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'helm-ctx-clear-'));
  t.after(() => remove(root));
  const seenProjects = [];
  const service = new ProviderQuotaService(root, {
    now: () => Date.parse(at),
    run: async (_adapter, _cred, _signal, project) => {
      seenProjects.push(project ?? null);
      return { raw: { hasActiveSubscription: true, limits: { standard: { fiveHour: { usedPercent: 10 } } } } };
    }
  });
  t.after(() => service.close());
  const connected = await service.connect({ adapter: 'droid-api', alias: 'Droid', credential: 'SYNTHETIC_TOK_1', organization: 'org_old' });
  const id = connected.accounts[0].id;
  await new Promise(resolve => setTimeout(resolve, 20));
  assert.deepEqual(service.contexts.get(id), { organization: 'org_old' });
  await service.supply(id, 'SYNTHETIC_TOK_2', undefined, false);
  await new Promise(resolve => setTimeout(resolve, 20));
  assert.equal(service.contexts.has(id), false);
  assert.deepEqual(seenProjects.at(-1), null);
});

test('all 7 formerly planned agents expose real quota readers, parsers, local discovery, and zero planned entries', async t => {
  const at = '2026-10-23T00:00:00.000Z';
  const caps = capabilities();
  assert.deepEqual(caps.filter(c => c.mode === 'planned'), [], 'zero providers remain in planned state');
  for (const p of ['qwen', 'mistral', 'grok', 'commandcode', 'amp', 'muse', 'aicodemirror']) {
    const cap = caps.find(c => c.provider === p);
    assert.ok(cap && cap.adapters.length >= 1, `${p} must expose at least one live adapter`);
  }

  // 1. Qwen Bailian Coding Plan (nested embedded JSON envelope)
  const qwenRes = fromProvider('qwen-bailian-cn', {
    code: 200,
    data: JSON.stringify({
      codingPlanInstanceInfos: [
        {
          status: 'ACTIVE',
          planName: 'Bailian Pro Coding Plan',
          codingPlanQuotaInfo: {
            per5HourUsedQuota: 25,
            per5HourTotalQuota: 100,
            per5HourQuotaNextRefreshTime: '2026-10-23T05:00:00Z',
            perWeekUsedQuota: 150,
            perWeekTotalQuota: 500,
            perWeekQuotaNextRefreshTime: '2026-10-28T00:00:00Z'
          }
        }
      ]
    })
  }, at);
  assert.equal(qwenRes.entitlement.plan, 'Bailian Pro Coding Plan');
  assert.equal(qwenRes.entitlement.state, 'active');
  assert.equal(qwenRes.pools[0].windows.length, 2);
  assert.equal(qwenRes.pools[0].windows[0].usedPercent, 25);
  assert.equal(qwenRes.pools[0].windows[1].usedPercent, 30);

  // 2. Mistral Vibe + wallet credits
  const mistralRes = fromProvider('mistral-web', {
    vibe: [{ result: { data: { json: { usagePercentage: 42.5, resetAt: '2026-11-01T00:00:00Z' } } } }],
    credits: { walletAmount: 20, creditNotesAmount: 5, ongoingUsageBalance: 3.5, currency: 'EUR' }
  }, at);
  assert.equal(mistralRes.pools.length, 2);
  assert.equal(mistralRes.pools[0].windows[0].usedPercent, 42.5);
  assert.equal(mistralRes.pools[1].balances[0].currency, 'EUR');
  assert.equal(mistralRes.pools[1].balances[0].remaining, '21.5');

  // 3. Grok CLI credits + prepaid balance
  const grokRes = fromProvider('grok-cli', {
    billing: {
      config: {
        creditUsagePercent: 18,
        currentPeriod: { start: '2026-10-01T00:00:00Z', end: '2026-11-01T00:00:00Z' },
        subscriptionTier: 'SuperGrok',
        prepaidBalance: { val: 1250 }
      }
    },
    settings: null
  }, at);
  assert.equal(grokRes.entitlement.plan, 'SuperGrok');
  assert.equal(grokRes.pools[0].windows[0].usedPercent, 18);
  assert.equal(grokRes.pools[1].balances[0].remaining, '12.5');

  // 4. Command Code billing + subscriptions (exercising quotaJSON exact decimal preservation)
  const ccRes = fromProvider('commandcode-api', quotaJSON(JSON.stringify({
    credits: {
      credits: { monthlyCredits: 18.5, monthlyCreditsGranted: 25, purchasedCredits: 10 },
      windowLimits: {
        fiveHour: { used: 40, cap: 100, resetAt: '2026-10-23T05:00:00Z' },
        weekly: { used: 200, cap: 1000, resetAt: '2026-10-30T00:00:00Z' }
      }
    },
    subscriptions: { success: true, data: { planId: 'max', status: 'active', currentPeriodEnd: '2026-11-23T00:00:00Z' } }
  })), at);
  assert.equal(ccRes.entitlement.plan, 'max');
  assert.equal(ccRes.entitlement.state, 'active');
  assert.equal(ccRes.pools[0].windows[0].usedPercent, 40);
  assert.equal(ccRes.pools[0].windows[1].usedPercent, 20);
  assert.equal(ccRes.pools[0].balances[0].remaining, '18.5');
  assert.equal(ccRes.pools[0].balances[1].remaining, '10');

  // 5. Amp userDisplayBalanceInfo text parser
  const ampRes = fromProvider('amp-api', {
    ok: true,
    result: {
      displayText: [
        'Signed in as demo@example.com',
        'Amp Pro Tier: agent usage $12.50 of $50 remaining, orb usage 2h of 10h a1.small orb hours remaining, period 2026-10-01 to 2026-11-01, resets upon renewal in 9 days',
        'Amp Free: $4.00 / $10.00 remaining (replenishes +$0.50/hour)',
        'Individual credits: $15.25 remaining',
        'Workspace Acme: $88 remaining'
      ].join('\n')
    }
  }, at);
  assert.equal(ampRes.entitlement.plan, 'Pro');
  assert.equal(ampRes.pools[0].windows[0].usedPercent, 75);
  assert.equal(ampRes.pools[0].windows[1].usedPercent, 80);
  assert.equal(ampRes.pools[1].windows[0].usedPercent, 60);
  assert.equal(ampRes.pools[2].balances[0].remaining, '15.25');
  assert.equal(ampRes.pools[2].balances[1].remaining, '88');

  // 6. Muse OAuth strictly ignores any inference API key in response
  const museRes = fromProvider('muse-oauth', {
    is_subs_active: true,
    subs_tier_name: 'Muse Pro',
    api_key: 'LLM|DO_NOT_EVER_PERSIST_THIS_SECRET',
    subs_usage: {
      window: { used_percent: 33, resets_at: 1792731600 },
      weekly: { used_percent: 12, resets_at: 1793250000 }
    }
  }, at);
  assert.equal(museRes.entitlement.plan, 'Muse Pro');
  assert.equal(museRes.entitlement.state, 'active');
  assert.equal(museRes.pools[0].windows[0].usedPercent, 33);
  assert.equal(museRes.pools[0].windows[1].usedPercent, 12);
  assert.equal(JSON.stringify(museRes).includes('DO_NOT_EVER_PERSIST'), false);

  // 7. AICodeMirror web credits + profile
  const acmRes = fromProvider('aicodemirror-web', {
    credits: { remainingCredits: 4200, totalCredits: 10000, usedCredits: 5800, paygoCredits: 500 },
    profile: { planName: 'PRO', status: 'active', expiresAt: '2026-11-23T00:00:00Z' }
  }, at);
  assert.equal(acmRes.entitlement.plan, 'PRO');
  assert.equal(acmRes.entitlement.state, 'active');
  assert.equal(acmRes.pools[0].balances[0].remaining, '4200');
  assert.equal(acmRes.pools[0].balances[1].remaining, '500');

  // Local explicit-connect discovery for Grok, Command Code, Amp, Muse, Qwen
  const fakeHome = fs.mkdtempSync(path.join(os.tmpdir(), 'helm-b2-local-auth-'));
  t.after(() => remove(fakeHome));
  writeFile(path.join(fakeHome, '.grok/auth.json'), {
    'https://auth.x.ai::supergrok': { key: 'grok_oidc_synthetic_token_12345', auth_mode: 'oidc' }
  });
  writeFile(path.join(fakeHome, '.commandcode/auth.json'), { apiKey: 'cc_synthetic_key_12345' });
  writeFile(path.join(fakeHome, '.local/share/amp/secrets.json'), { 'apiKey@https://ampcode.com/': 'amp_synthetic_key_12345' });
  writeFile(path.join(fakeHome, '.config/muse/auth.json'), { providers: { meta: { access_token: 'dca:muse_synthetic_token_12345' } } });

  assert.equal(readClientCredential('grok-cli', fakeHome, {})?.credential, 'grok_oidc_synthetic_token_12345');
  assert.equal(readClientCredential('commandcode-api', fakeHome, {})?.credential, 'cc_synthetic_key_12345');
  assert.equal(readClientCredential('amp-api', fakeHome, {})?.credential, 'amp_synthetic_key_12345');
  assert.equal(readClientCredential('muse-oauth', fakeHome, {})?.credential, 'dca:muse_synthetic_token_12345');
  assert.equal(readClientCredential('qwen-bailian-cn', fakeHome, { DASHSCOPE_API_KEY: 'sk-dashscope-synthetic' })?.credential, 'sk-dashscope-synthetic');

  // Verify Mistral console cookie scoping in HTTP layer
  const captures = [];
  const transport = makeTransport(200, '{}', captures);
  await readProvider('mistral-web', 'ory_session_1=abc123; csrftoken=csrf999; unrelated_admin=secret_admin', { get: transport });
  assert.equal(captures[0].options.headers.Cookie, 'ory_session_1=abc123; csrftoken=csrf999');
  assert.equal(captures[0].options.headers['X-CSRFToken'], 'csrf999');
});

test('account-identity extracts real login names across agents, rejects secrets/UUIDs, and persists across restart', async t => {
  const { sanitizeAccountName, extractAccountName } = require('../../src/quota/account-identity');
  const { observeProvider } = require('../../src/quota/provider-observation');
  const { buildDaemonQuota } = require('../../src/quota/antigravity-daemon');

  assert.equal(sanitizeAccountName('  alice@example.com  '), 'alice@example.com');
  assert.equal(sanitizeAccountName('sk-1234567890abcdef'), null);
  assert.equal(sanitizeAccountName('ghp_abc1234567890'), null);
  assert.equal(sanitizeAccountName('dca:secret'), null);
  assert.equal(sanitizeAccountName('11111111-2222-4333-8444-555555555555'), null);
  assert.equal(sanitizeAccountName('user_01JABCDEF123456'), null);

  // Amp Signed in as
  assert.equal(extractAccountName('amp-api', { result: { displayText: 'Signed in as demo@amp.dev (Pro)\nAmp Free: $8/$10 remaining' } }), 'demo@amp.dev');

  // Cursor JWT fallback & authMe
  const jwtPayload = Buffer.from(JSON.stringify({ sub: 'auth0|1', email: 'cursor@example.com' })).toString('base64url');
  assert.equal(extractAccountName('cursor-web', {}, `WorkosCursorSessionToken=user_1%3A%3Aaaa.${jwtPayload}.ccc`), 'cursor@example.com');
  assert.equal(extractAccountName('cursor-web', { _authMe: { email: 'me@cursor.sh' } }), 'me@cursor.sh');

  // Antigravity daemon userStatus email
  const agy = buildDaemonQuota(
    { groups: [{ displayName: 'Gemini', buckets: [{ bucketId: 'g-5h', displayName: '5h', remainingFraction: 0.7 }] }] },
    { userStatus: { email: 'agy-work@gmail.com', userTier: { name: 'Pro' } } },
    '2026-10-23T00:00:00.000Z'
  );
  assert.equal(agy.accountName, 'agy-work@gmail.com');

  // observeProvider attaches Copilot login & Claude org name without leaking UUID into resources
  const signal = new AbortController().signal;
  const copilotObs = await observeProvider('copilot-api', 'gho_synthetic', { signal }, {
    transport: async (_a, _c, opts) => opts.part === 'user'
      ? { login: 'octocat', name: 'The Octocat' }
      : { copilot_plan: 'individual', quota_snapshots: { chat: { percent_remaining: 80, entitlement: 100 } } }
  });
  assert.equal(copilotObs.accountName, 'octocat');

  const orgUuid = '11111111-2222-4333-8444-555555555555';
  const claudeObs = await observeProvider('claude-web', 'sessionKey=synthetic', { signal }, {
    transport: async (_a, _c, opts) => opts.organization
      ? { five_hour: { utilization: 25 } }
      : [{ uuid: orgUuid, name: 'Acme Workspace' }]
  });
  assert.equal(claudeObs.accountName, 'Acme Workspace');
  assert(!JSON.stringify(claudeObs.resources).includes(orgUuid));

  // Persistence across ProviderQuotaService restart
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'helm-acct-name-'));
  t.after(() => remove(dir));
  const at = '2026-10-23T00:00:00.000Z';
  const service = new ProviderQuotaService(dir, {
    now: () => Date.parse(at),
    run: async () => ({
      resources: fromProvider('deepseek-api', { is_available: true, balance_infos: [{ currency: 'CNY', total_balance: '10.00' }] }, at),
      accountName: 'deepseek-alice@example.com'
    })
  });
  await service.connect({ adapter: 'deepseek-api', alias: 'DeepSeek', credential: 'sk-synthetic' });
  await service.tail;
  assert.equal(service.state().accounts[0].accountName, 'deepseek-alice@example.com');
  await service.close();

  const reloaded = new ProviderQuotaService(dir, { now: () => Date.parse(at) });
  assert.equal(reloaded.state().accounts[0].accountName, 'deepseek-alice@example.com');
  await reloaded.close();
});

test('replacing or resupplying a connection clears stale accountName when new observation has none', async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'helm-acct-clear-'));
  t.after(() => remove(dir));
  const at = '2026-10-23T00:00:00.000Z';
  let observedName = 'first-account@example.com';
  const service = new ProviderQuotaService(dir, {
    now: () => Date.parse(at),
    run: async () => ({
      resources: fromProvider('deepseek-api', { is_available: true, balance_infos: [{ currency: 'CNY', total_balance: '10.00' }] }, at),
      ...(observedName ? { accountName: observedName } : {})
    })
  });
  await service.connect({ adapter: 'deepseek-api', alias: 'DeepSeek', credential: 'sk-first' });
  await service.tail;
  const id = service.state().accounts[0].id;
  assert.equal(service.state().accounts[0].accountName, 'first-account@example.com');

  observedName = null;
  await service.supply(id, 'sk-second-nameless');
  await service.tail;
  assert.equal(service.state().accounts[0].accountName, undefined, 'supply() must clear stale accountName when replacement returns none');
  await service.close();

  const reloaded = new ProviderQuotaService(dir, { now: () => Date.parse(at) });
  assert.equal(reloaded.state().accounts[0].accountName, undefined, 'cleared accountName must not resurrect after restart');
  await reloaded.close();
});

test('every quota route resolves a dedicated vendor guide URL without z.ai wildcard fallback', () => {
  const newlyEnabled = new Set(['qwen', 'mistral', 'grok', 'commandcode', 'amp', 'muse', 'aicodemirror']);
  for (const [adapterId, route] of Object.entries(routes)) {
    const url = guideUrlFor(adapterId);
    assert.ok(url && /^https:\/\//.test(url), `${adapterId} must resolve a valid HTTPS guide URL (got ${url})`);
    if (newlyEnabled.has(route.provider)) {
      assert.equal(url.includes('z.ai'), false, `${adapterId} (${route.provider}) must not fall back to z.ai (got ${url})`);
    }
  }
  assert.equal(guideUrlFor('non-existent-route'), null);
});
