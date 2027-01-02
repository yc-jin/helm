//! Data-driven, non-hardcoded MCP & runtime-hook adapter engine for all Helm-tracked AI Agents.
//!
//! Design invariants:
//! - Built-in adapter rules live in declarative JSON (`default_mcp_adapters.json`), not ad-hoc match chains.
//! - Users and Agents can override any adapter's config path or register custom MCP tools in
//!   `<usage_dir>/mesh/mcp-adapters.json` without modifying Helm binaries.
//! - Every config mutation acquires a per-file OS lock, backs up the target file to
//!   `<usage_dir>/mesh/config-backups/`, preserves JSONC comments, and writes atomically.
//! - Never reads or modifies authentication/token files or `~/.claude.json`.

use crate::jsonc_edit::{
    get_nested_value, has_jsonc_comments, parse_jsonc_object, patch_jsonc_nested_entry,
};
use crate::store_io::{
    read_json_bounded, with_file_lock, write_bytes_atomic, write_json_atomic, MAX_MESH_JSON_BYTES,
};
use project_workspace::display_path;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

const DEFAULT_ADAPTERS_JSON: &str = include_str!("default_mcp_adapters.json");
const CODEX_TOML_BEGIN: &str = "# >>> helm-mcp-start";
const CODEX_TOML_END: &str = "# <<< helm-mcp-end";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigFormat {
    JsonMcpServers,
    JsonMcpServersStdio,
    JsonCopilotLocal,
    JsonMcpLocal,
    JsonNestedMcpServers,
    JsonAmpMcpServers,
    TomlCodex,
    TomlVibe,
    YamlContinueDropin,
    ManualOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathRuleMode {
    EnvFile,
    EnvDirExistingFile,
    EnvDirFile,
    ExistingFile,
    ExistingGlobSubdir,
    InExistingDir,
    CreateDefault,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookProtocol {
    ClaudeSettings,
    CodexHooks,
    GeminiSettings,
    QoderSettings,
    CursorHooks,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    Cli,
    #[default]
    Editor,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliDispatchSpec {
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_stdin_prompt")]
    pub stdin_prompt: bool,
}

fn default_stdin_prompt() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpHealth {
    Connected,
    StalePath,
    ShadowConfig,
    Disconnected,
    Manual,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PathRule {
    pub mode: PathRuleMode,
    #[serde(default)]
    pub env_var: Option<String>,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub required_dir: Option<String>,
    #[serde(default)]
    pub format: Option<ConfigFormat>,
    #[serde(default)]
    pub legacy: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookSpec {
    pub scope: String,
    pub protocol: HookProtocol,
    pub path: String,
    pub label: String,
    #[serde(default)]
    pub pre_event: Option<String>,
    #[serde(default)]
    pub pre_matcher: Option<String>,
    #[serde(default)]
    pub pre_arg: Option<String>,
    #[serde(default)]
    pub stop_event: Option<String>,
    #[serde(default)]
    pub stop_arg: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdapterManifestEntry {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub channel_kind: ChannelKind,
    #[serde(default)]
    pub cli_dispatch: Option<CliDispatchSpec>,
    pub scope: String,
    pub format: ConfigFormat,
    #[serde(default)]
    pub detect_bins: Vec<String>,
    #[serde(default)]
    pub detect_dirs: Vec<String>,
    #[serde(default)]
    pub detect_files: Vec<String>,
    #[serde(default)]
    pub path_rules: Vec<PathRule>,
    #[serde(default)]
    pub claude_mcpjson_approve: bool,
    #[serde(default)]
    pub hook: Option<HookSpec>,
    #[serde(default)]
    pub manual_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdapterPathOverride {
    pub config_path: String,
    #[serde(default)]
    pub format: Option<ConfigFormat>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomAgentAdapter {
    pub id: String,
    pub label: String,
    pub config_path: String,
    pub format: ConfigFormat,
    #[serde(default = "default_user_scope")]
    pub scope: String,
    #[serde(default)]
    pub channel_kind: ChannelKind,
}

fn default_user_scope() -> String {
    "user".to_owned()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomMcpAdaptersFile {
    #[serde(default)]
    pub overrides: BTreeMap<String, AdapterPathOverride>,
    #[serde(default)]
    pub custom_agents: Vec<CustomAgentAdapter>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentMcpStatus {
    pub agent: String,
    pub label: String,
    pub channel_kind: ChannelKind,
    pub cli_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cli_bin_path: Option<String>,
    pub scope: String,
    pub installed: bool,
    pub mcp_connected: bool,
    pub health: McpHealth,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health_detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow_config_path: Option<String>,
    pub format: ConfigFormat,
    pub custom_path: bool,
    pub custom_agent: bool,
    pub hook_supported: bool,
    pub hook_connected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hook_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hook_config_path: Option<String>,
    pub can_auto_connect: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_path: Option<String>,
    pub manual_snippet: String,
    pub note: String,
}

#[derive(Debug, Clone)]
pub struct ResolveEnv {
    pub home: Option<PathBuf>,
    pub appdata: Option<PathBuf>,
    pub local_appdata: Option<PathBuf>,
    pub project_root: Option<PathBuf>,
    pub exe: String,
    pub env_overrides: BTreeMap<String, String>,
    pub check_path_bins: bool,
}

impl ResolveEnv {
    pub fn from_system(project_root: Option<&Path>, exe: String) -> Self {
        let home = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
            .filter(|p| p.is_absolute());
        let appdata = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute());
        let local_appdata = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute());
        Self {
            home,
            appdata,
            local_appdata,
            project_root: project_root.map(Path::to_path_buf),
            exe,
            env_overrides: BTreeMap::new(),
            check_path_bins: true,
        }
    }

    fn get_env(&self, key: &str) -> Option<String> {
        if let Some(v) = self.env_overrides.get(key) {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
            return None;
        }
        if !self.check_path_bins {
            // In isolated unit tests, never leak ambient host env variables.
            return None;
        }
        std::env::var(key)
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    }

    fn expand_template(&self, template: &str) -> Option<PathBuf> {
        let rest = if let Some(r) = template.strip_prefix("$HOME") {
            let base = self.home.as_ref()?;
            return Some(join_rel(base, r));
        } else if let Some(r) = template.strip_prefix("$APPDATA") {
            let base = self.appdata.as_ref()?;
            return Some(join_rel(base, r));
        } else if let Some(r) = template.strip_prefix("$LOCALAPPDATA") {
            let base = self.local_appdata.as_ref()?;
            return Some(join_rel(base, r));
        } else if let Some(r) = template.strip_prefix("$PROJECT") {
            let base = self.project_root.as_ref()?;
            return Some(join_rel(base, r));
        } else {
            template
        };
        let p = PathBuf::from(rest);
        if p.is_absolute() {
            Some(p)
        } else {
            None
        }
    }
}

fn join_rel(base: &Path, suffix: &str) -> PathBuf {
    let trimmed = suffix.trim_start_matches(['/', '\\']);
    if trimmed.is_empty() {
        return base.to_path_buf();
    }
    let mut out = base.to_path_buf();
    for part in trimmed.split(['/', '\\']).filter(|s| !s.is_empty()) {
        out.push(part);
    }
    out
}

pub fn builtin_adapter_manifest() -> Vec<AdapterManifestEntry> {
    serde_json::from_str(DEFAULT_ADAPTERS_JSON).unwrap_or_default()
}

fn custom_adapters_path(usage_dir: &Path) -> PathBuf {
    usage_dir.join("mesh").join("mcp-adapters.json")
}

pub fn load_custom_adapters(usage_dir: &Path) -> CustomMcpAdaptersFile {
    let path = custom_adapters_path(usage_dir);
    read_json_bounded(&path, MAX_MESH_JSON_BYTES, true)
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn save_custom_adapters(usage_dir: &Path, cfg: &CustomMcpAdaptersFile) -> Result<(), String> {
    let path = custom_adapters_path(usage_dir);
    with_file_lock(&path, || write_json_atomic(&path, cfg))
        .map_err(|_| "MCP_ADAPTER_CONFIG_SAVE_FAILED".to_owned())
}

pub fn validate_custom_config_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return Err("MCP_CUSTOM_PATH_INVALID".to_owned());
    }
    let path = PathBuf::from(trimmed);
    if !path.is_absolute() {
        return Err("MCP_CUSTOM_PATH_MUST_BE_ABSOLUTE".to_owned());
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err("MCP_CUSTOM_PATH_TRAVERSAL".to_owned());
        }
    }
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .ok_or_else(|| "MCP_CUSTOM_PATH_INVALID".to_owned())?;
    let forbidden_exact = [
        ".claude.json",
        "auth.json",
        "credentials.json",
        ".credentials.yaml",
        ".credentials.yml",
        ".env",
        "secrets.json",
        "tokens.json",
        "oauth.json",
        "keychain.json",
    ];
    if forbidden_exact.contains(&file_name.as_str())
        || file_name.starts_with(".env.")
        || file_name.contains("credential")
        || file_name.contains("secret")
        || file_name.contains("keychain")
        || file_name.contains("token")
    {
        return Err("MCP_CUSTOM_PATH_FORBIDDEN_SENSITIVE".to_owned());
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(ext.as_str(), "json" | "jsonc" | "toml" | "yaml" | "yml") {
        return Err("MCP_CUSTOM_PATH_UNSUPPORTED_EXT".to_owned());
    }
    if path.exists() {
        let meta = fs::symlink_metadata(&path).map_err(|_| "MCP_CUSTOM_PATH_UNREADABLE".to_owned())?;
        if meta.file_type().is_symlink() || meta.is_dir() {
            return Err("MCP_CUSTOM_PATH_SYMLINK_OR_DIR".to_owned());
        }
    }
    Ok(path)
}

fn sanitize_custom_agent_id(raw: &str) -> Result<String, String> {
    let cleaned: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(['-', '_']).to_owned();
    if trimmed.is_empty() || trimmed.len() > 40 {
        return Err("CUSTOM_AGENT_ID_INVALID".to_owned());
    }
    let id = if trimmed.starts_with("custom-") {
        trimmed
    } else {
        format!("custom-{trimmed}")
    };
    Ok(id)
}

pub fn set_agent_config_override(
    usage_dir: &Path,
    agent_id: &str,
    config_path: &str,
    format: Option<ConfigFormat>,
) -> Result<CustomMcpAdaptersFile, String> {
    let validated = validate_custom_config_path(config_path)?;
    let mut cfg = load_custom_adapters(usage_dir);
    let inferred = format.or_else(|| infer_format_from_path(&validated));
    cfg.overrides.insert(
        agent_id.trim().to_ascii_lowercase(),
        AdapterPathOverride {
            config_path: display_path(&validated),
            format: inferred,
        },
    );
    save_custom_adapters(usage_dir, &cfg)?;
    Ok(cfg)
}

pub fn clear_agent_config_override(
    usage_dir: &Path,
    agent_id: &str,
) -> Result<CustomMcpAdaptersFile, String> {
    let mut cfg = load_custom_adapters(usage_dir);
    cfg.overrides.remove(&agent_id.trim().to_ascii_lowercase());
    save_custom_adapters(usage_dir, &cfg)?;
    Ok(cfg)
}

pub fn upsert_custom_agent_adapter(
    usage_dir: &Path,
    id_or_label: &str,
    label: &str,
    config_path: &str,
    format: ConfigFormat,
) -> Result<CustomMcpAdaptersFile, String> {
    let validated = validate_custom_config_path(config_path)?;
    let clean_label = label.trim();
    if clean_label.is_empty() || clean_label.len() > 64 {
        return Err("CUSTOM_AGENT_LABEL_INVALID".to_owned());
    }
    if format == ConfigFormat::ManualOnly {
        return Err("CUSTOM_AGENT_FORMAT_INVALID".to_owned());
    }
    let id = sanitize_custom_agent_id(if id_or_label.trim().is_empty() {
        clean_label
    } else {
        id_or_label
    })?;
    let mut cfg = load_custom_adapters(usage_dir);
    let entry = CustomAgentAdapter {
        id: id.clone(),
        label: clean_label.to_owned(),
        config_path: display_path(&validated),
        format,
        scope: "user".to_owned(),
        channel_kind: ChannelKind::Editor,
    };
    if let Some(slot) = cfg.custom_agents.iter_mut().find(|a| a.id == id) {
        *slot = entry;
    } else {
        if cfg.custom_agents.len() >= 32 {
            return Err("CUSTOM_AGENT_LIMIT_REACHED".to_owned());
        }
        cfg.custom_agents.push(entry);
    }
    save_custom_adapters(usage_dir, &cfg)?;
    Ok(cfg)
}

pub fn remove_custom_agent_adapter(
    usage_dir: &Path,
    agent_id: &str,
) -> Result<CustomMcpAdaptersFile, String> {
    let mut cfg = load_custom_adapters(usage_dir);
    let target = agent_id.trim().to_ascii_lowercase();
    cfg.custom_agents.retain(|a| a.id != target);
    cfg.overrides.remove(&target);
    save_custom_adapters(usage_dir, &cfg)?;
    Ok(cfg)
}

fn infer_format_from_path(path: &Path) -> Option<ConfigFormat> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "toml" => Some(ConfigFormat::TomlCodex),
        "yaml" | "yml" => Some(ConfigFormat::YamlContinueDropin),
        _ => None,
    }
}

#[derive(Debug, Clone)]
struct ResolvedCandidate {
    path: PathBuf,
    format: ConfigFormat,
    legacy: bool,
}

#[derive(Debug, Clone)]
struct ResolvedAdapter {
    entry: AdapterManifestEntry,
    primary: Option<ResolvedCandidate>,
    all_candidates: Vec<ResolvedCandidate>,
    custom_path: bool,
    custom_agent: bool,
}

fn path_dedup_key(path: &Path) -> String {
    let s = display_path(path).replace('\\', "/");
    #[cfg(windows)]
    {
        s.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        s
    }
}

fn resolve_candidates_for_entry(
    entry: &AdapterManifestEntry,
    override_cfg: Option<&AdapterPathOverride>,
    env: &ResolveEnv,
) -> (Option<ResolvedCandidate>, Vec<ResolvedCandidate>, bool) {
    let mut primary: Option<ResolvedCandidate> = None;
    let mut all = Vec::new();
    let mut seen = HashSet::new();
    let mut custom_path = false;

    if let Some(ov) = override_cfg {
        if let Ok(p) = validate_custom_config_path(&ov.config_path) {
            let fmt = ov.format.unwrap_or_else(|| {
                if entry.format == ConfigFormat::ManualOnly {
                    ConfigFormat::JsonMcpServers
                } else {
                    entry.format
                }
            });
            let cand = ResolvedCandidate {
                path: p,
                format: fmt,
                legacy: false,
            };
            seen.insert(path_dedup_key(&cand.path));
            primary = Some(cand.clone());
            all.push(cand);
            custom_path = true;
        }
    }

    for rule in &entry.path_rules {
        let fmt = rule.format.unwrap_or(entry.format);
        let maybe_path: Option<(PathBuf, bool)> = match rule.mode {
            PathRuleMode::EnvFile => rule
                .env_var
                .as_deref()
                .and_then(|v| env.get_env(v))
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| (p, true)),
            PathRuleMode::EnvDirExistingFile => rule
                .env_var
                .as_deref()
                .and_then(|v| env.get_env(v))
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|dir| {
                    let p = join_rel(&dir, &rule.path);
                    let active = p.is_file();
                    (p, active)
                }),
            PathRuleMode::EnvDirFile => rule
                .env_var
                .as_deref()
                .and_then(|v| env.get_env(v))
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|dir| (join_rel(&dir, &rule.path), true)),
            PathRuleMode::ExistingFile => env.expand_template(&rule.path).map(|p| {
                let active = p.is_file();
                (p, active)
            }),
            PathRuleMode::ExistingGlobSubdir => {
                rule.path.split_once("/*/").and_then(|(prefix, suffix)| {
                    let parent = env.expand_template(prefix)?;
                    let entries = fs::read_dir(&parent).ok()?;
                    let mut best: Option<(PathBuf, u128, u64)> = None;
                    for entry in entries.flatten() {
                        let Ok(dir_meta) = fs::symlink_metadata(entry.path()) else {
                            continue;
                        };
                        if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
                            continue;
                        }
                        let candidate = join_rel(&entry.path(), suffix);
                        let Ok(meta) = fs::symlink_metadata(&candidate) else {
                            continue;
                        };
                        if meta.file_type().is_symlink() || !meta.is_file() {
                            continue;
                        }
                        let mtime = meta
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_millis())
                            .unwrap_or(0);
                        let len = meta.len();
                        let better = match &best {
                            None => true,
                            Some((_, bm, bl)) => (len > 0 && *bl == 0) || (mtime, len) > (*bm, *bl),
                        };
                        if better {
                            best = Some((candidate, mtime, len));
                        }
                    }
                    best.map(|(p, _, _)| (p, true))
                })
            }
            PathRuleMode::InExistingDir => {
                let dir_ok = rule
                    .required_dir
                    .as_deref()
                    .and_then(|d| env.expand_template(d))
                    .is_some_and(|d| d.is_dir());
                env.expand_template(&rule.path).map(|p| (p, dir_ok))
            }
            PathRuleMode::CreateDefault => env.expand_template(&rule.path).map(|p| (p, true)),
        };

        let Some((path, matched_for_primary)) = maybe_path else {
            continue;
        };
        let key = path_dedup_key(&path);
        let cand = ResolvedCandidate {
            path,
            format: fmt,
            legacy: rule.legacy,
        };
        if primary.is_none() && matched_for_primary {
            primary = Some(cand.clone());
        }
        if seen.insert(key) {
            all.push(cand);
        }
    }

    (primary, all, custom_path)
}

