use crate::{
    codex_resources,
    provider_catalog::routes,
    resource_contract::{instant, project_resources},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fmt, fs, io,
    path::{Path, PathBuf},
};

const STORAGE_LIMIT: usize = 32 * 1024 * 1024;
const ACCOUNT_LIMIT: usize = 64;
const ROLLING_BACKUPS: usize = 3;
pub(crate) const SECRET_LIMIT: usize = 65_536;

fn backup_path(file: &Path, generation: usize) -> PathBuf {
    let stem = file
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("quota-accounts");
    let ext = file
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("json");
    file.with_file_name(format!("{stem}.bak.{generation}.{ext}"))
}

fn write_bytes_synced(file: &Path, bytes: &[u8]) -> io::Result<()> {
    usage_engine::fs_safe::write_bytes_atomic(file, bytes)
}

fn purge_rolling_backups(file: &Path) {
    for gen in 1..=ROLLING_BACKUPS {
        let _ = fs::remove_file(backup_path(file, gen));
    }
}

/// Preserves up to `ROLLING_BACKUPS` prior valid sealed copies of `quota-accounts.json`
/// before overwriting it so a sudden crash or disk corruption never loses saved credentials.
fn rotate_valid_backup(file: &Path) {
    let Ok(Some(existing)) = read_bounded(file, STORAGE_LIMIT) else {
        return;
    };
    if decode_cache(&existing).is_err() {
        return;
    }
    for gen in (1..ROLLING_BACKUPS).rev() {
        let src = backup_path(file, gen);
        let dst = backup_path(file, gen + 1);
        if let Ok(Some(prev)) = read_bounded(&src, STORAGE_LIMIT) {
            let _ = write_bytes_synced(&dst, &prev);
        }
    }
    let _ = write_bytes_synced(&backup_path(file, 1), &existing);
}

fn try_restore_from_backup(file: &Path) -> Option<(Cache, Vec<u8>, String)> {
    for gen in 1..=ROLLING_BACKUPS {
        let candidate = backup_path(file, gen);
        let Ok(Some(bytes)) = read_bounded(&candidate, STORAGE_LIMIT) else {
            continue;
        };
        if let Ok(cache) = decode_cache(&bytes) {
            let name = candidate
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("quota-accounts.bak.1.json")
                .to_owned();
            return Some((cache, bytes, name));
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheError {
    Invalid,
    Storage,
    Profile,
    Full,
}

impl fmt::Display for CacheError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Invalid => "PROVIDER_CACHE_INVALID",
            Self::Storage => "PROVIDER_STORAGE_FAILED",
            Self::Profile => "LEGACY_PROFILE_REJECTED",
            Self::Full => "PROVIDER_ACTION_INVALID",
        })
    }
}
impl std::error::Error for CacheError {}

mod sealed_bytes {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde::{de, Deserializer, Serializer};
    use std::fmt;

