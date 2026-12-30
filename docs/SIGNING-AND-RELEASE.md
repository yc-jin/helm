# Helm Windows 打包校验与代码签名指南

Helm 的 Windows 发布区分**两层独立校验**：

| 层级 | 用途 | 当前状态 | 对应配置 |
| --- | --- | --- | --- |
| **Layer 1 · Windows Authenticode** | 消除 Windows SmartScreen「未知发布者」告警、验证发布者身份 | **当前未签名**（`signing_provider` 默认 `unsigned`；未来接入受信任 CA 证书后再启用） | `WINDOWS_SIGN_COMMAND` 或 `WINDOWS_CERTIFICATE_THUMBPRINT` + `WINDOWS_TIMESTAMP_URL` |
| **Layer 2 · Tauri Updater Minisign (Ed25519)** | 验证应用内自动更新清单 `latest-tauri.json`、`.sig` 签名与版本号一致性 | 可选免费启用（未配置公钥的构建 Fail-Closed，引导手动前往 Release 下载） | `TAURI_SIGNING_PRIVATE_KEY`（Secret）、`TAURI_SIGNING_PRIVATE_KEY_PASSWORD`（Secret）、`QUOTADOCK_UPDATER_PUBLIC_KEY`（Variable） |

## 严格顺序红线（未来启用 Authenticode 时）

**必须先做 Windows Authenticode 签名，再生成 Tauri Minisign `.sig`。**

若通过 `WINDOWS_SIGN_COMMAND` 或 `WINDOWS_CERTIFICATE_THUMBPRINT` 接入 `scripts/m1/package-tauri-release-windows.ps1`，Tauri 会在打包主程序与 NSIS 安装包时自动调用 Authenticode 签名，**然后再计算 `.sig`**，确保 `.exe`、`.sig` 与 `nsis-receipt.json` 字节完全一致。

## 1. 生成 Tauri Updater 密钥对（免费、离线生成）

在个人受控终端生成（切勿提交私钥到仓库）：

```powershell
# 先执行 npm ci 安装锁定的 @tauri-apps/cli，再调用本地二进制生成密钥
.\node_modules\.bin\tauri.cmd signer generate -w "$env:USERPROFILE\.helm-signing\helm-updater.key"
```

配置到 GitHub 仓库 `Settings → Secrets and variables → Actions`：

- Secret `TAURI_SIGNING_PRIVATE_KEY`：私钥文件全文
- Secret `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`：私钥口令（若设置了口令）
- Variable `QUOTADOCK_UPDATER_PUBLIC_KEY`：对应 `.pub` 公钥单行文本（编译期嵌入 `src-tauri/src/update_host.rs`）

## 2. 未来接入自定义 Windows Authenticode 证书（`package-tauri-release-windows.ps1`）

`scripts/m1/package-tauri-release-windows.ps1` 已预留两种标准接入方式（二选一，不可同时设置）：

### 方式 A：`WINDOWS_SIGN_COMMAND`（云 HSM / CI 签名工具）

适用于 Certum SimplySign、SSL.com `CodeSignTool`、DigiCert KeyLocker `smctl`、Azure Trusted Signing `SignTool` 等。命令中**必须包含 `%1`**（Tauri 会依次替换为主程序与 NSIS 安装包的绝对路径）：

```powershell
$env:WINDOWS_SIGN_COMMAND = 'signtool.exe sign /tr http://time.certum.pl /td sha256 /fd sha256 /sha1 <40位指纹> "%1"'
```

### 方式 B：`WINDOWS_CERTIFICATE_THUMBPRINT`（本机证书存储 / 虚拟智能卡）

```powershell
$env:WINDOWS_CERTIFICATE_THUMBPRINT = '<40位十六进制SHA-1指纹>'
$env:WINDOWS_TIMESTAMP_URL = 'http://time.certum.pl'
```

## 3. 打包前只读预检

```powershell
# 预检当前环境密钥与签名配置（不触发构建、不联网）
pwsh -NoProfile -File scripts/m1/package-tauri-release-windows.ps1 -CheckOnly

# 若已接入 Authenticode 证书，启用强门禁（Get-AuthenticodeSignature 非 Valid 即中止）
pwsh -NoProfile -File scripts/m1/package-tauri-release-windows.ps1 -TargetDir "$env:TEMP\helm-release-target" -RequireAuthenticode
```

打包完成后，脚本会将 `authenticodeStatus`、`authenticodeSubject`、`authenticodeThumbprint`、`authenticodeTimestamped` 与安装包 `sha256` 写入 `nsis-receipt.json`。

## 4. 升级兼容性锚点提醒

无论未来是否启用签名或更换发布者名称，以下标识在迁移方案落地前**不得改动**：

- `src-tauri/tauri.conf.json` 中的 `"identifier": "dev.quotadock.reader"`（影响 `%APPDATA%\dev.quotadock.reader` 账本与 `--statusline` 路径）
- `src-tauri/windows/hooks.nsh` 的卸载清理目录
- DPAPI 加密熵前缀与单实例唤醒事件名