fn load_effective_adapters(usage_dir: &Path, env: &ResolveEnv) -> Vec<ResolvedAdapter> {
    let custom = load_custom_adapters(usage_dir);
    let mut out = Vec::new();
    for entry in builtin_adapter_manifest() {
        let ov = custom.overrides.get(&entry.id);
        let (primary, all_candidates, custom_path) = resolve_candidates_for_entry(&entry, ov, env);
        out.push(ResolvedAdapter {
            entry,
            primary,
            all_candidates,
            custom_path,
            custom_agent: false,
        });
    }
    for custom_agent in custom.custom_agents {
        let Ok(path) = validate_custom_config_path(&custom_agent.config_path) else {
            continue;
        };
        let cand = ResolvedCandidate {
            path,
            format: custom_agent.format,
            legacy: false,
        };
        let entry = AdapterManifestEntry {
            id: custom_agent.id,
            label: custom_agent.label,
            channel_kind: custom_agent.channel_kind,
            cli_dispatch: None,
            scope: custom_agent.scope,
            format: custom_agent.format,
            detect_bins: Vec::new(),
            detect_dirs: Vec::new(),
            detect_files: Vec::new(),
            path_rules: Vec::new(),
            claude_mcpjson_approve: false,
            hook: None,
            manual_hint: None,
        };
        out.push(ResolvedAdapter {
            entry,
            primary: Some(cand.clone()),
            all_candidates: vec![cand],
            custom_path: true,
            custom_agent: true,
        });
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MeshConfigBackupMeta {
    id: String,
    at: String,
    summary: String,
    target_path: String,
    backup_file: String,
    before_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    after_sha256: Option<String>,
    #[serde(default)]
    existed_before: bool,
}

const MAX_MESH_BACKUPS: usize = 60;
const MAX_BACKUP_FILE_BYTES: usize = 2 * 1024 * 1024;

struct PendingMeshBackup {
    backup_dir: PathBuf,
    backup_dest: Option<PathBuf>,
    committed: bool,
    meta: MeshConfigBackupMeta,
}

impl Drop for PendingMeshBackup {
    fn drop(&mut self) {
        if !self.committed {
            if let Some(ref dest) = self.backup_dest {
                let _ = fs::remove_file(dest);
            }
        }
    }
}

fn read_bounded_regular(path: &Path, limit: usize) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let meta = fs::symlink_metadata(path).map_err(|_| "FILE_UNREADABLE".to_owned())?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err("MCP_CUSTOM_PATH_SYMLINK_OR_DIR".to_owned());
    }
    if meta.len() > limit as u64 {
        return Err("FILE_TOO_LARGE".to_owned());
    }
    let file = fs::File::open(path).map_err(|_| "FILE_UNREADABLE".to_owned())?;
    let mut buf = Vec::with_capacity(meta.len().min(limit as u64) as usize);
    file.take((limit as u64) + 1)
        .read_to_end(&mut buf)
        .map_err(|_| "FILE_UNREADABLE".to_owned())?;
    if buf.len() > limit {
        return Err("FILE_TOO_LARGE".to_owned());
    }
    Ok(buf)
}

fn validate_backup_filename(id: &str, name: &str) -> Result<(), String> {
    let mut comps = Path::new(name).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => {}
        _ => return Err("CONFIG_BACKUP_UNAVAILABLE".to_owned()),
    }
    let expected_prefix = format!("{id}-");
    if !name.starts_with(&expected_prefix) || !name.ends_with(".bak") {
        return Err("CONFIG_BACKUP_UNAVAILABLE".to_owned());
    }
    Ok(())
}

fn validate_restore_target(raw: &str) -> Result<PathBuf, String> {
    let target = validate_custom_config_path(raw)?;
    if let Some(parent) = target.parent() {
        if let Ok(meta) = fs::symlink_metadata(parent) {
            if meta.file_type().is_symlink() {
                return Err("MCP_CUSTOM_PATH_SYMLINK_OR_DIR".to_owned());
            }
        }
    }
    Ok(target)
}

fn prune_old_backups(backup_dir: &Path) {
    let Ok(rd) = fs::read_dir(backup_dir) else {
        return;
    };
    let mut metas: Vec<(String, PathBuf, Option<String>)> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if !p.file_name()?.to_str()?.ends_with(".meta.json") {
                return None;
            }
            let bytes = read_bounded_regular(&p, 64 * 1024).ok()?;
            let meta = serde_json::from_slice::<MeshConfigBackupMeta>(&bytes).ok()?;
            let bak = validate_backup_filename(&meta.id, &meta.backup_file)
                .ok()
                .map(|()| meta.backup_file);
            Some((meta.at, p, bak))
        })
        .collect();
    if metas.len() <= MAX_MESH_BACKUPS {
        return;
    }
    metas.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, meta_path, bak_name) in metas.into_iter().skip(MAX_MESH_BACKUPS) {
        let _ = fs::remove_file(&meta_path);
        if let Some(bak) = bak_name {
            let _ = fs::remove_file(backup_dir.join(bak));
        }
    }
}

