# 安全策略

## 报告漏洞

**请不要为安全问题开公开 issue。**

请通过 GitHub 的私密漏洞报告渠道联系维护者：

1. 打开仓库的 **Security** 标签页
2. 选择 **Report a vulnerability**
3. 填写复现步骤与影响

如果该渠道不可用，请开一个**不含技术细节**的 issue，只说明"需要私下沟通安全问题"，维护者会主动联系你。

报告时请包含：受影响的版本或提交、复现步骤、实际影响，以及你愿意公开的程度。请不要附上真实会话内容、认证文件、本机绝对路径或账号标识。

## 本项目的安全不变量

以下承诺按能力区分；显式连接和配置管理有独立权限边界，不能套用用量采集的白名单：

1. **用量采集不读取认证文件、不执行配置。** Rust 引擎白名单（`crates/usage-engine/src/policy.rs`）与遗留 JS 对照壳（`src/m1/policy.js`）均拒绝认证类文件；统计只投影合同允许的用量字段。独立配置检查仅读取用户这次选定范围的静态白名单，不运行 MCP、hooks 或 Skill。显式连接／刷新可按适配器合同读取固定客户端的必要登录字段，不授权后台采集读取这些字段，也不读取浏览器配置或 Cookie。
2. **不修改来源数据库；配置修改必须显式预览和应用。** 源 SQLite 字节及已提交 WAL 页仅载入内存查询，不加写锁、不迁移、不 checkpoint。配置管理可修改所选 Codex／Claude 文件，MCP/Hooks 接入仅修改白名单配置文件，写入前均留存持久化恢复快照（配置管理加密保存，MCP/Hooks 附路径安全校验与锁内 SHA-256 防篡改检测）并支持安全回滚；检查、切页和选择范围不触发写入。
3. **不上传本机统计或会话内容。** 连接／刷新会将必要凭据发给对应服务的固定地址，官方 CLI 登录也会联系其服务；没有第三方凭据中转。应用保留的凭据使用 Windows safeStorage/DPAPI，拒绝明文回退。官方 CLI 的独立 home 可能包含其原生认证文件，不能声称它们也由应用 vault 加密。详见[隐私说明](docs/PRIVACY.md)。
4. **网络与本地进程按能力隔离。** 公开价格下载、额度及授权子进程、固定 `ydan120980-source/helm` 的 Fail-Closed 应用更新检查、用户触发的官方安装／版本检查各有固定路线；启用额度自动刷新后，共享计时器只刷新合格的已有连接，保留冷却和不重叠限制，不自动登录或重读外部客户端认证。Tauri 桌面壳关闭 `withGlobalTauri`、通过不可变 `window.__helmCapabilities` 同步前端特性边界、对托盘小窗 (`tray-card`) 实施严格只读 `tray_*` IPC 权限边界、对主窗导航限制为 `tauri://localhost` / `http://tauri.localhost`；Electron 测试壳通过只读白名单 `helm://app/` 协议加载前端资源并封禁 UNC `file://` 路径。
5. **工作区信任（Workspace Trust）与 Git/外部打开防线。** 被动打开或浏览陌生仓库时绝不执行仓库内 `node_modules/.bin` 脚本、Git hooks 或 `.git/config` 恶意指令（全部内部 `git` 命令强制注入 `-c core.fsmonitor=false -c diff.external= -c core.textconv= -c core.pager=cat -c protocol.file.allow=user` 与 `--` 参数分隔符，且受 Win32 Job Object 超时回收约束）；仅在用户明确授信并落盘至 AppData 后才允许执行本地检查与钩子安装。外部「打开方式」严格拦截 `.exe`/`.bat`/`.cmd`/`.ps1`/`.lnk`/`.vbs`/`.js` 等可执行与脚本扩展名并防路径越界，克隆失败日志自动脱敏凭据。

## 已知安全边界

请在报告前了解当前**已知**的限制，这些是记录在案的设计现状而非新漏洞：

- **未签名构建。** 当前默认发布的 Windows 安装包未进行 Windows Authenticode 代码签名，Windows SmartScreen 会提示未知发布者；请对照发布附件 `nsis-receipt.json` 中的 SHA-256 校验安装包完整性。
- **tokscale 交叉校验边界。** Rust 主线已直接内联 vendored `tokscale-core` 源码（`vendor/tokscale-core`，MIT），不再 spawn 外部 `@tokscale` 二进制；历史 `src/m1/native.js` 及其 SHA-256 校验仅保留在遗留 JS 对照测试壳中。
- **网络封锁边界说明。** Tauri Rust 主线仅在明确功能模块按固定白名单 URL 发起请求，用量采集路径完全离线；遗留 Electron/Node 测试壳中 `src/m1/policy.js:66` 的 `disableNetwork` 覆盖 `fetch`、`node:http/https`、`node:net`、`node:tls` 的常用入口（未覆盖 `http2`/`dgram`/全局 `WebSocket` 等底层 API，并非内核级沙箱）。
- **数据损坏走隔离，配额账号文件支持三代滚动自动恢复。** 损坏的 `statistics.json` / `preferences.json` / `billing.json` / `model-pricing.json` / `quota-cache.json` 会被移入数据目录下的 `quarantine/`，应用以空默认值继续启动，界面上说明发生了什么（不提供通用 `backups/` 导入）。唯一不可重建的加密账号记录 `quota-accounts.json` 在每次合法覆写前保留最近 3 代同级加密副本（`quota-accounts.bak.1..3.json`），主文件损坏被隔离后自动从最近合法副本恢复，并在用户显式移除账号时同步清理旧备份。

## 代码签名与校验说明（Code Signing & Integrity Policy）

1. **Windows Authenticode 代码签名（当前未启用）**：目前 GitHub Releases 分发的 Windows x64 安装包为未签名构建，安装时 SmartScreen 可能提示未知发布者；详见 [docs/CODE-SIGNING-POLICY.md](docs/CODE-SIGNING-POLICY.md)。
2. **Tauri 应用内更新签名（Ed25519 Minisign）**：当发布环境配置了 `TAURI_SIGNING_PRIVATE_KEY` 与编译期公钥 `QUOTADOCK_UPDATER_PUBLIC_KEY` 时，客户端验证 `.sig` 与版本号一致后再执行安装；未配置公钥的构建采用 Fail-Closed 策略，仅引导前往 GitHub Releases 手动核验下载。
3. **验证与透明度**：每次发布附带 `nsis-receipt.json`（含安装包字节数、SHA-256 与 `Get-AuthenticodeSignature` 实测状态），供用户独立核验。

## 支持范围

仅 Windows 10 / 11 x64 是被支持与验证的平台。其他平台上的行为不作安全承诺。
