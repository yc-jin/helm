use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::Value;
use std::{sync::OnceLock, time::Duration};

const SECRET_PREFIXES: &[&str] = &[
    "sk-",
    "sk_",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "github_pat_",
    "bearer ",
    "dca:",
    "eyj",
    "sgamp_",
    "xai-",
    "aiza",
    "ya29.",
    "sess-",
    "ant-",
    "ak-",
    "llm|",
    "cog_",
    "cc_",
];

const IDENTITY_KEYS: &[&str] = &[
    "email",
    "userEmail",
    "user_email",
    "emailAddress",
    "email_address",
    "billingEmail",
    "customerEmail",
    "login",
    "githubLogin",
    "github_login",
    "username",
    "userName",
    "user_name",
    "nickName",
    "nickname",
    "NickName",
    "UserName",
    "displayName",
    "display_name",
    "DisplayName",
    "accountName",
    "account_name",
    "AccountName",
    "fullName",
    "full_name",
    "organizationName",
    "organization_name",
    "orgName",
    "org_name",
    "workspaceName",
    "workspace_name",
    "mobile",
    "phone",
    "name",
];

const IDENTITY_CONTAINERS: &[&str] = &[
    "_authMe",
    "_user",
    "userStatus",
    "userInfo",
    "user_info",
    "user",
    "account",
    "profile",
    "viewer",
    "me",
    "member",
    "owner",
    "settings",
    "biz_data",
    "subscriptions",
    "credits",
    "data",
    "result",
    "Response",
    "Data",
    "organization",
    "workspace",
];

fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b[8] == b'-'
        && b[13] == b'-'
        && b[18] == b'-'
        && b[23] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| matches!(i, 8 | 13 | 18 | 23) || c.is_ascii_hexdigit())
}

fn is_opaque_id(s: &str) -> bool {
    let Some((prefix, rest)) = s.split_once(['_', '-']) else {
        return false;
    };
    rest.len() >= 8
        && rest.bytes().all(|b| b.is_ascii_alphanumeric())
        && matches!(
            prefix.to_ascii_lowercase().as_str(),
            "usr" | "user" | "org" | "wrk" | "acct" | "acc" | "uid" | "cus" | "sub" | "team"
                | "ws" | "proj" | "cli" | "id"
        )
}