fn sha256_hex_bytes(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn backup_before_write(
    usage_dir: &Path,
    target: &Path,
    summary: &str,
) -> Option<PendingMeshBackup> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let backup_dir = usage_dir.join("mesh").join("config-backups");
    let _ = fs::create_dir_all(&backup_dir);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0u128, |d| d.as_millis());
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let id = format!("mesh-{now_ms}-{seq}");
    let name = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("config");
    let backup_file = format!("{id}-{name}.bak");
    let dest = backup_dir.join(&backup_file);
    let (existed_before, before_sha256, backup_dest) = if target.is_file() {
        let Ok(bytes) = read_bounded_regular(target, MAX_BACKUP_FILE_BYTES) else {
            return None;
        };
        if write_bytes_atomic(&dest, &bytes).is_err() {
            return None;
        }
        (true, sha256_hex_bytes(&bytes), Some(dest))
    } else {
        (false, String::new(), None)
    };
    let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    Some(PendingMeshBackup {
        backup_dir,
        backup_dest,
        committed: false,
        meta: MeshConfigBackupMeta {
            id,
            at,
            summary: summary.to_owned(),
            target_path: target.to_string_lossy().to_string(),
            backup_file,
            before_sha256,
            after_sha256: None,
            existed_before,
        },
    })
}

fn finalize_backup(pending: Option<PendingMeshBackup>, target: &Path) {
    let Some(mut p) = pending else {
        return;
    };
    p.meta.after_sha256 = read_bounded_regular(target, MAX_BACKUP_FILE_BYTES)
        .ok()
        .map(|b| sha256_hex_bytes(&b));
    let meta_path = p.backup_dir.join(format!("{}.meta.json", p.meta.id));
    if let Ok(raw) = serde_json::to_vec_pretty(&p.meta) {
        if write_bytes_atomic(&meta_path, &raw).is_ok() {
            p.committed = true;
            prune_old_backups(&p.backup_dir);
        }
    }
}

/// Lists structured MCP/Hooks configuration backups created by `helm-agent-mesh` in the same
/// schema as `ConfigManager::history` so they appear in one unified Restore History view.
pub fn list_mesh_config_backups(usage_dir: &Path) -> Vec<Value> {
    let backup_dir = usage_dir.join("mesh").join("config-backups");
    let Ok(rd) = fs::read_dir(&backup_dir) else {
        return Vec::new();
    };
    let mut entries: Vec<MeshConfigBackupMeta> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let fname = p.file_name()?.to_str()?;
            let expected_id = fname.strip_suffix(".meta.json")?;
            let bytes = read_bounded_regular(&p, 64 * 1024).ok()?;
            let meta = serde_json::from_slice::<MeshConfigBackupMeta>(&bytes).ok()?;
            if meta.id != expected_id {
                return None;
            }
            validate_restore_target(&meta.target_path).ok()?;
            validate_backup_filename(&meta.id, &meta.backup_file).ok()?;
            Some(meta)
        })
        .collect();
    entries.sort_by(|a, b| b.at.cmp(&a.at));
    entries
        .into_iter()
        .take(40)
        .map(|meta| {
            let target = Path::new(&meta.target_path);
            let bak_path = backup_dir.join(&meta.backup_file);
            let backup_exists = !meta.existed_before
                || fs::symlink_metadata(&bak_path)
                    .map(|m| m.file_type().is_file() && !m.file_type().is_symlink())
                    .unwrap_or(false);
            let current_sha = read_bounded_regular(target, MAX_BACKUP_FILE_BYTES)
                .ok()
                .map(|b| sha256_hex_bytes(&b));
            let unchanged_since = current_sha == meta.after_sha256;
            let file_name = target
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(&meta.target_path)
                .to_owned();
            json!({
                "id": meta.id,
                "at": meta.at,
                "summary": meta.summary,
                "files": [file_name],
                "targetPath": meta.target_path,
                "restorable": backup_exists && unchanged_since,
                "canForceRestore": backup_exists && !unchanged_since,
                "externalChanged": !unchanged_since,
                "source": "mesh",
            })
        })
        .collect()
}

/// Restores a structured MCP/Hooks backup by id. Refuses with `CONFIG_CHANGED` if the target file
/// was externally modified after Helm wrote it unless `force` is explicitly true (still backs up
/// current state before overwriting). Validates target path containment, non-symlink invariants,
/// and checks SHA-256 strictly inside the per-file lock to prevent TOCTOU races.
pub fn restore_mesh_config_backup(
    usage_dir: &Path,
    id: &str,
    force: bool,
) -> Result<Value, String> {
    if !id.starts_with("mesh-")
        || id.len() > 80
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("CONFIG_UNDO_UNAVAILABLE".to_owned());
    }
    let backup_dir = usage_dir.join("mesh").join("config-backups");
    let meta_path = backup_dir.join(format!("{id}.meta.json"));
    let raw_meta = read_bounded_regular(&meta_path, 64 * 1024)
        .map_err(|_| "CONFIG_UNDO_UNAVAILABLE".to_owned())?;
    let meta: MeshConfigBackupMeta =
        serde_json::from_slice(&raw_meta).map_err(|_| "CONFIG_UNDO_UNAVAILABLE".to_owned())?;
    if meta.id != id {
        return Err("CONFIG_UNDO_UNAVAILABLE".to_owned());
    }
    let target = validate_restore_target(&meta.target_path)?;
    validate_backup_filename(id, &meta.backup_file)?;
    with_file_lock(&target, || {
        let target = validate_restore_target(&meta.target_path)?;
        let current_sha = if target.exists() {
            Some(sha256_hex_bytes(&read_bounded_regular(
                &target,
                MAX_BACKUP_FILE_BYTES,
            )?))
        } else {
            None
        };
        if !force && current_sha != meta.after_sha256 {
            return Err("CONFIG_CHANGED".to_owned());
        }
        let safety_pending = backup_before_write(
            usage_dir,
            &target,
            &format!("回滚前自动保护（{}）", meta.summary),
        );
        if meta.existed_before {
            let bak_path = backup_dir.join(&meta.backup_file);
            let old_bytes = read_bounded_regular(&bak_path, MAX_BACKUP_FILE_BYTES)
                .map_err(|_| "CONFIG_BACKUP_UNAVAILABLE".to_owned())?;
            write_bytes_atomic(&target, &old_bytes)
                .map_err(|_| "MCP_CONFIG_WRITE_FAILED".to_owned())?;
        } else if target.exists() {
            let tmeta = fs::symlink_metadata(&target)
                .map_err(|_| "MCP_CONFIG_WRITE_FAILED".to_owned())?;
            if tmeta.file_type().is_symlink() || !tmeta.file_type().is_file() {
                return Err("MCP_CUSTOM_PATH_SYMLINK_OR_DIR".to_owned());
            }
            fs::remove_file(&target).map_err(|_| "MCP_CONFIG_WRITE_FAILED".to_owned())?;
        }
        finalize_backup(safety_pending, &target);
        Ok(json!({ "restored": true, "id": id, "targetPath": meta.target_path }))
    })
}

fn normalize_exe_for_compare(raw: &str) -> String {
    let stripped = raw
        .trim()
        .trim_matches('"')
        .trim_start_matches(r"\\?\")
        .replace('\\', "/");
    #[cfg(windows)]
    {
        stripped.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        stripped
    }
}

fn commands_match(configured: &str, current_exe: &str) -> bool {
    let a = normalize_exe_for_compare(configured);
    let b = normalize_exe_for_compare(current_exe);
    !a.is_empty() && a == b
}

fn json_container_path(format: ConfigFormat) -> Option<&'static [&'static str]> {
    match format {
        ConfigFormat::JsonMcpServers
        | ConfigFormat::JsonMcpServersStdio
        | ConfigFormat::JsonCopilotLocal => Some(&["mcpServers"]),
        ConfigFormat::JsonMcpLocal => Some(&["mcp"]),
        ConfigFormat::JsonNestedMcpServers => Some(&["mcp", "servers"]),
        ConfigFormat::JsonAmpMcpServers => Some(&["amp.mcpServers"]),
        ConfigFormat::TomlCodex
        | ConfigFormat::TomlVibe
        | ConfigFormat::YamlContinueDropin
        | ConfigFormat::ManualOnly => {
            None
        }
    }
}

fn build_json_entry(format: ConfigFormat, exe: &str, agent_id: &str) -> Value {
    match format {
        ConfigFormat::JsonMcpServers
        | ConfigFormat::JsonNestedMcpServers
        | ConfigFormat::JsonAmpMcpServers => json!({
            "command": exe,
            "args": ["--mcp-server", "--agent", agent_id]
        }),
        ConfigFormat::JsonMcpServersStdio => json!({
            "type": "stdio",
            "command": exe,
            "args": ["--mcp-server", "--agent", agent_id]
        }),
        ConfigFormat::JsonCopilotLocal => json!({
            "type": "local",
            "command": exe,
            "args": ["--mcp-server", "--agent", agent_id],
            "tools": ["*"]
        }),
        ConfigFormat::JsonMcpLocal => json!({
            "type": "local",
            "command": [exe, "--mcp-server", "--agent", agent_id],
            "enabled": true
        }),
        _ => json!({
            "command": exe,
            "args": ["--mcp-server", "--agent", agent_id]
        }),
    }
}

fn extract_helm_command_from_file(path: &Path, format: ConfigFormat) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    let raw = fs::read_to_string(path).ok()?;
    match format {
        ConfigFormat::TomlCodex => extract_codex_toml_command(&raw),
        ConfigFormat::TomlVibe => extract_vibe_toml_command(&raw),
        ConfigFormat::YamlContinueDropin => extract_continue_yaml_command(&raw),
        ConfigFormat::ManualOnly => None,
        _ => {
            let container = json_container_path(format)?;
            let parsed = parse_jsonc_object(&raw).ok()?;
            let entry = get_nested_value(&parsed, container, "helm")?;
            if let Some(cmd_str) = entry.get("command").and_then(Value::as_str) {
                return Some(cmd_str.to_owned());
            }
            if let Some(arr) = entry.get("command").and_then(Value::as_array) {
                if let Some(first) = arr.first().and_then(Value::as_str) {
                    return Some(first.to_owned());
                }
            }
            // Entry exists even if command shape is non-standard -> mark empty so health reports stale.
            Some(String::new())
        }
    }
}

fn extract_codex_toml_command(raw: &str) -> Option<String> {
    let mut in_helm = false;
    let mut found_section = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed == "[mcp_servers.helm]" {
            in_helm = true;
            found_section = true;
            continue;
        }
        if in_helm && trimmed.starts_with('[') && !trimmed.starts_with("[mcp_servers.helm.") {
            in_helm = false;
        }
        if in_helm {
            if let Some(rest) = trimmed.strip_prefix("command") {
                let rest = rest.trim_start();
                if let Some(rhs) = rest.strip_prefix('=') {
                    let val = rhs.trim();
                    if let Ok(s) = serde_json::from_str::<String>(val) {
                        return Some(s);
                    }
                    return Some(val.trim_matches(['"', '\'']).to_owned());
                }
            }
        }
    }
    if found_section {
        Some(String::new())
    } else {
        None
    }
}

