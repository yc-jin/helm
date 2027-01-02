# Helm

> **Local-first Windows desktop workbench for AI coding agents** — see what every agent costs, how much quota is left, and what actually happened in each session, without uploading anything. (Tauri v2 + Rust + React, MIT licensed.)

> Windows 本地 AI 编码 Agent 桌面工作台：用量、费用、额度、会话记录，一个地方看全；数据不出本机，零遥测。

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
![Platform](https://img.shields.io/badge/platform-Windows%20x64-lightgrey)
![Desktop](https://img.shields.io/badge/desktop-Tauri%20v2%20%2B%20Rust-orange)
![Node](https://img.shields.io/badge/node-%3E%3D22.15.0-green)

![Helm overview — quota windows, daily cost, today's tokens](docs/assets/screenshots/overview.png)

## Why Helm / 为什么需要 Helm

If you use more than one AI coding agent — Codex, Claude Code, Cursor, OpenCode, Qoder, Antigravity — your usage is scattered across a dozen local folders, your costs are guesses, and quota limits only show up when you hit them.

Helm reads those local records, **read-only**, and turns them into one dashboard: how many tokens each agent used, what that would cost at API prices, how much quota is left, and what each session actually did. Nothing leaves your machine.

如果你同时用好几个 AI 编程 Agent，用量散在十几个本地目录里，费用靠猜，额度总在用完时才发现。Helm 只读解析这些本地记录，汇总成一个面板：每个 Agent 用了多少 Token、按 API 价算多少钱、额度还剩多少、每次会话到底做了什么。数据不出本机。

## Screenshots / 界面一览

| Usage statistics / 用量统计 | Session reader / 会话阅读 |
| --- | --- |
| ![Statistics](docs/assets/screenshots/statistics.png) | ![Session reader](docs/assets/screenshots/session-reader.png) |
| **Project workbench — Git graph & diff / 项目工作台** | **Agent management / Agent 管理** |
| ![Project Git graph](docs/assets/screenshots/project-git.png) | ![Agent management](docs/assets/screenshots/agent-management.png) |

**Tray mini card / 托盘小卡片** — the tightest quota, today's cost, and recent sessions without opening the main window. 不打开主窗口也能看最紧张的额度、今日费用和最近会话。

| Overview / 总览 | Statistics / 统计 | Per-agent quota / 单 Agent 额度 |
| --- | --- | --- |
| ![Tray overview](docs/assets/screenshots/tray-overview.png) | ![Tray statistics](docs/assets/screenshots/tray-statistics.png) | ![Tray Claude quota](docs/assets/screenshots/tray-claude.png) |

## Features / 功能

### Usage Analytics / 用量统计

- **24 built-in local coding agents + 13 quota-only API/gateway platforms (37 built-in) + custom JSONL** — see the [supported agents & quota platforms](#supported-agents--quota-platforms-24-local-agents--13-quota-platforms--custom-jsonl) tables.
- Total / today / 7-day / 30-day ranges; daily trends, yearly activity heatmap, per-model and per-agent breakdowns, and a local **Daily / 7-Day Work Recap card** with one-click Markdown export.
- **Professional Request Logs**: multi-dimensional sorting (time, cost, duration, TTFT, tokens, cache hit), 6 anomaly quick-filters (slow, low cache, high tokens, unpriced, usage conflict), detailed breakdown drawer, and direct jump to the matching session turn.
- **Incremental collection**: file watch + change stamps — unchanged sources are not re-parsed.
- Time-range aggregation runs locally over the SQLite WAL ledger and incremental snapshot cache (covered by local synthetic performance tests).

### Cost Estimation / 费用估算

- **API-equivalent cost** from built-in pricing snapshots, shown as an interval — never a false single number.
- Dedicated Cost page: composition per 1M tokens and per $100, monthly estimates with month-over-month comparison, subscription comparison (your monthly fee vs. API-equivalent cost), cache hit rate and estimated savings, and CSV export of aggregate tables.
- **Honest accounting**: unknown token fields stay `null` (never zero-filled); unpriced models are listed explicitly (never treated as free).

### Quota Monitoring / 额度监控

- Codex via the official CLI; Claude Code via official CLI OAuth / passive statusline; more agents via experimental web routes (see table).
- **System notifications with DND & severity control**: scheduled Do Not Disturb (cross-midnight supported), minimum severity, 15-minute per-source cooldown, and alert rules — thresholds adjustable, and Helm only reads existing readings, never fires extra requests.
- **Windows native global hotkey** (`Alt+Space` or custom recorded shortcut) to summon or dismiss the tray mini card or main window from anywhere with 0% idle CPU.
- The **tray icon and mini card show the tightest quota at a glance**; closing the window keeps Helm in the tray, pausing background animations and trimming hot caches; optional launch at startup.

### Transcript Reader / 会话阅读

- Per-round reading with a virtualized table of contents, slender position rail, high-usage / spike turn badges, per-turn star bookmarks, one-click sanitized handoff, live follow-along, copy, and Markdown export.
- **Unified Files & Images side panel**: inspect changed, read, and attached files alongside a lazy-loaded image gallery and Lightbox (2× zoom, keyboard stepping, copy image, save, and jump-to-turn).
- **Up to 3 sessions side by side**; drag to rearrange; **multi-term AND / quoted phrase / `-exclude` / scoped search** backed by a rebuildable 64 MiB local SQLite FTS5 index; `Ctrl+K` global command palette (`>` commands, project workbench jump, recent sessions, and pages).
- Records in formats Helm does not recognize fold away instead of disappearing.

### Project Workbench & Optional Extensions / 项目工作台与可选扩展

- **Focused Git / Worktree & Cross-Project Storage Workbench**: commit graph across branches, side-by-side diffs, project docs & tech-stack overview, per-project sessions & budgets, and a **cross-project cold-cache manager** (stale build cleanup, orphan temp cache cleanup, process-lock protection, and two-step human confirmation).
- **Workbench Extensions (`workbench-extensions` Cargo feature, enabled by default in frozen maintenance)**: default Windows releases include the dual-channel Agent Comm Board, 4-tool Stdio MCP server (`helm.exe --mcp-server`), runtime hooks (`helm.exe --hook`), and protected-paths guard (`helm-governance` / `helm-agent-mesh`). Passing `--no-default-features` (`-LeanPublic` / `enable_extensions: false`) builds an optional lean binary that compiles out those 78 extension IPC commands and automatically hides all board/governance UI entry points.
- Manage installed **Skills, MCP servers, Hooks, plugins, and instruction files** locally with a cross-agent **Alignment Matrix** and persistent **Restore History** (external-change detection + pre-rollback safety snapshot) — changes are previewed before applying.
- **Source management**: per-source status, add local directories, disable or exclude locations. Disabling a source stops collection; history is kept.

![Project docs and README browser](docs/assets/screenshots/project-docs.png)

## Download & Verification / 下载与校验

- **Official downloads**: Windows x64 installers exclusively from [GitHub Releases](https://github.com/yc-jin/helm/releases). Never redistribute installers via messaging apps.
- **Unsigned Windows binaries**: public Windows builds are currently **unsigned** (no Authenticode code-signing certificate). Windows SmartScreen may display an "Unknown publisher" warning on first launch — always verify the installer's SHA-256 against `nsis-receipt.json` before installing. See [docs/CODE-SIGNING-POLICY.md](docs/CODE-SIGNING-POLICY.md).
- **Verify SHA-256**: every release ships `nsis-receipt.json` alongside the installer. Verify integrity before installing:

```powershell
Get-FileHash .\Helm_0.1.24_x64-setup.exe -Algorithm SHA256
```

- **Updater manifest**: when configured in release CI, `latest-tauri.json` carries a separate Ed25519 Tauri updater signature (independent of Windows Authenticode).

## Privacy & Security / 隐私与安全

Helm enforces four strict local-first invariants (see [SECURITY.md](SECURITY.md) and [docs/PRIVACY.md](docs/PRIVACY.md)):

1. **Usage collection never reads auth files**: collector whitelists reject `auth`, `credentials`, `config`, `settings`, `storage`, and `token` files. Explicit quota connections only read documented credentials after user action.
2. **Read-only source access**: source SQLite databases (including committed WAL pages) are read into isolated read-only snapshots without opening write locks, running migrations, or checkpointing source files.
3. **No telemetry or automatic uploads**: usage statistics and session transcripts stay on the local machine. Optional GitHub private-repo sync uploads only daily aggregate counts when explicitly triggered by the user.
4. **No model inference calls**: account quota adapters query read-only billing/quota endpoints only and never send prompts or tool calls.

The Rust desktop mainline compiles vendored `tokscale-core` in-process from `vendor/tokscale-core` without spawning an external binary; the legacy Node/Electron parity harness still verifies `@tokscale` against a pinned SHA-256 before every spawn.

## Supported Agents & Quota Platforms (24 Local Agents + 13 Quota Platforms + Custom JSONL)

### Local Coding Agents (24 Built-In)

| Agent | Local Usage Sources | Quota Support |
| --- | --- | --- |
| Codex | `~/.codex/sessions`, `~/.codex/archived_sessions` (JSONL / `.jsonl.zst`) | Official Codex CLI |
| Claude Code | `~/.claude/projects`, `~/.claude/transcripts` | Official CLI OAuth / Passive statusline / Experimental web |
| OpenCode | `~/.local/share/opencode` (SQLite / JSON) | Console Zen device login / Go / Experimental web |
| WorkBuddy | `~/.workbuddy/projects`, `workbuddy.db` | Client login / Credit API / Experimental web |
| MiMo Code | `~/.local/share/mimocode` (SQLite) | Experimental web |
| Gemini CLI | `~/.gemini/tmp` (`chats` JSON/JSONL) | Code Assist OAuth / Experimental Gemini web |
| Cursor | `~/.cursor/projects` (SDK `index.db` / `runs.ndjson` / usage CSV) | Client login / Experimental web |
| ZCode | `~/.zcode/cli/db/db.sqlite` | Device login |
| DeepSeek Harness | `~/.dsh/sessions`, `~/.dsh/profiles/desktop/sessions` (JSONL / zstd) | Official API balance / Experimental web |
| Antigravity | `~/.gemini/antigravity/brain` | Official CLI `/usage` / Passive statusline |
| GitHub Copilot | `~/.copilot/session-state` / OTel | Experimental API (`GITHUB_TOKEN` / `gh auth token`) |
| Cline | VS Code `saoudrizwan.claude-dev/tasks` / `~/.cline/data/sessions` | Experimental API |
| Pi | `~/.pi/agent/sessions` (v3 JSONL) | Usage only |
| Continue | `~/.continue/dev_data/devdata.sqlite` | Usage only (estimated) |
| Kilo Code | VS Code `kilocode.kilo-code/tasks` / `~/.local/share/kilo/kilo.db` | Experimental API |
| Qwen Code | `~/.qwen/projects/*/chats/*.jsonl` | Experimental Coding Plan API (Bailian CN / Model Studio Global) |
| Kimi | `~/.kimi/sessions`, `~/.kimi-code/sessions` (`wire.jsonl`) | Experimental API |
| Qoder | `~/.qoder`, `~/.qoder-cn` (JSONL & local DB) | Experimental web (Global & CN isolated) |
| Droid (Factory) | `~/.factory/sessions` (JSONL) | Official API key (`X-Factory-Org-Id` optional) |
| Mistral Vibe | `~/.vibe/logs/session` (`meta.json` / `messages.jsonl`) | Experimental web (Vibe subscription + wallet credits) |
| Grok Build | `~/.grok/sessions` (`updates.jsonl`) | Experimental CLI token (`~/.grok/auth.json`) |
| Command Code | `~/.commandcode/projects` (JSONL) | Experimental API key (`~/.commandcode/auth.json`) / Experimental web |
| Amp | `~/.config/amp/threads`, `~/.local/share/amp/threads` (JSON / JSONL) | Experimental API key (`AMP_API_KEY` / `secrets.json`) |
| Muse Code | `~/.muse/sessions`, `~/.config/muse/sessions` (JSONL) | Experimental CLI device token (`~/.config/muse/auth.json`) |

### API & Gateway Quota Platforms (13 Built-In, Quota Only)

| Platform | Quota Support |
| --- | --- |
| GLM (BigModel / Z.ai) | Official API key (CN & Global isolated) |
| MiniMax | Coding Plan API key (CN & Global) |
| Ollama | Official Cloud API (included & prepaid credits) |
| OpenRouter | Official API key (credits + key limits) |
| OpenAI API | Official Admin key (30d organization costs) |
| 火山引擎 (Volcengine Ark) | Official AK/SK SigV4 API / Experimental web |
| ZenMux | Official API key (Pay-as-you-go & Subscription) |
| AIHubMix | Official API key / Self account balance |
| AICodeMirror | Experimental web (credits & plan) |
| PackyAPI | Relay API / Billing endpoint (custom HTTPS base URL supported) |
| NewAPI | Relay API / Billing endpoint (custom HTTPS base URL + `New-Api-User`) |
| Sub2API | Relay account & subscription endpoint (custom HTTPS base URL) |
| Devin | Enterprise ACU consumption API (custom HTTPS base URL supported) |

## Pricing Semantics / 计价口径

Built-in pricing snapshots (`catalog/models-dev-prices.json` and `catalog/prices.json`) follow strict accounting rules:

- Unknown token fields stay `null` (never zero-filled).
- Unpriced models are listed explicitly (never treated as free).
- Pricing snapshot sync workflow is documented in [docs/m1/PRICING-SYNC-20261004.md](docs/m1/PRICING-SYNC-20261004.md); run `npm run pricing:check` to check drift and `npm run pricing:sync` to regenerate.

## Architecture / 架构

```text
catalog/                    Canonical shared JSON catalogs (prices, models-dev-prices, model-rules, provider-catalog, protocol-defaults, release-repo)
crates/usage-engine/        Rust usage collector, pricing, transcript reader
                            — usage ledger stored in local SQLite (WAL) with an incremental snapshot cache
crates/quota-engine/        Rust provider catalog, quota adapters, DPAPI vault (with 3-generation rolling backups), GitHub & update clients
crates/project-workspace/   Rust Git / worktree, storage scanner, GitHub PR & board derivation
crates/helm-governance/     Default-on (`workbench-extensions`, frozen maintenance) multi-tier code governance & protected-paths guard
crates/helm-agent-mesh/     Default-on (`workbench-extensions`, frozen maintenance) independent review-loop engine & Agent Workspace Bus
vendor/tokscale-core/       Vendored Rust token-usage core compiled in-process
src-tauri/                  Tauri v2 Windows desktop host (`helm.exe`), tray & updater (`withGlobalTauri: false`)
ui/                         React 19 + TypeScript + Tailwind v4 frontend source (demo bridges stripped from Tauri prod builds)
design/desktop-reference/   Renderer host assets & built UI bundle
src/m1/, src/quota/         Frozen legacy Electron/Node parity & regression test harness
scripts/m1/                 Build, staging, audit, and verification scripts
tests/m1/                   Unit, UI logic, and architecture guard tests
```

The Rust engine is the source of truth for collection and pricing; `src/m1/` and `src/quota/` are frozen as the legacy Electron/Node parity and regression test baseline. See [CHANGELOG.md](CHANGELOG.md) for what changed in each version.

## Development & Verification (Windows 10 / 11 x64)

Prerequisites: **Windows 10/11 x64**, **Node.js >= 22.15.0**, **Rust (stable, `x86_64-pc-windows-msvc` or `x86_64-pc-windows-gnu`)**, **Git**.

```powershell
# 1. Install JS dependencies and verify lint, types, unit tests, and runtime audit
npm ci --ignore-scripts --no-audit --no-fund
node node_modules/electron/install.js
npm run verify
npm run audit:runtime

# 2. Verify Rust workspace (full + lean public check)
node scripts/m1/stage-tauri-reader.js
cargo test --workspace --locked -j 1
cargo check -p quotadock-desktop --no-default-features --locked -j 1

# 3. Build Tauri Windows x64 NSIS installer (add -LeanPublic for lean public release)
pwsh -NoProfile -File scripts/m1/package-tauri-release-windows.ps1 -CheckOnly
```

## Documentation / 文档

- [Code Signing Policy](docs/CODE-SIGNING-POLICY.md)
- [Privacy & Data Handling](docs/PRIVACY.md)
- [Security Policy](SECURITY.md)
- [Contributing Guide](CONTRIBUTING.md)
- [Data Contract](docs/m1/DATA-CONTRACT.md)
- [Upstream Provenance](docs/UPSTREAM-PROVENANCE.md)

## Contributing / 参与贡献

Issues and pull requests are welcome — see [CONTRIBUTING.md](CONTRIBUTING.md). Helm is a public preview: bug reports with reproduction steps are the most helpful contribution right now.

## License & Attribution

MIT — see [LICENSE](LICENSE). Third-party notices and asset licenses are listed in [NOTICE](NOTICE), [docs/m1/UPSTREAM.md](docs/m1/UPSTREAM.md), and [design/desktop-reference/LICENSES.md](design/desktop-reference/LICENSES.md).
