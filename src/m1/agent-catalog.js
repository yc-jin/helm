'use strict';
// One catalogue for collection, billing and the desktop controls. Quota is a
// separate capability; a local usage adapter does not imply account access.
(function(root, factory) {
  if (typeof module === 'object' && module.exports) module.exports = factory();
  else root.agentCatalog = factory();
})(typeof window === 'undefined' ? this : window, function() {
  const definitions = [
    ['codex', 'Codex', 'Codex Desktop / CLI', '会话日志 · Desktop / CLI'],
    ['claude', 'Claude Code', 'Claude Code', '项目会话 · assistant 用量'],
    ['opencode', 'OpenCode', 'OpenCode', 'SQLite 或历史 message JSON'],
    ['workbuddy', 'WorkBuddy', 'WorkBuddy', '会话明细优先 · 数据库总量作为补充'],
    ['mimo', 'MiMo Code', 'MiMo Code / Desktop', 'SQLite · CLI / Desktop'],
    ['gemini', 'Gemini CLI', 'Gemini CLI', '本地 chats · JSON / JSONL'],
    ['cursor', 'Cursor', 'Cursor IDE / SDK / 用量导出', '自动发现 IDE 对话记录与 SDK index.db；也可导入 runs.ndjson 或逐请求 CSV 统计用量'],
    ['zcode', 'ZCode', 'ZCode', '本地 model_usage · 每次模型调用'],
    ['deepseek', 'DeepSeek Harness', 'DeepSeek Harness', '本地会话 · JSONL / Zstandard · v2–v4'],
    ['antigravity', 'Antigravity', 'Antigravity', '对话记录 · 用量来自 transcript，模型来自对话库'],
    ['copilot', 'GitHub Copilot', 'GitHub Copilot CLI', '本地 session-state · 可选 OTel 调用记录'],
    ['cline', 'Cline', 'Cline IDE / CLI', '任务调用用量 · IDE / CLI'],
    ['pi', 'Pi', 'Pi coding agent', 'v3 会话 JSONL · assistant 用量'],
    ['continue', 'Continue', 'Continue', '本地 devdata.sqlite · 客户端估算用量'],
    ['kilo', 'Kilo Code', 'Kilo Code IDE / CLI', '任务用量 · IDE / CLI 数据库'],
    ['qwen', 'Qwen Code', 'Qwen Code', '本地 chats JSONL · usageMetadata'],
    ['kimi', 'Kimi', 'Kimi CLI / Code', '本地 wire JSONL · 逐调用用量'],
    ['qoder', 'Qoder', 'Qoder IDE / CLI', '项目会话 JSONL · IDE 本地数据库'],
    ['droid', 'Droid', 'Factory Droid CLI', '本地会话 JSONL · Factory Droid'],
    ['mistral', 'Mistral', 'Mistral Vibe CLI', '本地会话 · meta.json / JSONL'],
    ['grok', 'Grok', 'Grok Build CLI / Grok', '本地会话 JSONL · Grok Build'],
    ['commandcode', 'Command Code', 'Command Code CLI', '项目会话 JSONL · Command Code'],
    ['amp', 'Amp', 'Sourcegraph Amp CLI', '本地导出线程 · Amp CLI'],
    ['muse', 'Muse', 'Meta Muse Code / Muse', '本地会话 JSONL · Muse Code'],
    ['glm', 'GLM', 'GLM Coding Plan', 'Z.ai / BigModel Coding Plan 订阅额度'],
    ['minimax', 'MiniMax', 'MiniMax Coding Plan', '5 小时与每周额度 · 国内外'],
    ['ollama', 'Ollama', 'Ollama Cloud', 'Cloud 包含额度与预付余额'],
    ['openrouter', 'OpenRouter', 'OpenRouter API', '账户余额与单 Key 限额'],
    ['openaiapi', 'OpenAI API', 'OpenAI Platform API', '组织 API 费用统计'],
    ['volcengine', '火山引擎', '火山引擎 Ark Coding Plan', '方舟 Coding Plan 窗口额度'],
    ['zenmux', 'ZenMux', 'ZenMux Gateway', '按量余额与 5 小时 / 7 天订阅'],
    ['aihubmix', 'AIHubMix', 'AIHubMix API', '账户与 Key 余额'],
    ['aicodemirror', 'AICodeMirror', 'AICodeMirror 中转', '中转额度（接口待核实）'],
    ['packyapi', 'PackyAPI', 'PackyAPI 中转', '账户余额与订阅额度'],
    ['newapi', 'NewAPI', 'NewAPI / OneAPI 网关', '自定义中转站点余额'],
    ['sub2api', 'Sub2API', 'Sub2API 订阅网关', '自定义站点余额与订阅窗口'],
    ['devin', 'Devin', 'Cognition Devin', '企业版 ACU 消耗统计']
  ];
  const usageOnly = new Set(['copilot','cline','pi','continue','kilo','qwen','kimi']);
  const quotaOnly = new Set(['glm','minimax','ollama','openrouter','openaiapi','volcengine','zenmux','aihubmix','aicodemirror','packyapi','newapi','sub2api','devin']);
  const builtinIds = Object.freeze(definitions.map(([id]) => id));
  const builtinSet = new Set(builtinIds);
  const markTone = Object.freeze({ codex: ' ff-mark-mono', opencode: ' ff-mark-mono', mimo: ' ff-mark-mono', copilot: ' ff-mark-mono', pi: ' ff-mark-mono', continue: ' ff-mark-mono', antigravity: ' ff-mark-antigravity', grok: ' ff-mark-mono', glm: ' ff-mark-mono', commandcode: ' ff-mark-mono', ollama: ' ff-mark-mono', openrouter: ' ff-mark-mono', openaiapi: ' ff-mark-mono', droid: ' ff-mark-mono', aicodemirror: ' ff-mark-mono', packyapi: ' ff-mark-mono', newapi: ' ff-mark-mono', sub2api: ' ff-mark-mono', zenmux: ' ff-mark-mono', amp: ' ff-mark-mono', devin: ' ff-mark-mono', muse: ' ff-mark-mono' });
  const cardNames = Object.freeze({ deepseek: 'DeepSeek', copilot: 'Copilot', commandcode: 'Command Code', openaiapi: 'OpenAI API' });
  const agents = Object.fromEntries(definitions.map(([id, name, label, hint]) => [id, Object.freeze({name, label, hint, icon:'agents/' + id, quota:id === 'codex', ...(usageOnly.has(id) ? {usageOnly:true} : {}), ...(quotaOnly.has(id) ? {quotaOnly:true} : {})})]));
  function install(catalog) {
    if(!catalog || typeof catalog !== 'object')return;
    let changed=false;
    for(const [id,meta] of Object.entries(catalog)) if(/^custom-[a-f0-9-]{36}$/.test(id) && typeof meta.name==='string' && meta.name.length<=80) {const next={name:meta.name,label:meta.name,hint:meta.archived?'已移除 · 历史统计保留':'自定义 JSONL · 逐请求用量',icon:'ui/layout-grid',quota:false,custom:true,archived:meta.archived===true};if(JSON.stringify(agents[id])!==JSON.stringify(next)){agents[id]=Object.freeze(next);changed=true;}}
    if(changed && typeof window!=='undefined')window.dispatchEvent(new Event('source-catalog'));
  }
  if(typeof window!=='undefined')install(window.previewUsage?.sourceCatalog);
  return Object.freeze({agents,builtinIds,isBuiltin:id=>builtinSet.has(id),isQuotaOnly:id=>quotaOnly.has(id),markTone,cardNames,install,get sources(){return Object.freeze(Object.keys(agents).filter(id=>!agents[id].quotaOnly));},get labels(){return Object.freeze(Object.fromEntries(Object.entries(agents).map(([id,a])=>[id,a.label])));}});
});