fn extract_continue_yaml_command(raw: &str) -> Option<String> {
    if !raw.contains("--mcp-server") && !raw.contains("name: helm") {
        return None;
    }
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("command:") {
            let val = rest.trim();
            if let Ok(s) = serde_json::from_str::<String>(val) {
                return Some(s);
            }
            return Some(val.trim_matches(['"', '\'']).to_owned());
        }
    }
    Some(String::new())
}

fn update_codex_toml_mcp(
    usage_dir: &Path,
    path: &Path,
    exe: &str,
    agent_id: &str,
    connect: bool,
) -> Result<(), String> {
    with_file_lock(path, || {
        let action_summary = format!(
            "{} {} 的 Helm MCP 配置",
            if connect { "连接" } else { "断开" },
            agent_id
        );
        let pending_bak = backup_before_write(usage_dir, path, &action_summary);
        let existing = fs::read_to_string(path).unwrap_or_default();
        let mut cleaned = existing;
        if let (Some(start), Some(end)) = (cleaned.find(CODEX_TOML_BEGIN), cleaned.find(CODEX_TOML_END)) {
            if start < end {
                let after = end + CODEX_TOML_END.len();
                cleaned.replace_range(start..after, "");
            }
        }
        if cleaned.contains("[mcp_servers.helm]") {
            let mut out_lines = Vec::new();
            let mut skipping = false;
            for line in cleaned.lines() {
                let trimmed = line.trim();
                if trimmed == "[mcp_servers.helm]" {
                    skipping = true;
                    continue;
                }
                if skipping && trimmed.starts_with('[') && !trimmed.starts_with("[mcp_servers.helm.") {
                    skipping = false;
                }
                if !skipping {
                    out_lines.push(line);
                }
            }
            cleaned = out_lines.join("\n");
        }
        let trimmed = cleaned.trim_end().to_owned();
        let next = if connect {
            let escaped = exe.replace('\\', "\\\\").replace('"', "\\\"");
            let block = format!(
                "{CODEX_TOML_BEGIN}\n[mcp_servers.helm]\ncommand = \"{escaped}\"\nargs = [\"--mcp-server\", \"--agent\", \"{agent_id}\"]\n{CODEX_TOML_END}\n"
            );
            if trimmed.is_empty() {
                block
            } else {
                format!("{trimmed}\n\n{block}")
            }
        } else if trimmed.is_empty() {
            String::new()
        } else {
            format!("{trimmed}\n")
        };
        write_bytes_atomic(path, next.as_bytes()).map_err(|_| "MCP_CONFIG_WRITE_FAILED".to_owned())?;
        finalize_backup(pending_bak, path);
        Ok(())
    })
}

fn update_continue_yaml_mcp(
    usage_dir: &Path,
    path: &Path,
    exe: &str,
    agent_id: &str,
    connect: bool,
) -> Result<(), String> {
    with_file_lock(path, || {
        let action_summary = format!(
            "{} {} 的 Helm MCP 配置",
            if connect { "连接" } else { "断开" },
            agent_id
        );
        let pending_bak = backup_before_write(usage_dir, path, &action_summary);
        if !connect {
            if path.is_file() {
                fs::remove_file(path).map_err(|_| "MCP_CONFIG_WRITE_FAILED".to_owned())?;
            }
            finalize_backup(pending_bak, path);
            return Ok(());
        }
        let escaped = serde_json::to_string(exe).map_err(|_| "MCP_CONFIG_ENCODE_FAILED".to_owned())?;
        let yaml = format!(
            "name: Helm MCP\nversion: 0.0.1\nschema: v1\nmcpServers:\n  - name: helm\n    command: {escaped}\n    args:\n      - \"--mcp-server\"\n      - \"--agent\"\n      - \"{agent_id}\"\n"
        );
        write_bytes_atomic(path, yaml.as_bytes()).map_err(|_| "MCP_CONFIG_WRITE_FAILED".to_owned())?;
        finalize_backup(pending_bak, path);
        Ok(())
    })
}

fn update_json_or_jsonc_mcp(
    usage_dir: &Path,
    path: &Path,
    format: ConfigFormat,
    exe: &str,
    agent_id: &str,
    connect: bool,
) -> Result<(), String> {
    let container = json_container_path(format).ok_or_else(|| "MCP_FORMAT_UNSUPPORTED".to_owned())?;
    with_file_lock(path, || {
        let raw = if path.is_file() {
            fs::read_to_string(path).map_err(|_| "MCP_CONFIG_READ_FAILED".to_owned())?
        } else {
            String::new()
        };
        if !connect && raw.trim().is_empty() {
            return Ok(());
        }
        let entry = build_json_entry(format, exe, agent_id);
        let patched = patch_jsonc_nested_entry(
            &raw,
            container,
            "helm",
            if connect { Some(&entry) } else { None },
        )?;
        let pending_bak = backup_before_write(
            usage_dir,
            path,
            &format!("{} {} 的 Helm MCP 配置", if connect { "连接" } else { "断开" }, agent_id),
        );
        write_bytes_atomic(path, patched.as_bytes())
            .map_err(|_| "MCP_CONFIG_WRITE_FAILED".to_owned())?;
        finalize_backup(pending_bak, path);
        Ok(())
    })
}

fn extract_vibe_toml_command(raw: &str) -> Option<String> {
    let mut in_block = false;
    let mut in_mcp_server = false;
    let mut in_helm_table = false;
    let mut found = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed == CODEX_TOML_BEGIN {
            in_block = true;
            continue;
        }
        if trimmed == CODEX_TOML_END {
            in_block = false;
            in_mcp_server = false;
            in_helm_table = false;
            continue;
        }
        if trimmed == "[[mcp_servers]]" {
            in_mcp_server = true;
            in_helm_table = in_block;
            continue;
        }
        if trimmed.starts_with('[') {
            in_mcp_server = false;
            in_helm_table = false;
            continue;
        }
        if in_mcp_server {
            if let Some(rest) = trimmed.strip_prefix("name") {
                if rest.trim_start().starts_with('=') && rest.contains("\"helm\"") {
                    in_helm_table = true;
                    found = true;
                }
            }
        }
        if in_helm_table {
            if let Some(rest) = trimmed.strip_prefix("command") {
                if let Some(rhs) = rest.trim_start().strip_prefix('=') {
                    let val = rhs.trim();
                    if let Ok(s) = serde_json::from_str::<String>(val) {
                        return Some(s);
                    }
                    return Some(val.trim_matches(['"', '\'']).to_owned());
                }
            }
        }
    }
    found.then(String::new)
}

fn strip_unmarked_vibe_helm_tables(raw: &str) -> String {
    let lines: Vec<&str> = raw.lines().collect();
    let mut out: Vec<&str> = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        if lines[i].trim() == "[[mcp_servers]]" {
            let mut j = i + 1;
            let mut is_helm = false;
            while j < lines.len() && !lines[j].trim().starts_with('[') {
                let t = lines[j].trim();
                if let Some(rest) = t.strip_prefix("name") {
                    if rest.trim_start().starts_with('=') && rest.contains("\"helm\"") {
                        is_helm = true;
                    }
                }
                j += 1;
            }
            if is_helm {
                i = j;
                continue;
            }
        }
        out.push(lines[i]);
        i += 1;
    }
    out.join("\n")
}

fn update_vibe_toml_mcp(
    usage_dir: &Path,
    path: &Path,
    exe: &str,
    agent_id: &str,
    connect: bool,
) -> Result<(), String> {
    with_file_lock(path, || {
        let action_summary = format!(
            "{} {} 的 Helm MCP 配置",
            if connect { "连接" } else { "断开" },
            agent_id
        );
        let pending_bak = backup_before_write(usage_dir, path, &action_summary);
        let mut cleaned = fs::read_to_string(path).unwrap_or_default();
        if let (Some(start), Some(end)) = (cleaned.find(CODEX_TOML_BEGIN), cleaned.find(CODEX_TOML_END)) {
            if start < end {
                cleaned.replace_range(start..(end + CODEX_TOML_END.len()), "");
            }
        }
        cleaned = strip_unmarked_vibe_helm_tables(&cleaned);
        let trimmed = cleaned.trim_end().to_owned();
        let next = if connect {
            let escaped = exe.replace('\\', "\\\\").replace('"', "\\\"");
            let block = format!(
                "{CODEX_TOML_BEGIN}\n[[mcp_servers]]\nname = \"helm\"\ntransport = \"stdio\"\ncommand = \"{escaped}\"\nargs = [\"--mcp-server\", \"--agent\", \"{agent_id}\"]\n{CODEX_TOML_END}\n"
            );
            if trimmed.is_empty() {
                block
            } else {
                format!("{trimmed}\n\n{block}")
            }
        } else if trimmed.is_empty() {
            String::new()
        } else {
            format!("{trimmed}\n")
        };
        write_bytes_atomic(path, next.as_bytes()).map_err(|_| "MCP_CONFIG_WRITE_FAILED".to_owned())?;
        finalize_backup(pending_bak, path);
        Ok(())
    })
}

fn update_candidate_file(
    usage_dir: &Path,
    cand: &ResolvedCandidate,
    exe: &str,
    agent_id: &str,
    connect: bool,
) -> Result<(), String> {
    match cand.format {
        ConfigFormat::TomlCodex => update_codex_toml_mcp(usage_dir, &cand.path, exe, agent_id, connect),
        ConfigFormat::TomlVibe => update_vibe_toml_mcp(usage_dir, &cand.path, exe, agent_id, connect),
        ConfigFormat::YamlContinueDropin => {
            update_continue_yaml_mcp(usage_dir, &cand.path, exe, agent_id, connect)
        }
        ConfigFormat::ManualOnly => Err("MCP_MANUAL_ONLY".to_owned()),
        _ => update_json_or_jsonc_mcp(usage_dir, &cand.path, cand.format, exe, agent_id, connect),
    }
}

fn sync_claude_mcpjson_approval(
    usage_dir: &Path,
    project_root: &Path,
    connect: bool,
) -> Result<(), String> {
    let settings_path = project_root.join(".claude").join("settings.local.json");
    with_file_lock(&settings_path, || {
        let raw = if settings_path.is_file() {
            fs::read_to_string(&settings_path).map_err(|_| "MCP_CONFIG_READ_FAILED".to_owned())?
        } else {
            if !connect {
                return Ok(());
            }
            String::new()
        };
        let mut root = parse_jsonc_object(&raw)?;
        let obj = root
            .as_object_mut()
            .ok_or_else(|| "MCP_CONFIG_INVALID_JSON".to_owned())?;
        let mut list: Vec<Value> = obj
            .get("enabledMcpjsonServers")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        list.retain(|v| v.as_str() != Some("helm"));
        if connect {
            list.push(Value::String("helm".to_owned()));
            obj.insert("enabledMcpjsonServers".to_owned(), Value::Array(list));
        } else if obj.contains_key("enabledMcpjsonServers") {
            obj.insert("enabledMcpjsonServers".to_owned(), Value::Array(list));
        } else {
            return Ok(());
        }
        let pending_bak = backup_before_write(usage_dir, &settings_path, "更新 Claude Code 项目 MCP 启用列表");
        let rendered = serde_json::to_string_pretty(&root)
            .map_err(|_| "MCP_CONFIG_ENCODE_FAILED".to_owned())?;
        write_bytes_atomic(&settings_path, format!("{rendered}\n").as_bytes())
            .map_err(|_| "MCP_CONFIG_WRITE_FAILED".to_owned())?;
        finalize_backup(pending_bak, &settings_path);
        Ok(())
    })
}

