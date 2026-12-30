# Code Signing & Integrity Policy

## Current Release Status

- **Windows Authenticode (Layer 1): Currently Unsigned.** Official Windows x64 installers (`Helm_<version>_x64-setup.exe`) published on GitHub Releases are **not** currently signed with a Windows Authenticode certificate. Windows Defender SmartScreen may display an "Unknown publisher" warning during installation.
- **Artifact Checksums (Always Provided):** Every release includes `nsis-receipt.json` containing the installer's exact byte size, SHA-256 hash, and measured `Get-AuthenticodeSignature` status (`NotSigned` for unsigned builds). Verify before installing:
  ```powershell
  Get-FileHash .\Helm_<version>_x64-setup.exe -Algorithm SHA256
  ```
- **In-App Updater Verification (Layer 2 · Optional Ed25519):** Release builds produced with repository-configured `TAURI_SIGNING_PRIVATE_KEY` and `QUOTADOCK_UPDATER_PUBLIC_KEY` sign the final installer with Tauri Ed25519 Minisign (`.sig` + `latest-tauri.json`) and verify signature + version match before in-app updates. Builds without a compiled updater public key run fail-closed and direct users to verify and download manually from GitHub Releases.

## Build Provenance & Release Controls

- Official release installers are built on GitHub-hosted `windows-latest` runners via [`.github/workflows/release-tauri.yml`](../.github/workflows/release-tauri.yml) from Git tags on `main`.
- Release runs verify TypeScript types and the Rust workspace test suite prior to packaging.
- Releases are uploaded as **Draft** GitHub Releases by default and refuse to overwrite an already published release tag.
- If a trusted Windows Authenticode certificate is integrated in the future, signing will follow the strict two-layer order: Authenticode-sign and verify `Status == Valid` first, then generate the Ed25519 updater `.sig` strictly over the finalized `.exe`.

## Privacy Policy

Helm is local-first and does not collect telemetry, analytics, or crash reports. Local usage statistics and session transcripts remain on the user's machine; external network requests occur only for explicitly user-initiated actions. See [docs/PRIVACY.md](PRIVACY.md) and [SECURITY.md](../SECURITY.md).

---

## 代码签名与校验说明（中文摘要）

- **当前状态（未做 Windows Authenticode 签名）**：目前 GitHub Releases 分发的 Windows x64 安装包（`Helm_<version>_x64-setup.exe`）**未携带 Windows Authenticode 代码签名证书**，安装时 Microsoft Defender SmartScreen 可能提示未知发布者。
- **完整性核验**：每次发布均附带 `nsis-receipt.json`（含字节数、SHA-256 与实际签名状态），安装前请对照核验 SHA-256。
- **应用内更新（Ed25519）**：仅当发布流水线配置了 `TAURI_SIGNING_PRIVATE_KEY` 与编译期公钥 `QUOTADOCK_UPDATER_PUBLIC_KEY` 时启用签名更新；未配置公钥的构建采用 Fail-Closed 策略，仅引导前往 GitHub Releases 核验下载。
- **草稿发布门禁**：tag 触发默认创建草稿 Release 且拒绝覆盖已发布标签；隐私边界见 [docs/PRIVACY.md](PRIVACY.md) 与 [SECURITY.md](../SECURITY.md)。
