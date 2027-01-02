use serde_json::Value;

fn matching<'a>(value: &'a Value, maximum: usize, punctuation: &[u8]) -> Option<&'a str> {
    value.as_str().filter(|text| {
        (1..=maximum).contains(&text.len())
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || punctuation.contains(&byte))
    })
}

pub(crate) fn workspace(value: &Value) -> Option<&str> {
    let id = matching(value, 104, b"_-")?;
    let suffix = id
        .strip_prefix("wrk_")
        .or_else(|| id.strip_prefix("org_"))?;
    (!suffix.is_empty()).then_some(id)
}

pub(crate) fn organization(value: &Value) -> Option<&str> {
    value.as_str().filter(|value| valid_organization(value))
}

pub(crate) fn valid_organization(text: &str) -> bool {
    text.len() == 36
        && text
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
}

pub(crate) fn google_project(value: &Value) -> Option<&str> {
    let text = value.as_str()?;
    let bytes = text.as_bytes();
    ((6..=100).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes
            .last()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-'))
    .then_some(text)
}

pub(crate) fn console_organization(value: &Value) -> Option<&str> {
    (value.as_object()?.len() == 1)
        .then(|| workspace(&value["orgId"]))
        .flatten()
}

pub(crate) fn cursor_subject(value: &Value) -> Option<&str> {
    if value.as_object()?.len() != 1 {
        return None;
    }
    matching(&value["subject"], 256, b"._-")
}

pub(crate) fn zcode_account(value: &Value) -> Option<(&str, &str)> {
    let device = organization(&value["deviceMid"])?;
    if value.as_object()?.len() != 2 || device.bytes().any(|byte| byte.is_ascii_uppercase()) {
        return None;
    }
    Some((matching(&value["userId"], 256, b"._|@-")?, device))
}

pub(crate) fn workbuddy_account(value: &Value) -> Option<(&str, &str, Option<&str>)> {
    if value
        .as_object()?
        .keys()
        .any(|key| !matches!(key.as_str(), "uid" | "enterpriseId" | "domain"))
    {
        return None;
    }
    let uid = visible_ascii(&value["uid"])?;
    let domain = value["domain"].as_str().filter(|domain| {
        matches!(
            *domain,
            "" | "copilot.tencent.com"
                | "www.codebuddy.cn"
                | "codebuddy.cn"
                | "www.workbuddy.cn"
                | "workbuddy.cn"
        )
    })?;
    let enterprise = match value.get("enterpriseId") {
        Some(value) => Some(visible_ascii(value)?),
        None => None,
    };
    Some((uid, domain, enterprise))
}

pub(crate) const AGY_ADAPTER: &str = "antigravity-cli";
pub(crate) const AGY_PROFILE_CONTEXT: &str = "antigravityProfile";
pub(crate) const AGY_MAX_AUTH_BYTES: usize = 12 * 1024;

pub(crate) fn profile_access_token(profile: &Value) -> Option<&str> {
    profile["token"]["access_token"].as_str().filter(|token| {
        (8..=AGY_MAX_AUTH_BYTES).contains(&token.len())
            && token.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
    })
}

fn visible_ascii(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| {
        (1..=256).contains(&text.len()) && text.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
    })
}

pub(crate) fn api_user_id(value: &Value) -> Option<&str> {
    matching(value, 64, b"_-")
}

pub(crate) fn factory_org_id(value: &Value) -> Option<&str> {
    matching(value, 128, b"._-")
}

fn forbidden_ipv4(v4: std::net::Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || (o[0] == 100 && (64..=127).contains(&o[1]))
}

fn forbidden_ipv6(v6: std::net::Ipv6Addr) -> bool {
    let seg = v6.segments();
    let is_ipv4_compat = seg[0..6] == [0, 0, 0, 0, 0, 0];
    let is_ipv4_mapped = v6.to_ipv4_mapped().is_some();
    let is_nat64 = seg[0] == 0x0064 && seg[1] == 0xff9b;
    let is_6to4 = seg[0] == 0x2002;
    let is_teredo = seg[0] == 0x2001 && seg[1] == 0x0000;
    v6.is_loopback()
        || v6.is_unspecified()
        || v6.is_multicast()
        || (seg[0] & 0xfe00) == 0xfc00
        || (seg[0] & 0xffc0) == 0xfe80
        || is_ipv4_compat
        || is_ipv4_mapped
        || is_nat64
        || is_6to4
        || is_teredo
}

pub(crate) fn gateway_base_url(value: &Value) -> Option<String> {
    let raw = value.as_str()?.trim();
    if !(10..=256).contains(&raw.len())
        || !raw.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
        || raw.contains('\\')
        || raw.contains('%')
        || raw.split('/').any(|seg| seg == ".." || seg == ".")
    {
        return None;
    }
    let parsed = reqwest::Url::parse(raw).ok()?;
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || parsed.port() == Some(0)
    {
        return None;
    }
    let host = parsed.host_str()?;
    let lower = host.to_ascii_lowercase();
    if lower.is_empty()
        || lower.ends_with('.')
        || lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
    {
        return None;
    }
    let bare = lower.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
        let blocked = match ip {
            std::net::IpAddr::V4(v4) => forbidden_ipv4(v4),
            std::net::IpAddr::V6(v6) => forbidden_ipv6(v6),
        };
        if blocked {
            return None;
        }
    } else if !lower.contains('.') {
        return None;
    }
    let path = parsed.path().trim_end_matches('/');
    if path.split('/').any(|seg| seg == ".." || seg == ".") {
        return None;
    }
    let mut normalized = format!("https://{host}");
    if let Some(port) = parsed.port() {
        normalized.push_str(&format!(":{port}"));
    }
    if !path.is_empty() {
        normalized.push_str(path);
    }
    Some(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn gateway_base_url_blocks_ssrf_and_normalizes_valid_https() {
        assert_eq!(
            gateway_base_url(&json!("https://gw.example.com/")).as_deref(),
            Some("https://gw.example.com")
        );
        assert_eq!(
            gateway_base_url(&json!("https://gw.example.com:8443/sub/")).as_deref(),
            Some("https://gw.example.com:8443/sub")
        );
        for bad in [
            "http://gw.example.com",
            "https://localhost/api",
            "https://a.localhost",
            "https://a.local",
            "https://a.internal",
            "https://127.0.0.1/api",
            "https://10.0.0.1",
            "https://172.16.0.1",
            "https://192.168.1.1",
            "https://169.254.169.254/latest",
            "https://100.64.0.1",
            "https://[::1]/api",
            "https://[fd00::1]/api",
            "https://[fe80::1]/api",
            "https://[::ffff:127.0.0.1]/api",
            "https://[::ffff:8.8.8.8]/api",
            "https://[::127.0.0.1]/api",
            "https://[64:ff9b::127.0.0.1]/api",
            "https://127.0.0.1../api",
            "https://gw.example.com./api",
            "https://gw.example.com:0/api",
            "https://gw.example.com/a/%2e%2e/admin",
            "https://gw.example.com/a/%2f..","https://user:pass@gw.example.com",
            "https://gw.example.com?a=1",
            "https://gw.example.com#frag",
            "https://gw.example.com/a/../b",
            "https://gw.example.com/./b",
            "https://singlelabel",
        ] {
            assert!(
                gateway_base_url(&json!(bad)).is_none(),
                "must reject unsafe URL: {bad}"
            );
        }
    }
}