fn hook_command_for_exe(exe: &str, arg: &str, agent: &str) -> String {
    let normalized = exe.replace('\\', "/");
    format!("\"{normalized}\" --hook {arg} --agent {agent}")
}

fn is_helm_hook_entry(entry: &Value) -> bool {
    let text = entry.to_string();
    text.contains("--hook ")
        && (text.contains("pre-tool-use")
            || text.contains("before-tool")
            || text.contains("after-file-edit")
            || text.contains("after-agent")
            || text.contains("--hook stop"))
}

fn inspect_hook_connected(spec: &HookSpec, env: &ResolveEnv) -> (bool, Option<PathBuf>) {
    let Some(path) = env.expand_template(&spec.path) else {
        return (false, None);
    };
    if !path.is_file() {
        return (false, Some(path));
    }
    let connected = fs::read_to_string(&path)
        .ok()
        .and_then(|raw| parse_jsonc_object(&raw).ok())
        .and_then(|root| root.get("hooks").cloned())
        .map(|hooks| {
            let pre_ok = spec
                .pre_event
                .as_deref()
                .and_then(|ev| hooks.get(ev))
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().any(is_helm_hook_entry));
            let stop_ok = spec
                .stop_event
                .as_deref()
                .and_then(|ev| hooks.get(ev))
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().any(is_helm_hook_entry));
            pre_ok || stop_ok
        })
        .unwrap_or(false);
    (connected, Some(path))
}

pub fn set_agent_hooks_with_env(
    usage_dir: &Path,
    agent: &str,
    env: &ResolveEnv,
    connect: bool,
) -> Result<bool, String> {
    let adapters = load_effective_adapters(usage_dir, env);
    let target = adapters
        .into_iter()
        .find(|a| a.entry.id == agent)
        .ok_or_else(|| "HOOK_AGENT_UNSUPPORTED".to_owned())?;
    let spec = target
        .entry
        .hook
        .ok_or_else(|| "HOOK_AGENT_UNSUPPORTED".to_owned())?;
    let path = env
        .expand_template(&spec.path)
        .ok_or_else(|| "PROJECT_REQUIRED_FOR_HOOK".to_owned())?;

    with_file_lock(&path, || {
        let raw = if path.is_file() {
            fs::read_to_string(&path).map_err(|_| "HOOK_CONFIG_READ_FAILED".to_owned())?
        } else {
            String::new()
        };
        let mut root = parse_jsonc_object(&raw).map_err(|_| "HOOK_CONFIG_INVALID_JSON".to_owned())?;
        let obj = root
            .as_object_mut()
            .ok_or_else(|| "HOOK_CONFIG_INVALID_JSON".to_owned())?;
        if spec.protocol == HookProtocol::CursorHooks && !obj.contains_key("version") {
            obj.insert("version".to_owned(), json!(1));
        }
        let hooks = obj.entry("hooks".to_owned()).or_insert_with(|| json!({}));
        if !hooks.is_object() {
            *hooks = json!({});
        }
        let hooks_map = hooks.as_object_mut().unwrap();

        let mut events: Vec<(&str, Option<&str>, &str)> = Vec::new();
        if let (Some(ev), Some(arg)) = (spec.pre_event.as_deref(), spec.pre_arg.as_deref()) {
            events.push((ev, spec.pre_matcher.as_deref(), arg));
        }
        if let (Some(ev), Some(arg)) = (spec.stop_event.as_deref(), spec.stop_arg.as_deref()) {
            events.push((ev, None, arg));
        }

        for (event, matcher, arg) in events {
            let arr = hooks_map
                .entry(event.to_owned())
                .or_insert_with(|| json!([]));
            if !arr.is_array() {
                *arr = json!([]);
            }
            let list = arr.as_array_mut().unwrap();
            list.retain(|entry| !is_helm_hook_entry(entry));
            if connect {
                let cmd = hook_command_for_exe(&env.exe, arg, &target.entry.id);
                let entry = match spec.protocol {
                    HookProtocol::CursorHooks => json!({ "command": cmd }),
                    HookProtocol::GeminiSettings => {
                        let handler = json!({
                            "name": format!("helm-{arg}"),
                            "type": "command",
                            "command": cmd,
                            "timeout": 5000
                        });
                        if let Some(m) = matcher {
                            json!({ "matcher": m, "hooks": [handler] })
                        } else {
                            json!({ "hooks": [handler] })
                        }
                    }
                    HookProtocol::ClaudeSettings
                    | HookProtocol::CodexHooks
                    | HookProtocol::QoderSettings => {
                        let handler = json!({ "type": "command", "command": cmd });
                        if let Some(m) = matcher {
                            json!({ "matcher": m, "hooks": [handler] })
                        } else {
                            json!({ "hooks": [handler] })
                        }
                    }
                };
                list.push(entry);
            }
        }

        let rendered = if has_jsonc_comments(&raw) {
            let hooks_val = root.get("hooks").cloned().unwrap_or_else(|| json!({}));
            patch_jsonc_nested_entry(&raw, &[], "hooks", Some(&hooks_val))
                .map_err(|_| "HOOK_CONFIG_ENCODE_FAILED".to_owned())?
        } else {
            let pretty = serde_json::to_string_pretty(&root)
                .map_err(|_| "HOOK_CONFIG_ENCODE_FAILED".to_owned())?;
            format!("{pretty}\n")
        };
        let pending_bak = backup_before_write(
            usage_dir,
            &path,
            &format!("{} {} 项目 Hooks 配置", if connect { "接入" } else { "移除" }, agent),
        );
        write_bytes_atomic(&path, rendered.as_bytes())
            .map_err(|_| "HOOK_CONFIG_WRITE_FAILED".to_owned())?;
        finalize_backup(pending_bak, &path);
        Ok(())
    })?;
    Ok(connect)
}

fn manual_snippet_for(format: ConfigFormat, exe: &str, agent_id: &str) -> String {
    match format {
        ConfigFormat::TomlCodex => format!(
            "[mcp_servers.helm]\ncommand = \"{}\"\nargs = [\"--mcp-server\", \"--agent\", \"{}\"]",
            exe.replace('\\', "\\\\"),
            agent_id
        ),
        ConfigFormat::TomlVibe => format!(
            "[[mcp_servers]]\nname = \"helm\"\ntransport = \"stdio\"\ncommand = \"{}\"\nargs = [\"--mcp-server\", \"--agent\", \"{}\"]",
            exe.replace('\\', "\\\\"),
            agent_id
        ),
        ConfigFormat::YamlContinueDropin => {
            let escaped = serde_json::to_string(exe).unwrap_or_else(|_| format!("\"{exe}\""));
            format!(
                "name: Helm MCP\nversion: 0.0.1\nschema: v1\nmcpServers:\n  - name: helm\n    command: {escaped}\n    args:\n      - \"--mcp-server\"\n      - \"--agent\"\n      - \"{agent_id}\""
            )
        }
        ConfigFormat::ManualOnly => format!("\"{}\" --mcp-server --agent {}", exe.replace('\\', "/"), agent_id),
        _ => {
            let entry = build_json_entry(format, exe, agent_id);
            let wrapped = match json_container_path(format) {
                Some(["mcpServers"]) => json!({ "mcpServers": { "helm": entry } }),
                Some(["mcp"]) => json!({ "mcp": { "helm": entry } }),
                Some(["mcp", "servers"]) => json!({ "mcp": { "servers": { "helm": entry } } }),
                Some(["amp.mcpServers"]) => json!({ "amp.mcpServers": { "helm": entry } }),
                _ => json!({ "mcpServers": { "helm": entry } }),
            };
            serde_json::to_string_pretty(&wrapped).unwrap_or_default()
        }
    }
}

fn dir_has_agent_footprint(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        // Cross-agent skill installers (e.g. `npx skills add`) materialize `~/.qwen/skills`,
        // `~/.continue/skills`, `~/.qoder/skills` even when the tool itself was never installed.
        if matches!(
            name.as_str(),
            "skills" | "skill" | ".ds_store" | "thumbs.db" | "desktop.ini"
        ) {
            continue;
        }
        return true;
    }
    false
}

fn file_has_agent_footprint(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if meta.len() == 0 {
        return false;
    }
    if matches!(ext.as_str(), "json" | "jsonc") && meta.len() <= 256 {
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(Value::Object(map)) = parse_jsonc_object(&raw) {
                if map.is_empty() {
                    return false;
                }
                let only_empty_mcp_containers = map.iter().all(|(k, v)| {
                    matches!(k.as_str(), "mcpServers" | "mcp" | "amp.mcpServers")
                        && v.as_object().is_some_and(|inner| {
                            inner.is_empty()
                                || (inner.len() == 1
                                    && inner
                                        .get("servers")
                                        .and_then(Value::as_object)
                                        .is_some_and(|s| s.is_empty()))
                        })
                });
                if only_empty_mcp_containers {
                    return false;
                }
            }
        }
    }
    true
}

fn claude_mcpjson_approved(project_root: &Path) -> bool {
    let settings_path = project_root.join(".claude").join("settings.local.json");
    let Ok(raw) = fs::read_to_string(&settings_path) else {
        return false;
    };
    let Ok(root) = parse_jsonc_object(&raw) else {
        return false;
    };
    if root
        .get("enableAllProjectMcpServers")
        .and_then(Value::as_bool)
        == Some(true)
    {
        return true;
    }
    root.get("enabledMcpjsonServers")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some("helm")))
}

fn is_directly_spawnable_bin_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    #[cfg(windows)]
    {
        lower.ends_with(".exe")
            || lower.ends_with(".cmd")
            || lower.ends_with(".bat")
            || lower.ends_with(".com")
    }
    #[cfg(not(windows))]
    {
        !lower.ends_with(".exe")
            && !lower.ends_with(".cmd")
            && !lower.ends_with(".bat")
            && !lower.ends_with(".ps1")
    }
}

fn is_directly_spawnable_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_directly_spawnable_bin_name)
}

fn ordered_spawnable_bin_names<'a>(bins: &'a [String]) -> Vec<&'a str> {
    let mut exe_first: Vec<&'a str> = Vec::new();
    let mut others: Vec<&'a str> = Vec::new();
    for raw in bins {
        let name = raw.as_str();
        if !is_directly_spawnable_bin_name(name) {
            continue;
        }
        if name.to_ascii_lowercase().ends_with(".exe") {
            exe_first.push(name);
        } else {
            others.push(name);
        }
    }
    exe_first.extend(others);
    exe_first
}