fn is_hex_hash(s: &str) -> bool {
    s.len() >= 24 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

pub fn sanitize_account_name(raw: &str) -> Option<String> {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim();
    if trimmed.is_empty() || trimmed.encode_utf16().count() > 96 {
        return None;
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return None;
    }
    let low = trimmed.to_ascii_lowercase();
    if SECRET_PREFIXES.iter().any(|prefix| low.starts_with(prefix)) {
        return None;
    }
    if matches!(
        low.as_str(),
        "null" | "undefined" | "none" | "unknown" | "anonymous" | "guest" | "n/a"
    ) {
        return None;
    }
    if is_uuid(trimmed) || is_opaque_id(trimmed) || is_hex_hash(trimmed) {
        return None;
    }
    Some(trimmed.to_owned())
}

pub fn sanitize_value(value: &Value) -> Option<String> {
    value.as_str().and_then(sanitize_account_name)
}

fn decode_cursor_cookie_jwt(token: &str) -> Option<String> {
    for part in token.split(';') {
        let trimmed = part.trim();
        if let Some(val) = trimmed.strip_prefix("WorkosCursorSessionToken=") {
            let decoded = val.replace("%3A", ":").replace("%3a", ":");
            if let Some((_, jwt)) = decoded.split_once("::") {
                return Some(jwt.to_owned());
            }
            return Some(decoded);
        }
    }
    None
}

pub fn extract_jwt_account_name(token: &str) -> Option<String> {
    let owned = decode_cursor_cookie_jwt(token);
    let candidate = owned.as_deref().unwrap_or(token).trim();
    let mut parts = candidate.split('.');
    let (Some(a), Some(b), Some(c), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    if a.is_empty() || b.len() < 8 || b.len() > 16_384 || c.is_empty() {
        return None;
    }
    let decoded = URL_SAFE_NO_PAD.decode(b.trim_end_matches('=')).ok()?;
    let payload: Value = serde_json::from_slice(&decoded).ok()?;
    let obj = payload.as_object()?;
    for key in [
        "email",
        "preferred_username",
        "upn",
        "name",
        "nickname",
        "given_name",
        "username",
        "login",
    ] {
        if let Some(hit) = obj.get(key).and_then(sanitize_value) {
            return Some(hit);
        }
    }
    None
}

fn is_user_container(key: &str) -> bool {
    matches!(
        key,
        "_authMe"
            | "_user"
            | "userStatus"
            | "userInfo"
            | "user_info"
            | "user"
            | "account"
            | "profile"
            | "viewer"
            | "me"
            | "member"
            | "owner"
            | "organization"
            | "workspace"
    )
}

fn pick_direct(obj: &serde_json::Map<String, Value>, allow_bare_name: bool) -> Option<String> {
    for &key in IDENTITY_KEYS {
        if key == "name" && !allow_bare_name {
            continue;
        }
        if let Some(hit) = obj.get(key).and_then(sanitize_value) {
            return Some(hit);
        }
    }
    None
}

fn search_identity(node: &Value, depth: u8, inside_user: bool) -> Option<String> {
    if depth > 4 {
        return None;
    }
    match node {
        Value::Array(items) => {
            if items.len() == 1 {
                search_identity(&items[0], depth + 1, inside_user)
            } else {
                None
            }
        }
        Value::Object(obj) => {
            if let Some(hit) = pick_direct(obj, inside_user) {
                return Some(hit);
            }
            for &container in IDENTITY_CONTAINERS {
                if let Some(child) = obj.get(container).filter(|v| !v.is_null()) {
                    if let Some(hit) =
                        search_identity(child, depth + 1, inside_user || is_user_container(container))
                    {
                        return Some(hit);
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn extract_amp_account_name(raw: &Value) -> Option<String> {
    let text = raw.pointer("/result/displayText")?.as_str()?;
    let stripped = strip_ansi(text).replace("**", "");
    for line in stripped.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("signed in as ") {
            let rest = trimmed["signed in as ".len()..].split('(').next().unwrap_or("");
            if let Some(hit) = sanitize_account_name(rest) {
                return Some(hit);
            }
        }
    }
    None
}

fn userinfo_client() -> Option<&'static reqwest::Client> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            crate::public_catalog::apply_system_proxy(reqwest::Client::builder())
                .https_only(true)
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_millis(1500))
                .timeout(Duration::from_millis(2500))
                .build()
                .ok()
        })
        .as_ref()
}

/// Best-effort read-only Google OIDC userinfo lookup for OAuth tokens (e.g. Antigravity / Gemini CLI)
/// whose local token JSON omits an embedded `id_token` email claim. Never fails a quota read.
pub async fn google_userinfo_account_name(access_token: &str) -> Option<String> {
    const MAX_USERINFO_BYTES: usize = 32 * 1024;
    if access_token.len() < 16
        || access_token.starts_with("synthetic")
        || access_token.starts_with("official-")
    {
        return None;
    }
    let client = userinfo_client()?;
    let mut resp = client
        .get("https://openidconnect.googleapis.com/v1/userinfo")
        .header(
            reqwest::header::USER_AGENT,
            crate::protocol_defaults::defaults().quota_user_agent.as_str(),
        )
        .bearer_auth(access_token)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    if resp
        .content_length()
        .is_some_and(|len| len > MAX_USERINFO_BYTES as u64)
    {
        return None;
    }
    let mut body = Vec::with_capacity(4096);
    while let Some(chunk) = resp.chunk().await.ok()? {
        if body.len().saturating_add(chunk.len()) > MAX_USERINFO_BYTES {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    let doc: Value = serde_json::from_slice(&body).ok()?;
    let resolved = [&doc["email"], &doc["name"]]
        .into_iter()
        .find_map(sanitize_value);
    resolved
}

pub fn extract_from_context(context: &Value) -> Option<String> {
    let obj = context.as_object()?;
    if let Some(hit) = obj.get("accountName").and_then(sanitize_value) {
        return Some(hit);
    }
    for key in [
        "desktop",
        "cursor",
        "console",
        "zcode",
        "antigravityProfile",
        "oauth",
    ] {
        let Some(child) = obj.get(key).and_then(Value::as_object) else {
            continue;
        };
        for field in [
            "accountName",
            "displayName",
            "email",
            "orgName",
            "name",
            "nickname",
            "nickName",
            "username",
        ] {
            if let Some(hit) = child.get(field).and_then(sanitize_value) {
                return Some(hit);
            }
        }
        for tok in [
            child.get("id_token"),
            child.get("idToken"),
            child.get("token").and_then(|t| t.get("id_token")),
            child.get("token").and_then(|t| t.get("idToken")),
        ] {
            if let Some(hit) = tok.and_then(Value::as_str).and_then(extract_jwt_account_name) {
                return Some(hit);
            }
        }
    }
    None
}

pub fn extract_account_name(
    adapter: &str,
    raw: &Value,
    credential: Option<&str>,
    context: Option<&Value>,
) -> Option<String> {
    match adapter {
        "amp-api" => {
            if let Some(hit) = extract_amp_account_name(raw) {
                return Some(hit);
            }
        }
        "openrouter-key" => {
            if let Some(hit) = raw.pointer("/data/label").and_then(sanitize_value) {
                return Some(hit);
            }
        }
        "copilot-api" => {
            for ptr in ["/_user/login", "/login", "/_user/name", "/_user/email"] {
                if let Some(hit) = raw.pointer(ptr).and_then(sanitize_value) {
                    return Some(hit);
                }
            }
        }
        "cursor-web" => {
            for ptr in [
                "/_authMe/email",
                "/_authMe/name",
                "/email",
                "/_planInfo/email",
                "/_planInfo/userEmail",
            ] {
                if let Some(hit) = raw.pointer(ptr).and_then(sanitize_value) {
                    return Some(hit);
                }
            }
        }
        "mistral-web" => {
            let vibe_root = raw.get("vibe");
            let vibe_entry = vibe_root
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .or(vibe_root);
            if let Some(vibe_json) = vibe_entry.and_then(|v| v.pointer("/result/data/json")) {
                if let Some(hit) = search_identity(vibe_json, 0, false) {
                    return Some(hit);
                }
            }
            if let Some(hit) = raw.get("credits").and_then(|v| search_identity(v, 0, false)) {
                return Some(hit);
            }
        }
        "gemini-web" => {
            if let Some(items) = raw.as_array() {
                for item in items.iter().take(8) {
                    if let Some(hit) = item
                        .pointer("/data/viewer")
                        .and_then(|v| search_identity(v, 0, true))
                    {
                        return Some(hit);
                    }
                }
            }
        }
        _ => {}
    }

    if let Some(hit) = search_identity(raw, 0, false) {
        return Some(hit);
    }
    if let Some(hit) = context.and_then(extract_from_context) {
        return Some(hit);
    }
    if let Some(hit) = credential.and_then(extract_jwt_account_name) {
        return Some(hit);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sanitizes_rejects_secrets_uuids_and_opaque_ids() {
        assert_eq!(
            sanitize_account_name("  alice@example.com  ").as_deref(),
            Some("alice@example.com")
        );
        assert_eq!(sanitize_account_name("sk-1234567890abcdef"), None);
        assert_eq!(sanitize_account_name("ghp_abc123456789"), None);
        assert_eq!(sanitize_account_name("dca:secret_token"), None);
        assert_eq!(
            sanitize_account_name("11111111-2222-4333-8444-555555555555"),
            None
        );
        assert_eq!(sanitize_account_name("user_01JABCDEF123456"), None);
        assert_eq!(sanitize_account_name("wrk_1234567890abcdef"), None);
        assert_eq!(sanitize_account_name("line1\nline2"), Some("line1 line2".to_owned()));
        assert_eq!(sanitize_account_name("bad\x00char"), None);
    }

    #[test]
    fn extracts_provider_specific_and_jwt_account_names() {
        let amp = json!({
            "ok": true,
            "result": { "displayText": "Signed in as demo@amp.dev (Pro)\nAmp Free: $8/$10 remaining" }
        });
        assert_eq!(
            extract_account_name("amp-api", &amp, None, None).as_deref(),
            Some("demo@amp.dev")
        );
        let copilot = json!({ "copilot_plan": "individual", "_user": { "login": "octocat" } });
        assert_eq!(
            extract_account_name("copilot-api", &copilot, None, None).as_deref(),
            Some("octocat")
        );
        let cursor = json!({ "_authMe": { "email": "dev@cursor.sh" } });
        assert_eq!(
            extract_account_name("cursor-web", &cursor, None, None).as_deref(),
            Some("dev@cursor.sh")
        );
        let payload = URL_SAFE_NO_PAD.encode(br#"{"sub":"auth0|1","email":"jwt@example.com"}"#);
        let cookie = format!("WorkosCursorSessionToken=user_1%3A%3Aaaa.{payload}.ccc");
        assert_eq!(
            extract_account_name("cursor-web", &json!({}), Some(&cookie), None).as_deref(),
            Some("jwt@example.com")
        );
    }
}