    pub fn serialize<S>(value: &Option<Vec<u8>>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match value {
            Some(bytes) => serializer.serialize_str(&STANDARD.encode(bytes)),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<Vec<u8>>, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct Visitor;
        impl<'de> de::Visitor<'de> for Visitor {
            type Value = Option<Vec<u8>>;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("null, a base64 string, or a byte array")
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_some<D2: Deserializer<'de>>(
                self,
                deserializer: D2,
            ) -> Result<Self::Value, D2::Error> {
                deserializer.deserialize_any(self)
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                STANDARD
                    .decode(value)
                    .map(Some)
                    .map_err(|_| E::custom("invalid base64 sealed credential"))
            }
            fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut bytes = Vec::new();
                while let Some(byte) = seq.next_element::<u8>()? {
                    if bytes.len() > super::SECRET_LIMIT {
                        return Err(de::Error::custom("sealed credential exceeds limit"));
                    }
                    bytes.push(byte);
                }
                Ok(Some(bytes))
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StoredAccount {
    pub id: String,
    pub adapter: Option<String>,
    pub provider: String,
    pub alias: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_name: Option<String>,
    pub plan: Option<String>,
    pub quota: Option<Value>,
    pub last_attempt: Option<String>,
    pub error_code: Option<String>,
    pub next_refresh_at: Option<String>,
    #[serde(default, with = "sealed_bytes")]
    pub sealed_credential: Option<Vec<u8>>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Cache {
    schema_version: String,
    accounts: Vec<StoredAccount>,
    experimental_enabled: bool,
}

pub struct AccountCache {
    file: PathBuf,
    pub accounts: Vec<StoredAccount>,
    pub experimental_enabled: bool,
    pub recovered: Option<Value>,
    writable: bool,
}

impl AccountCache {
    pub fn open(root: &Path) -> Self {
        let file = root.join("quota-accounts.json");
        let mut result = Self {
            file,
            accounts: Vec::new(),
            recovered: None,
            experimental_enabled: false,
            writable: true,
        };
        match read_bounded(&result.file, STORAGE_LIMIT) {
            Ok(None) => {}
            Ok(Some(bytes)) => match decode_cache(&bytes) {
                Ok(cache) => {
                    result.accounts = cache.accounts;
                    result.experimental_enabled = cache.experimental_enabled;
                }
                Err(_) => {
                    let target = root.join("quarantine");
                    let recovery = tempfile::Builder::new()
                        .prefix("quota-cache-")
                        .tempdir_in(&target)
                        .or_else(|error| {
                            if error.kind() != io::ErrorKind::NotFound {
                                return Err(error);
                            }
                            fs::create_dir_all(&target)?;
                            tempfile::Builder::new()
                                .prefix("quota-cache-")
                                .tempdir_in(&target)
                        })
                        .and_then(|directory| {
                            fs::rename(&result.file, directory.path().join("quota-accounts.json"))?;
                            Ok(directory.keep())
                        });
                    result.writable = recovery.is_ok();
                    let quarantined = recovery.ok().and_then(|directory| {
                        Some(format!(
                            "quarantine/{}/quota-accounts.json",
                            directory.file_name()?.to_str()?
                        ))
                    });
                    let mut restore_write_failed = false;
                    let restored_from = if result.writable {
                        if let Some((cache, bytes, backup_name)) = try_restore_from_backup(&result.file) {
                            result.accounts = cache.accounts;
                            result.experimental_enabled = cache.experimental_enabled;
                            if write_bytes_synced(&result.file, &bytes).is_ok() {
                                Some(backup_name)
                            } else {
                                restore_write_failed = true;
                                result.writable = false;
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    result.recovered = Some(json!({"file":"quota-accounts.json",
                        "quarantined":quarantined,
                        "restoredFrom":restored_from,
                        "code": if restore_write_failed {
                            "QUOTA_CACHE_RESTORE_WRITE_FAILED"
                        } else if !result.writable {
                            "QUARANTINE_FAILED"
                        } else if restored_from.is_some() {
                            "QUOTA_CACHE_RESTORED_FROM_BACKUP"
                        } else {
                            "QUOTA_CACHE_INVALID"
                        }}));
                }
            },
            Err(_) => {
                result.writable = false;
                result.recovered = Some(
                    json!({"file":"quota-accounts.json","quarantined":null,"code":"QUARANTINE_FAILED"}),
                );
            }
        }
        result
    }

    pub(crate) fn passive_adapter(root: &Path, id: &str) -> io::Result<String> {
        let bytes = read_bounded(&root.join("quota-accounts.json"), STORAGE_LIMIT)?
            .ok_or(io::ErrorKind::NotFound)?;
        decode_cache(&bytes)
            .map_err(io::Error::other)?
            .accounts
            .into_iter()
            .find(|row| row.id == id)
            .and_then(|row| row.adapter)
            .filter(|adapter| {
                matches!(
                    adapter.as_str(),
                    "claude-statusline" | "antigravity-statusline"
                )
            })
            .ok_or_else(|| io::ErrorKind::InvalidInput.into())
    }

    pub fn file(&self) -> &Path {
        &self.file
    }

    pub fn writable(&self) -> bool {
        self.writable
    }

    pub fn save(
        &self,
        accounts: &[StoredAccount],
        experimental_enabled: bool,
    ) -> Result<(), CacheError> {
        Self::save_to_file(&self.file, self.writable, accounts, experimental_enabled)
    }

    /// Persist after explicit account removal without preserving the removed credential in rolling backups.
    pub fn save_and_purge_backups(
        &self,
        accounts: &[StoredAccount],
        experimental_enabled: bool,
    ) -> Result<(), CacheError> {
        Self::save_to_file_with_rotation(
            &self.file,
            self.writable,
            accounts,
            experimental_enabled,
            false,
        )?;
        purge_rolling_backups(&self.file);
        Ok(())
    }

    pub fn save_to_file(
        file: &Path,
        writable: bool,
        accounts: &[StoredAccount],
        experimental_enabled: bool,
    ) -> Result<(), CacheError> {
        Self::save_to_file_with_rotation(file, writable, accounts, experimental_enabled, true)
    }

    fn save_to_file_with_rotation(
        file: &Path,
        writable: bool,
        accounts: &[StoredAccount],
        experimental_enabled: bool,
        rotate: bool,
    ) -> Result<(), CacheError> {
        if !writable {
            return Err(CacheError::Invalid);
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Output<'a> {
            schema_version: &'static str,
            accounts: &'a [StoredAccount],
            experimental_enabled: bool,
        }
        let bytes = serde_json::to_vec(&Output {
            schema_version: "QuotaAccountsV1",
            accounts,
            experimental_enabled,
        })
        .map_err(|_| CacheError::Storage)?;
        if bytes.len() > STORAGE_LIMIT {
            return Err(CacheError::Storage);
        }
        if rotate {
            rotate_valid_backup(file);
        }
        write_bytes_synced(file, &bytes).map_err(|_| CacheError::Storage)
    }
}

fn decode_cache(bytes: &[u8]) -> Result<Cache, CacheError> {
    let mut cache: Cache = serde_json::from_slice(bytes).map_err(|_| CacheError::Invalid)?;
    if cache.schema_version != "QuotaAccountsV1" {
        return Err(CacheError::Invalid);
    }
    // Seamless migration: GLM Coding Plan routes moved from provider "zcode" to standalone "glm".
    for account in &mut cache.accounts {
        if matches!(account.adapter.as_deref(), Some("zai-cn" | "zai-global"))
            && account.provider == "zcode"
        {
            account.provider = "glm".to_owned();
            if let Some(quota) = account.quota.as_mut().and_then(Value::as_object_mut) {
                if quota.get("provider").and_then(Value::as_str) == Some("zcode") {
                    quota.insert("provider".to_owned(), json!("glm"));
                }
            }
        }
    }
    check_accounts(&cache.accounts)?;
    for account in &mut cache.accounts {
        if let Some(quota) = &account.quota {
            account.quota = Some(
                project_resources(quota)
                    .filter(|quota| quota["provider"] == account.provider)
                    .ok_or(CacheError::Invalid)?,
            );
        }
        account.error_code = account.error_code.take().filter(|code| safe_code(code));
        account.account_name = account
            .account_name
            .take()
            .and_then(|name| crate::account_identity::sanitize_account_name(&name));
    }
    Ok(cache)
}

pub(crate) fn check_accounts(accounts: &[StoredAccount]) -> Result<(), CacheError> {
    let codex = accounts
        .iter()
        .filter(|account| account.adapter.is_none())
        .count();
    if codex > ACCOUNT_LIMIT || accounts.len().saturating_sub(codex) > ACCOUNT_LIMIT {
        return Err(CacheError::Full);
    }
    let routes = routes().map_err(|_| CacheError::Invalid)?;
    let mut ids = HashSet::new();
    for account in accounts {
        let route_valid = match &account.adapter {
            Some(adapter) => routes.get(adapter).is_some_and(|route| {
                route["provider"] == account.provider
                    && (route["kind"] != "passive" || account.sealed_credential.is_none())
            }),
            None => account.provider == "codex" && account.sealed_credential.is_none(),
        };
        if !valid_id(&account.id)
            || !ids.insert(&account.id)
            || !route_valid
            || !valid_alias(
                &account.alias,
                if account.adapter.is_some() { 48 } else { 160 },
            )
            || account
                .sealed_credential
                .as_ref()
                .is_some_and(|blob| blob.is_empty() || blob.len() > SECRET_LIMIT)
        {
            return Err(CacheError::Invalid);
        }
    }
    Ok(())
}

pub(crate) fn valid_id(id: &str) -> bool {
    id.len() == 36
        && id
            .bytes()
            .all(|value| value.is_ascii_digit() || (b'a'..=b'f').contains(&value) || value == b'-')
}

pub(crate) fn valid_alias(alias: &str, length: usize) -> bool {
    alias.encode_utf16().count() <= length && !alias.bytes().any(|byte| byte < 0x20)
}

pub(crate) fn safe_code(code: &str) -> bool {
    code.len() <= 64
        && (code.starts_with("PROVIDER_")
            || code.starts_with("CODEX_")
            || matches!(
                code,
                "RATE_LIMITED" | "CANCELED" | "LOGIN_REQUIRED" | "SYSTEM_CREDENTIAL_STORE_REQUIRED"
            ))
        && code
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

/// The caller supplies an explicitly selected app-owned Electron directory.
pub fn legacy_accounts(root: &Path) -> Result<Vec<StoredAccount>, CacheError> {
    if !root.is_absolute() || !root.is_dir() {
        return Err(CacheError::Profile);
    }
    #[cfg(windows)]
    if !matches!(root.components().next(), Some(std::path::Component::Prefix(prefix))
        if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    {
        return Err(CacheError::Profile);
    }
    let codex = read_legacy_json(&root.join("quota-cache.json"), 16 * 1024 * 1024)?;
    let providers = read_legacy_json(
        &root.join("provider-quotas/connections.json"),
        4 * 1024 * 1024,
    )?;
    if codex.is_none() && providers.is_none() {
        return Err(CacheError::Profile);
    }
    let mut accounts = Vec::new();
    if let Some(value) = codex {
        if value.get("schemaVersion").is_some() && value["schemaVersion"] != "QuotaCacheV2" {
            return Err(CacheError::Invalid);
        }
        let rows = value["accounts"]
            .as_array()
            .filter(|rows| rows.len() <= ACCOUNT_LIMIT)
            .ok_or(CacheError::Invalid)?;
        for row in rows {
            let Some(id) = row["id"].as_str().filter(|id| valid_id(id)) else {
                continue;
            };
            if row["provider"] != "codex" {
                continue;
            }
            let saved = row
                .get("resourceQuota")
                .filter(|quota| !quota.is_null())
                .unwrap_or(&row["quota"]);
            let quota = (!saved.is_null())
                .then(|| {
                    codex_resources::restore_quota(saved, &row["plan"]).ok_or(CacheError::Invalid)
                })
                .transpose()?;
            accounts.push(StoredAccount {
                id: id.to_owned(),
                adapter: None,
                provider: "codex".to_owned(),
                alias: row["alias"]
                    .as_str()
                    .filter(|alias| valid_alias(alias, 160))
                    .unwrap_or("Codex 账号")
                    .to_owned(),
                account_name: row
                    .get("accountName")
                    .and_then(crate::account_identity::sanitize_value),
                plan: row["plan"]
                    .as_str()
                    .filter(|plan| plan.encode_utf16().count() <= 160)
                    .map(str::to_owned),
                quota,
                last_attempt: instant(&row["lastAttempt"]),
                error_code: row["errorCode"]
                    .as_str()
                    .filter(|code| safe_code(code))
                    .map(str::to_owned),
                next_refresh_at: instant(&row["nextRefreshAt"]),
                sealed_credential: None,
            });
        }
    }
    if let Some(value) = providers {
        if value["schemaVersion"] != "ProviderQuotaCacheV1" {
            return Err(CacheError::Invalid);
        }
        let rows = value["connections"]
            .as_array()
            .filter(|rows| rows.len() <= ACCOUNT_LIMIT)
            .ok_or(CacheError::Invalid)?;
        let routes = routes().map_err(|_| CacheError::Invalid)?;
        for row in rows {
            let adapter = row["adapter"].as_str().ok_or(CacheError::Invalid)?;
            let provider = routes
                .get(adapter)
                .and_then(|route| route["provider"].as_str())
                .ok_or(CacheError::Invalid)?;
            let quota = match row.get("quota") {
                Some(Value::Null) => None,
                Some(quota) => {
                    let mut migrated = quota.clone();
                    if matches!(adapter, "zai-cn" | "zai-global")
                        && migrated["provider"] == "zcode"
                    {
                        migrated["provider"] = json!(provider);
                    }
                    Some(
                        project_resources(&migrated)
                            .filter(|quota| quota["provider"] == provider)
                            .ok_or(CacheError::Invalid)?,
                    )
                }
                None => return Err(CacheError::Invalid),
            };
            accounts.push(StoredAccount {
                id: row["id"].as_str().ok_or(CacheError::Invalid)?.to_owned(),
                adapter: Some(adapter.to_owned()),
                provider: provider.to_owned(),
                alias: row["alias"].as_str().ok_or(CacheError::Invalid)?.to_owned(),
                account_name: row
                    .get("accountName")
                    .and_then(crate::account_identity::sanitize_value),
                plan: None,
                quota,
                last_attempt: None,
                error_code: None,
                next_refresh_at: None,
                sealed_credential: None,
            });
        }
    }
    check_accounts(&accounts)?;
    Ok(accounts)
}

fn read_legacy_json(file: &Path, limit: usize) -> Result<Option<Value>, CacheError> {
    read_bounded(file, limit)
        .map_err(|_| CacheError::Profile)?
        .map(|bytes| serde_json::from_slice(&bytes).map_err(|_| CacheError::Invalid))
        .transpose()
}

pub(crate) use usage_engine::fs_safe::read_bounded_bytes as read_bounded;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_credential_serializes_as_base64_and_reads_legacy_byte_arrays() {
        let dir = tempfile::tempdir().unwrap();
        let id = "11111111-2222-4333-8444-555555555555";
        let blob = vec![0x01, 0x02, 0x03, 0xfe, 0xff, 0x42];
        let account = StoredAccount {
            id: id.to_owned(),
            adapter: Some("deepseek-api".to_owned()),
            provider: "deepseek".to_owned(),
            alias: "Base64 Test".to_owned(),
            account_name: None,
            plan: None,
            quota: None,
            last_attempt: None,
            error_code: None,
            next_refresh_at: None,
            sealed_credential: Some(blob.clone()),
        };
        let cache = AccountCache::open(dir.path());
        cache.save(std::slice::from_ref(&account), false).unwrap();

        let disk_text = fs::read_to_string(dir.path().join("quota-accounts.json")).unwrap();
        let disk_json: Value = serde_json::from_str(&disk_text).unwrap();
        assert!(
            disk_json["accounts"][0]["sealedCredential"].is_string(),
            "sealedCredential should serialize as compact Base64 string"
        );
        let reopened = AccountCache::open(dir.path());
        assert_eq!(reopened.accounts.len(), 1);
        assert_eq!(reopened.accounts[0].sealed_credential.as_deref(), Some(blob.as_slice()));

        // Now write a legacy JSON numeric byte array format and ensure backward-compatible open.
        let legacy = json!({
            "schemaVersion": "QuotaAccountsV1",
            "experimentalEnabled": false,
            "accounts": [{
                "id": id,
                "adapter": "deepseek-api",
                "provider": "deepseek",
                "alias": "Legacy Array",
                "plan": null,
                "quota": null,
                "lastAttempt": null,
                "errorCode": null,
                "nextRefreshAt": null,
                "sealedCredential": [1, 2, 3, 254, 255, 66]
            }]
        });
        fs::write(
            dir.path().join("quota-accounts.json"),
            serde_json::to_vec(&legacy).unwrap(),
        )
        .unwrap();
        let reopened_legacy = AccountCache::open(dir.path());
        assert_eq!(reopened_legacy.accounts.len(), 1);
        assert_eq!(
            reopened_legacy.accounts[0].sealed_credential.as_deref(),
            Some(blob.as_slice())
        );
    }

    #[test]
    fn legacy_zai_saved_under_zcode_migrates_to_glm() {
        let dir = tempfile::tempdir().expect("tempdir");
        let id = "22222222-3333-4444-8555-666666666666";
        let fetched = "2026-10-23T00:00:00.000Z";
        let mut legacy_quota = crate::provider_adapters::from_provider(
            "zai-cn",
            &json!({"code": 200, "data": {"limits": [{"type": "CREDIT_LIMIT", "percentage": 20}]}}),
            &json!(fetched),
            Default::default(),
        )
        .expect("zai-cn quota");
        legacy_quota["provider"] = json!("zcode");

        let unified = json!({
            "schemaVersion": "QuotaAccountsV1",
            "experimentalEnabled": true,
            "accounts": [{
                "id": id,
                "adapter": "zai-cn",
                "provider": "zcode",
                "alias": "BigModel Legacy",
                "plan": null,
                "quota": legacy_quota,
                "lastAttempt": fetched,
                "errorCode": null,
                "nextRefreshAt": null,
                "sealedCredential": null
            }]
        });
        fs::write(
            dir.path().join("quota-accounts.json"),
            serde_json::to_vec(&unified).unwrap(),
        )
        .unwrap();

        let reopened = AccountCache::open(dir.path());
        assert_eq!(reopened.accounts.len(), 1);
        assert_eq!(reopened.accounts[0].provider, "glm");
        assert_eq!(
            reopened.accounts[0].quota.as_ref().unwrap()["provider"],
            "glm"
        );
    }
}