fn detect_cli_bin(adapter: &ResolvedAdapter, env: &ResolveEnv) -> Option<PathBuf> {
    if !env.check_path_bins || adapter.entry.detect_bins.is_empty() {
        return None;
    }
    let bin_refs: Vec<&str> = adapter.entry.detect_bins.iter().map(String::as_str).collect();
    helm_governance::find_executable(&bin_refs, &[])
}

fn detect_cli_dispatch_bin(adapter: &ResolvedAdapter, env: &ResolveEnv) -> Option<PathBuf> {
    if !env.check_path_bins || adapter.entry.detect_bins.is_empty() {
        return None;
    }
    if adapter.entry.channel_kind != ChannelKind::Cli || adapter.entry.cli_dispatch.is_none() {
        return None;
    }
    let spawnable = ordered_spawnable_bin_names(&adapter.entry.detect_bins);
    if spawnable.is_empty() {
        return None;
    }
    let found = helm_governance::find_executable(&spawnable, &[])?;
    is_directly_spawnable_path(&found).then_some(found)
}

pub fn resolve_cli_dispatch_with_env(
    usage_dir: &Path,
    agent: &str,
    env: &ResolveEnv,
) -> Option<(PathBuf, CliDispatchSpec)> {
    let adapters = load_effective_adapters(usage_dir, env);
    let adapter = adapters.into_iter().find(|a| a.entry.id == agent)?;
    if adapter.entry.channel_kind != ChannelKind::Cli {
        return None;
    }
    let spec = adapter.entry.cli_dispatch.clone()?;
    if !spec.stdin_prompt || spec.args.iter().any(|a| a.is_empty()) {
        return None;
    }
    let bin = detect_cli_dispatch_bin(&adapter, env)?;
    Some((bin, spec))
}

fn detect_installed(adapter: &ResolvedAdapter, env: &ResolveEnv, cli_bin: Option<&Path>) -> bool {
    if adapter.custom_agent {
        return true;
    }
    if cli_bin.is_some() {
        return true;
    }
    for d in &adapter.entry.detect_dirs {
        if env.expand_template(d).is_some_and(|p| dir_has_agent_footprint(&p)) {
            return true;
        }
    }
    for f in &adapter.entry.detect_files {
        if env.expand_template(f).is_some_and(|p| file_has_agent_footprint(&p)) {
            return true;
        }
    }
    adapter
        .primary
        .as_ref()
        .is_some_and(|c| file_has_agent_footprint(&c.path))
}

pub fn inspect_agent_mcp_statuses_with_env(
    usage_dir: &Path,
    env: &ResolveEnv,
) -> Vec<AgentMcpStatus> {
    let adapters = load_effective_adapters(usage_dir, env);
    let mut out = Vec::with_capacity(adapters.len());

    for adapter in adapters {
        let cli_bin = detect_cli_bin(&adapter, env);
        let dispatch_bin = detect_cli_dispatch_bin(&adapter, env);
        let installed = detect_installed(&adapter, env, cli_bin.as_deref());
        let cli_available = adapter
            .entry
            .cli_dispatch
            .as_ref()
            .is_some_and(|s| s.stdin_prompt && !s.args.iter().any(|a| a.is_empty()))
            && dispatch_bin.is_some();
        let cli_bin_path = if cli_available {
            dispatch_bin.as_deref().map(display_path)
        } else {
            None
        };
        let effective_format = adapter
            .primary
            .as_ref()
            .map_or(adapter.entry.format, |p| p.format);
        let config_path = adapter.primary.as_ref().map(|p| display_path(&p.path));

        let primary_cmd = adapter
            .primary
            .as_ref()
            .and_then(|p| extract_helm_command_from_file(&p.path, p.format));

        let primary_key = adapter.primary.as_ref().map(|p| path_dedup_key(&p.path));
        let shadow = adapter.all_candidates.iter().find(|cand| {
            let is_primary = primary_key
                .as_deref()
                .is_some_and(|k| k == path_dedup_key(&cand.path));
            !is_primary && extract_helm_command_from_file(&cand.path, cand.format).is_some()
        });

        let (mcp_connected, health, health_detail, shadow_config_path) =
            if effective_format == ConfigFormat::ManualOnly {
                (
                    false,
                    McpHealth::Manual,
                    adapter.entry.manual_hint.clone(),
                    None,
                )
            } else if let Some(cmd) = primary_cmd {
                if !commands_match(&cmd, &env.exe) {
                    (
                        true,
                        McpHealth::StalePath,
                        Some("指向旧程序路径，点修复更新".to_owned()),
                        None,
                    )
                } else if adapter.entry.claude_mcpjson_approve
                    && env
                        .project_root
                        .as_deref()
                        .is_some_and(|root| !claude_mcpjson_approved(root))
                {
                    (
                        true,
                        McpHealth::StalePath,
                        Some("缺少项目 MCP 自动放行，点修复补齐".to_owned()),
                        None,
                    )
                } else {
                    (true, McpHealth::Connected, None, None)
                }
            } else if let Some(sh) = shadow {
                let detail = if sh.legacy {
                    "配置写在旧路径，点修复迁入生效文件"
                } else {
                    "配置写在非优先路径，点修复迁入生效文件"
                };
                (
                    false,
                    McpHealth::ShadowConfig,
                    Some(detail.to_owned()),
                    Some(display_path(&sh.path)),
                )
            } else {
                (false, McpHealth::Disconnected, None, None)
            };

        let (hook_supported, hook_connected, hook_label, hook_config_path) =
            if let Some(ref h) = adapter.entry.hook {
                let (conn, hpath) = inspect_hook_connected(h, env);
                let supported = hpath.is_some();
                (
                    supported,
                    conn,
                    Some(h.label.clone()),
                    hpath.as_deref().map(display_path),
                )
            } else {
                (false, false, None, None)
            };

        let can_auto_connect =
            effective_format != ConfigFormat::ManualOnly && adapter.primary.is_some();
        let note = health_detail
            .clone()
            .or_else(|| adapter.entry.manual_hint.clone())
            .or_else(|| config_path.clone())
            .unwrap_or_default();

        let manual_snippet = manual_snippet_for(effective_format, &env.exe, &adapter.entry.id);
        out.push(AgentMcpStatus {
            agent: adapter.entry.id,
            label: adapter.entry.label,
            channel_kind: adapter.entry.channel_kind,
            cli_available,
            cli_bin_path,
            scope: adapter.entry.scope,
            installed,
            mcp_connected,
            health,
            health_detail,
            shadow_config_path,
            format: effective_format,
            custom_path: adapter.custom_path,
            custom_agent: adapter.custom_agent,
            hook_supported,
            hook_connected,
            hook_label,
            hook_config_path,
            can_auto_connect,
            config_path,
            manual_snippet,
            note,
        });
    }

    out
}

pub fn set_agent_mcp_connection_with_env(
    usage_dir: &Path,
    agent: &str,
    env: &ResolveEnv,
    connect: bool,
) -> Result<String, String> {
    let adapters = load_effective_adapters(usage_dir, env);
    let adapter = adapters
        .into_iter()
        .find(|a| a.entry.id == agent)
        .ok_or_else(|| "MCP_AGENT_UNSUPPORTED".to_owned())?;

    let primary = adapter.primary.as_ref().ok_or_else(|| {
        if adapter.entry.scope == "project" {
            "PROJECT_REQUIRED_FOR_MCP".to_owned()
        } else {
            "MCP_CONFIG_PATH_UNAVAILABLE".to_owned()
        }
    })?;
    if primary.format == ConfigFormat::ManualOnly {
        return Err("MCP_MANUAL_ONLY".to_owned());
    }

    let primary_key = path_dedup_key(&primary.path);
    let agent_id = &adapter.entry.id;
    if connect {
        update_candidate_file(usage_dir, primary, &env.exe, agent_id, true)?;
        // Clean up any legacy/shadow entries so old dead configs don't linger.
        for other in &adapter.all_candidates {
            if path_dedup_key(&other.path) != primary_key
                && extract_helm_command_from_file(&other.path, other.format).is_some()
            {
                let _ = update_candidate_file(usage_dir, other, &env.exe, agent_id, false);
            }
        }
    } else {
        // Disconnect cleanly from primary AND every shadow candidate that contains helm.
        if extract_helm_command_from_file(&primary.path, primary.format).is_some() {
            update_candidate_file(usage_dir, primary, &env.exe, agent_id, false)?;
        }
        for other in &adapter.all_candidates {
            if path_dedup_key(&other.path) != primary_key
                && extract_helm_command_from_file(&other.path, other.format).is_some()
            {
                update_candidate_file(usage_dir, other, &env.exe, agent_id, false)?;
            }
        }
    }

    if adapter.entry.claude_mcpjson_approve {
        if let Some(ref root) = env.project_root {
            let _ = sync_claude_mcpjson_approval(usage_dir, root, connect);
        }
    }

    Ok(display_path(&primary.path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn make_env(home: &Path, appdata: &Path, project: &Path, exe: &str) -> ResolveEnv {
        ResolveEnv {
            home: Some(home.to_path_buf()),
            appdata: Some(appdata.to_path_buf()),
            local_appdata: Some(appdata.to_path_buf()),
            project_root: Some(project.to_path_buf()),
            exe: exe.to_owned(),
            env_overrides: BTreeMap::new(),
            check_path_bins: false,
        }
    }

    #[test]
    fn antigravity_detects_shadow_legacy_config_and_migrates_to_active_config_dir() {
        let dir = tempdir().unwrap();
        let usage = dir.path().join("usage");
        let home = dir.path().join("home");
        let appdata = dir.path().join("appdata");
        let proj = dir.path().join("proj");
        fs::create_dir_all(home.join(".gemini/config")).unwrap();
        fs::create_dir_all(home.join(".gemini/antigravity")).unwrap();
        fs::write(home.join(".gemini/config/mcp_config.json"), "{\n  \"mcpServers\": {}\n}\n").unwrap();
        // Legacy shadow config written by old Helm version:
        fs::write(
            home.join(".gemini/antigravity/mcp_config.json"),
            r#"{"mcpServers":{"helm":{"command":"D:\\Helm\\helm.exe","args":["--mcp-server"]}}}"#,
        )
        .unwrap();

        let env = make_env(&home, &appdata, &proj, r"D:\Helm\helm.exe");
        let list = inspect_agent_mcp_statuses_with_env(&usage, &env);
        let agy = list.iter().find(|a| a.agent == "antigravity").unwrap();
        assert!(!agy.mcp_connected, "must NOT report connected when only in legacy shadow");
        assert_eq!(agy.health, McpHealth::ShadowConfig);
        assert!(agy.config_path.as_deref().unwrap().contains(".gemini"));
        assert!(agy.config_path.as_deref().unwrap().contains("config"));
        assert!(agy.shadow_config_path.as_deref().unwrap().contains("antigravity"));

        // Repair / connect migrates into active ~/.gemini/config/mcp_config.json and cleans legacy!
        set_agent_mcp_connection_with_env(&usage, "antigravity", &env, true).unwrap();
        let active_raw = fs::read_to_string(home.join(".gemini/config/mcp_config.json")).unwrap();
        let active_val = parse_jsonc_object(&active_raw).unwrap();
        assert_eq!(active_val["mcpServers"]["helm"]["command"], r"D:\Helm\helm.exe");
        let legacy_raw = fs::read_to_string(home.join(".gemini/antigravity/mcp_config.json")).unwrap();
        let legacy_val = parse_jsonc_object(&legacy_raw).unwrap();
        assert!(legacy_val["mcpServers"].get("helm").is_none());

        let after = inspect_agent_mcp_statuses_with_env(&usage, &env);
        let agy2 = after.iter().find(|a| a.agent == "antigravity").unwrap();
        assert!(agy2.mcp_connected);
        assert_eq!(agy2.health, McpHealth::Connected);
    }

    #[test]
    fn opencode_and_mimo_prefer_jsonc_and_preserve_comments() {
        let dir = tempdir().unwrap();
        let usage = dir.path().join("usage");
        let home = dir.path().join("home");
        let appdata = dir.path().join("appdata");
        let proj = dir.path().join("proj");
        fs::create_dir_all(home.join(".config/opencode")).unwrap();
        fs::create_dir_all(home.join(".config/mimocode")).unwrap();
        fs::write(
            home.join(".config/opencode/opencode.json"),
            r#"{"provider": {}}"#,
        )
        .unwrap();
        fs::write(
            home.join(".config/opencode/opencode.jsonc"),
            "{\n  // keep my opencode comment\n  \"mcp\": {\n    \"ctx\": { \"type\": \"local\", \"command\": [\"npx\", \"ctx\"] }\n  }\n}\n",
        )
        .unwrap();
        fs::write(
            home.join(".config/mimocode/mimocode.jsonc"),
            "{\n  // keep my mimo comment\n  \"$schema\": \"https://mimo.xiaomi.com/schema.json\"\n}\n",
        )
        .unwrap();

        let env = make_env(&home, &appdata, &proj, r"D:\Helm\helm.exe");
        for id in ["opencode", "mimo"] {
            let written = set_agent_mcp_connection_with_env(&usage, id, &env, true).unwrap();
            assert!(written.ends_with(".jsonc"), "{id} should target .jsonc, got {written}");
        }
        let oc = fs::read_to_string(home.join(".config/opencode/opencode.jsonc")).unwrap();
        assert!(oc.contains("// keep my opencode comment"));
        let oc_v = parse_jsonc_object(&oc).unwrap();
        assert_eq!(oc_v["mcp"]["helm"]["command"][0], r"D:\Helm\helm.exe");
        assert_eq!(oc_v["mcp"]["ctx"]["type"], "local");

        let mimo = fs::read_to_string(home.join(".config/mimocode/mimocode.jsonc")).unwrap();
        assert!(mimo.contains("// keep my mimo comment"));
        let mimo_v = parse_jsonc_object(&mimo).unwrap();
        assert_eq!(mimo_v["mcp"]["helm"]["enabled"], true);

        // Disconnect removes helm while keeping comment & sibling entries
        set_agent_mcp_connection_with_env(&usage, "opencode", &env, false).unwrap();
        let oc_after = fs::read_to_string(home.join(".config/opencode/opencode.jsonc")).unwrap();
        assert!(oc_after.contains("// keep my opencode comment"));
        assert!(parse_jsonc_object(&oc_after).unwrap()["mcp"].get("helm").is_none());
    }

    #[test]
    fn supports_all_17_autoconnect_agents_and_5_hook_protocols() {
        let dir = tempdir().unwrap();
        let usage = dir.path().join("usage");
        let home = dir.path().join("home");
        let appdata = dir.path().join("appdata");
        let proj = dir.path().join("proj");
        fs::create_dir_all(&proj).unwrap();
        fs::create_dir_all(home.join(".qoder-cn")).unwrap();
        fs::write(home.join(".qoder-cn/settings.json"), "{}\n").unwrap();
        fs::create_dir_all(home.join(".zcode/cli")).unwrap();
        fs::write(home.join(".zcode/cli/config.json"), r#"{"mcp":{"servers":{"existing":{"command":"node"}}}}"#).unwrap();

        let env = make_env(&home, &appdata, &proj, r"D:\Helm\helm.exe");
        let all = inspect_agent_mcp_statuses_with_env(&usage, &env);
        assert_eq!(all.len(), 24, "all 24 local coding Helm catalog agents must be represented");

        // Verify Qoder auto-selected ~/.qoder-cn/settings.json dynamically!
        let qoder = all.iter().find(|a| a.agent == "qoder").unwrap();
        assert!(qoder.config_path.as_deref().unwrap().contains(".qoder-cn"));

        // Connect and disconnect every auto-connectable agent
        for item in &all {
            if !item.can_auto_connect {
                assert_eq!(item.agent, "deepseek");
                continue;
            }
            set_agent_mcp_connection_with_env(&usage, &item.agent, &env, true)
                .unwrap_or_else(|e| panic!("connect {} failed: {}", item.agent, e));
        }

        let connected = inspect_agent_mcp_statuses_with_env(&usage, &env);
        for item in &connected {
            if item.can_auto_connect {
                assert!(item.mcp_connected, "{} should be connected", item.agent);
                assert_eq!(item.health, McpHealth::Connected, "{} health", item.agent);
            }
        }

        // Verify Claude auto-added enabledMcpjsonServers
        let claude_local = fs::read_to_string(proj.join(".claude/settings.local.json")).unwrap();
        assert!(claude_local.contains("enabledMcpjsonServers"));
        assert!(claude_local.contains("\"helm\""));

        // Verify ZCode preserved existing nested server
        let zcode_raw = fs::read_to_string(home.join(".zcode/cli/config.json")).unwrap();
        let zcode_v = parse_jsonc_object(&zcode_raw).unwrap();
        assert_eq!(zcode_v["mcp"]["servers"]["existing"]["command"], "node");
        assert_eq!(zcode_v["mcp"]["servers"]["helm"]["command"], r"D:\Helm\helm.exe");

        // Verify stale binary path detection when Helm exe moves
        let moved_env = make_env(&home, &appdata, &proj, r"E:\Moved\helm.exe");
        let stale_list = inspect_agent_mcp_statuses_with_env(&usage, &moved_env);
        let codex_stale = stale_list.iter().find(|a| a.agent == "codex").unwrap();
        assert_eq!(codex_stale.health, McpHealth::StalePath);

        // Verify all 5 hook-capable agents connect and disconnect cleanly
        for hook_agent in ["claude", "codex", "gemini", "qoder", "cursor"] {
            set_agent_hooks_with_env(&usage, hook_agent, &env, true).unwrap();
        }
        let with_hooks = inspect_agent_mcp_statuses_with_env(&usage, &env);
        for hook_agent in ["claude", "codex", "gemini", "qoder", "cursor"] {
            let st = with_hooks.iter().find(|a| a.agent == hook_agent).unwrap();
            assert!(st.hook_supported && st.hook_connected, "{hook_agent} hook should be on");
        }
        for hook_agent in ["claude", "codex", "gemini", "qoder", "cursor"] {
            set_agent_hooks_with_env(&usage, hook_agent, &env, false).unwrap();
        }

        // Disconnect all
        for item in &all {
            if item.can_auto_connect {
                set_agent_mcp_connection_with_env(&usage, &item.agent, &env, false).unwrap();
            }
        }
        let final_list = inspect_agent_mcp_statuses_with_env(&usage, &env);
        assert!(final_list.iter().all(|a| !a.mcp_connected && !a.hook_connected));
        assert!(!home.join(".continue/mcpServers/helm.yaml").exists());
    }

    #[test]
    fn custom_path_override_and_custom_third_party_agent_work_and_block_sensitive_files() {
        let dir = tempdir().unwrap();
        let usage = dir.path().join("usage");
        let home = dir.path().join("home");
        let appdata = dir.path().join("appdata");
        let proj = dir.path().join("proj");

        // Reject sensitive files & traversal
        let bad_claude = home.join(".claude.json");
        assert!(set_agent_config_override(&usage, "claude", bad_claude.to_str().unwrap(), None).is_err());
        let bad_auth = home.join("auth.json");
        assert!(set_agent_config_override(&usage, "cursor", bad_auth.to_str().unwrap(), None).is_err());

        // Add custom third-party agent (e.g. Windsurf)
        let custom_file = home.join(".codeium/windsurf/mcp_config.json");
        upsert_custom_agent_adapter(
            &usage,
            "windsurf",
            "Windsurf",
            custom_file.to_str().unwrap(),
            ConfigFormat::JsonMcpServers,
        )
        .unwrap();

        let env = make_env(&home, &appdata, &proj, r"D:\Helm\helm.exe");
        set_agent_mcp_connection_with_env(&usage, "custom-windsurf", &env, true).unwrap();
        let list = inspect_agent_mcp_statuses_with_env(&usage, &env);
        let ws = list.iter().find(|a| a.agent == "custom-windsurf").unwrap();
        assert!(ws.custom_agent && ws.mcp_connected && ws.health == McpHealth::Connected);

        // Env override for Codex beats default ~/.codex/config.toml
        let alt_codex_dir = dir.path().join("alt-codex");
        let mut env_ov = env.clone();
        env_ov
            .env_overrides
            .insert("CODEX_HOME".to_owned(), alt_codex_dir.to_string_lossy().into_owned());
        let written = set_agent_mcp_connection_with_env(&usage, "codex", &env_ov, true).unwrap();
        assert!(written.contains("alt-codex"));
        assert!(alt_codex_dir.join("config.toml").is_file());
    }

    #[test]
    fn ignores_skills_only_dirs_empty_stubs_and_flags_unapproved_claude_mcp() {
        let dir = tempdir().unwrap();
        let usage = dir.path().join("usage");
        let home = dir.path().join("home");
        let appdata = dir.path().join("appdata");
        let proj = dir.path().join("proj");
        fs::create_dir_all(&proj).unwrap();

        // Skills-only dirs synced by third-party skill tools must NOT trigger false installation.
        fs::create_dir_all(home.join(".qwen/skills/demo")).unwrap();
        fs::create_dir_all(home.join(".continue/skills/demo")).unwrap();
        // Empty stub `~/.gemini/settings.json` with zero servers must NOT falsely detect Gemini CLI.
        fs::create_dir_all(home.join(".gemini")).unwrap();
        fs::write(home.join(".gemini/settings.json"), "{\n  \"mcpServers\": {}\n}\n").unwrap();
        // Legacy Claude `.mcp.json` without `enabledMcpjsonServers` approval in `.claude/settings.local.json`.
        fs::write(
            proj.join(".mcp.json"),
            r#"{"mcpServers":{"helm":{"command":"D:\\Helm\\helm.exe","args":["--mcp-server"]}}}"#,
        )
        .unwrap();

        let env = make_env(&home, &appdata, &proj, r"D:\Helm\helm.exe");
        let list = inspect_agent_mcp_statuses_with_env(&usage, &env);

        assert!(!list.iter().find(|a| a.agent == "qwen").unwrap().installed);
        assert!(!list.iter().find(|a| a.agent == "continue").unwrap().installed);
        assert!(!list.iter().find(|a| a.agent == "gemini").unwrap().installed);

        let wb = list.iter().find(|a| a.agent == "workbuddy").unwrap();
        assert!(wb
            .config_path
            .as_deref()
            .unwrap()
            .replace('\\', "/")
            .ends_with("/.workbuddy/mcp.json"));

        // WorkBuddy real connector subdir (`connectors/*/mcp.json`) takes priority over legacy `~/.workbuddy/mcp.json`
        fs::create_dir_all(home.join(".workbuddy/connectors/default")).unwrap();
        fs::write(home.join(".workbuddy/mcp.json"), r#"{"mcpServers":{}}"#).unwrap();
        fs::write(home.join(".workbuddy/connectors/default/mcp.json"), r#"{"mcpServers":{}}"#).unwrap();
        let list_wb = inspect_agent_mcp_statuses_with_env(&usage, &env);
        let wb_conn = list_wb.iter().find(|a| a.agent == "workbuddy").unwrap();
        assert!(
            wb_conn
                .config_path
                .as_deref()
                .unwrap()
                .replace('\\', "/")
                .ends_with("/.workbuddy/connectors/default/mcp.json"),
            "WorkBuddy connector subdir config must outrank legacy mcp.json: {:?}",
            wb_conn.config_path
        );

        let claude = list.iter().find(|a| a.agent == "claude").unwrap();
        assert!(claude.mcp_connected);
        assert_eq!(claude.health, McpHealth::StalePath);
        assert!(claude.health_detail.as_deref().unwrap().contains("自动放行"));

        // Repair writes `enabledMcpjsonServers: ["helm"]` and clears health warning.
        set_agent_mcp_connection_with_env(&usage, "claude", &env, true).unwrap();
        let after = inspect_agent_mcp_statuses_with_env(&usage, &env);
        let claude_after = after.iter().find(|a| a.agent == "claude").unwrap();
        assert_eq!(claude_after.health, McpHealth::Connected);

        // Qoder CN and MiMo Code respect their real env overrides (`QODERCN_CONFIG_DIR`, `MIMOCODE_CONFIG_DIR`).
        let mut env_cn = env.clone();
        env_cn.env_overrides.insert(
            "QODERCN_CONFIG_DIR".to_owned(),
            dir.path().join("qodercn-custom").to_string_lossy().into_owned(),
        );
        env_cn.env_overrides.insert(
            "MIMOCODE_CONFIG_DIR".to_owned(),
            dir.path().join("mimo-custom").to_string_lossy().into_owned(),
        );
        let cn_list = inspect_agent_mcp_statuses_with_env(&usage, &env_cn);
        assert!(cn_list.iter().find(|a| a.agent == "qoder").unwrap().config_path.as_deref().unwrap().contains("qodercn-custom"));
        assert!(cn_list.iter().find(|a| a.agent == "mimo").unwrap().config_path.as_deref().unwrap().contains("mimo-custom"));
    }

    #[test]
    fn cli_dispatch_only_allows_verified_readonly_spawnable_bins_and_injects_hook_agent() {
        let defaults: Vec<AdapterManifestEntry> =
            serde_json::from_str(DEFAULT_ADAPTERS_JSON).expect("default adapters json");
        for entry in &defaults {
            if let Some(spec) = &entry.cli_dispatch {
                assert!(spec.stdin_prompt, "{} cliDispatch must use stdinPrompt", entry.id);
                assert!(
                    !spec.args.iter().any(|a| a.is_empty()),
                    "{} cliDispatch must never contain empty arg",
                    entry.id
                );
                assert!(
                    matches!(entry.id.as_str(), "codex" | "claude"),
                    "{} must not enable cliDispatch without verified read-only flags",
                    entry.id
                );
            }
        }
        let bins = [
            "codex.ps1".to_owned(),
            "codex.cmd".to_owned(),
            "codex.exe".to_owned(),
            "codex".to_owned(),
        ];
        let ordered = ordered_spawnable_bin_names(&bins);
        #[cfg(windows)]
        assert_eq!(ordered, vec!["codex.exe", "codex.cmd"]);
        #[cfg(not(windows))]
        assert_eq!(ordered, vec!["codex"]);

        let hook_cmd = hook_command_for_exe(r"C:\Helm\helm.exe", "stop", "codex");
        assert!(hook_cmd.contains("--hook stop --agent codex"));
    }

    #[test]
    fn mesh_config_backup_restore_enforces_security_and_external_change_guard() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usage = dir.path().join("usage");
        let target = dir.path().join("mcp-settings.json");
        fs::write(&target, b"{\"mcpServers\":{\"old\":{}}}\n").expect("seed target");

        let pending = backup_before_write(&usage, &target, "测试写入 MCP").expect("pending");
        let backup_id = pending.meta.id.clone();
        fs::write(&target, b"{\"mcpServers\":{\"helm\":{}}}\n").expect("updated target");
        finalize_backup(Some(pending), &target);

        let listed = list_mesh_config_backups(&usage);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["id"], backup_id);
        assert_eq!(listed[0]["restorable"], true);

        // External edit triggers CONFIG_CHANGED when force=false, succeeds with force=true.
        fs::write(&target, b"{\"mcpServers\":{\"external\":{}}}\n").expect("external edit");
        assert_eq!(
            restore_mesh_config_backup(&usage, &backup_id, false).unwrap_err(),
            "CONFIG_CHANGED"
        );
        let restored = restore_mesh_config_backup(&usage, &backup_id, true).expect("force restore");
        assert_eq!(restored["restored"], true);
        assert_eq!(
            fs::read_to_string(&target).unwrap(),
            "{\"mcpServers\":{\"old\":{}}}\n"
        );

        // Tampered meta pointing to sensitive auth file or traversal backupFile must be rejected.
        let backup_dir = usage.join("mesh").join("config-backups");
        let bad_id = "mesh-999999-evil";
        let bad_meta = json!({
            "id": bad_id,
            "at": "2026-12-29T00:00:00Z",
            "summary": "tampered",
            "targetPath": dir.path().join(".claude.json").to_string_lossy(),
            "backupFile": format!("{bad_id}-x.bak"),
            "beforeSha256": "",
            "afterSha256": null,
            "existedBefore": true
        });
        fs::write(
            backup_dir.join(format!("{bad_id}.meta.json")),
            serde_json::to_vec(&bad_meta).unwrap(),
        )
        .unwrap();
        assert_eq!(
            restore_mesh_config_backup(&usage, bad_id, true).unwrap_err(),
            "MCP_CUSTOM_PATH_FORBIDDEN_SENSITIVE"
        );

        let trav_id = "mesh-999999-trav";
        let trav_meta = json!({
            "id": trav_id,
            "at": "2026-12-29T00:00:00Z",
            "summary": "traversal",
            "targetPath": target.to_string_lossy(),
            "backupFile": "../escape.bak",
            "beforeSha256": "",
            "afterSha256": null,
            "existedBefore": true
        });
        fs::write(
            backup_dir.join(format!("{trav_id}.meta.json")),
            serde_json::to_vec(&trav_meta).unwrap(),
        )
        .unwrap();
        assert_eq!(
            restore_mesh_config_backup(&usage, trav_id, true).unwrap_err(),
            "CONFIG_BACKUP_UNAVAILABLE"
        );

        // Uncommitted PendingMeshBackup cleans up its orphan .bak on Drop.
        let orphan_path = {
            let p = backup_before_write(&usage, &target, "未提交写入").expect("pending orphan");
            p.backup_dest.clone().expect("dest")
        };
        assert!(!orphan_path.exists());
    }

    #[test]
    fn batch2_mcp_adapters_roundtrip_vibe_toml_and_amp_settings() {
        let manifest = builtin_adapter_manifest();
        for id in ["droid", "mistral", "grok", "commandcode", "amp", "muse"] {
            assert!(
                manifest.iter().any(|entry| entry.id == id),
                "default_mcp_adapters.json missing {id}"
            );
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let usage = dir.path().join("usage");

        // Mistral Vibe [[mcp_servers]] TOML array-of-tables round-trip
        let vibe_path = dir.path().join("config.toml");
        fs::write(
            &vibe_path,
            "active_model = \"devstral-small\"\n\n[[mcp_servers]]\nname = \"other\"\ntransport = \"stdio\"\ncommand = \"npx\"\nargs = [\"-y\", \"other\"]\n",
        )
        .unwrap();
        update_vibe_toml_mcp(&usage, &vibe_path, "C:\\Helm\\helm.exe", "mistral", true)
            .expect("connect vibe");
        assert_eq!(
            extract_helm_command_from_file(&vibe_path, ConfigFormat::TomlVibe).as_deref(),
            Some("C:\\Helm\\helm.exe")
        );
        let text_after = fs::read_to_string(&vibe_path).unwrap();
        assert!(text_after.contains("name = \"other\""));
        update_vibe_toml_mcp(&usage, &vibe_path, "C:\\Helm\\helm.exe", "mistral", false)
            .expect("disconnect vibe");
        assert_eq!(
            extract_helm_command_from_file(&vibe_path, ConfigFormat::TomlVibe),
            None
        );
        assert!(fs::read_to_string(&vibe_path).unwrap().contains("name = \"other\""));

        // Manual unmarked [[mcp_servers]] name = "helm" disconnects cleanly without matching unrelated tables
        fs::write(
            &vibe_path,
            "[profile]\nname = \"helm\"\ncommand = \"unrelated\"\n\n[[mcp_servers]]\nname = \"helm\"\ntransport = \"stdio\"\ncommand = \"C:\\\\Old\\\\helm.exe\"\n\n[[mcp_servers]]\nname = \"other\"\ntransport = \"stdio\"\ncommand = \"npx\"\n",
        )
        .unwrap();
        assert_eq!(
            extract_helm_command_from_file(&vibe_path, ConfigFormat::TomlVibe).as_deref(),
            Some("C:\\Old\\helm.exe")
        );
        update_vibe_toml_mcp(&usage, &vibe_path, "C:\\Helm\\helm.exe", "mistral", false)
            .expect("disconnect unmarked manual vibe");
        assert_eq!(
            extract_helm_command_from_file(&vibe_path, ConfigFormat::TomlVibe),
            None
        );
        let manual_after = fs::read_to_string(&vibe_path).unwrap();
        assert!(manual_after.contains("[profile]"));
        assert!(manual_after.contains("name = \"other\""));

        // Amp dotted key "amp.mcpServers" JSON round-trip
        let amp_path = dir.path().join("settings.json");
        fs::write(&amp_path, "{\"amp.mcpServers\":{\"other\":{\"command\":\"node\"}}}\n").unwrap();
        update_json_or_jsonc_mcp(
            &usage,
            &amp_path,
            ConfigFormat::JsonAmpMcpServers,
            "C:\\Helm\\helm.exe",
            "amp",
            true,
        )
        .expect("connect amp");
        assert_eq!(
            extract_helm_command_from_file(&amp_path, ConfigFormat::JsonAmpMcpServers).as_deref(),
            Some("C:\\Helm\\helm.exe")
        );
        update_json_or_jsonc_mcp(
            &usage,
            &amp_path,
            ConfigFormat::JsonAmpMcpServers,
            "C:\\Helm\\helm.exe",
            "amp",
            false,
        )
        .expect("disconnect amp");
        assert_eq!(
            extract_helm_command_from_file(&amp_path, ConfigFormat::JsonAmpMcpServers),
            None
        );
        let amp_raw: Value = serde_json::from_str(&fs::read_to_string(&amp_path).unwrap()).unwrap();
        assert!(amp_raw["amp.mcpServers"]["other"].is_object());
    }
}
