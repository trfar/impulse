//! Jellyfin 12.x authentication.
//!
//! Only the `MediaBrowser` authorization scheme is supported. Legacy
//! `X-Emby-Token` / `X-MediaBrowser-Token` headers and lowercase `?api_key=`
//! were removed in Jellyfin 12.0 and cause 401s.

use serde::{Deserialize, Serialize};

/// Client identity sent in the `MediaBrowser` auth header.
#[derive(Debug, Clone)]
pub struct ClientInfo {
    pub client: String,
    pub device: String,
    pub device_id: String,
    pub version: String,
}

impl Default for ClientInfo {
    fn default() -> Self {
        // Generate a simple device ID from system time and process ID.
        // Jellyfin requires a non-empty DeviceId to track the client.
        let device_id = format!(
            "impulse-{}-{:?}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
            std::process::id()
        );

        Self {
            client: "Impulse".into(),
            device: "Impulse".into(),
            device_id,
            version: env!("CARGO_PKG_VERSION").into(),
        }
    }
}

/// Build the `Authorization` header value: `MediaBrowser Token="...",
/// Client="...", Device="...", DeviceId="...", Version="..."`.
///
/// Token (when present) leads, matching the Jellyfin 12.x convention. This is
/// one of the five permanent invariants we test — a wrong shape is a silent
/// 401.
pub fn media_browser_header(token: Option<&str>, client: &ClientInfo) -> String {
    let mut parts = Vec::with_capacity(5);
    if let Some(token) = token {
        parts.push(format!("Token=\"{}\"", token));
    }
    parts.push(format!("Client=\"{}\"", client.client));
    parts.push(format!("Device=\"{}\"", client.device));
    parts.push(format!("DeviceId=\"{}\"", client.device_id));
    parts.push(format!("Version=\"{}\"", client.version));
    format!("MediaBrowser {}", parts.join(", "))
}

/// Query suffix for URLs that cannot set headers (images, media streams):
/// `?ApiKey=<token>` — note the **capital A**; lowercase `api_key` is removed
/// in 12.0.
pub fn api_key_query(token: &str) -> String {
    format!("ApiKey={}", urlencode(token))
}

/// Append an `ApiKey` query param to a URL that may already have query parts.
pub fn with_api_key(url: &str, token: &str) -> String {
    let sep = if url.contains('?') { '&' } else { '?' };
    format!("{url}{sep}{}", api_key_query(token))
}

/// Minimal percent-encoding for auth/query values. Jellyfin tokens are
/// usually alphanumeric, but we encode to be safe (12.x requires it).
fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Body for `POST /Users/AuthenticateByName`.
#[derive(Debug, Serialize)]
pub struct AuthenticateByNameRequest {
    #[serde(rename = "Username")]
    pub username: String,
    #[serde(rename = "Pw")]
    pub password: String,
}

/// Subset of the Jellyfin `AuthenticationResult` we care about.
#[derive(Debug, Clone, Deserialize)]
pub struct AuthenticationResult {
    #[serde(rename = "AccessToken")]
    pub access_token: String,
    #[serde(rename = "User")]
    pub user: AuthenticatedUser,
}

/// Subset of the Jellyfin `UserDto` we care about.
#[derive(Debug, Clone, Deserialize)]
pub struct AuthenticatedUser {
    #[serde(rename = "Id")]
    pub id: String,
    #[serde(rename = "Name")]
    pub name: String,
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_browser_header_shape() {
        let client = ClientInfo {
            client: "Impulse".into(),
            device: "Test Device".into(),
            device_id: "abc123".into(),
            version: "0.1.0".into(),
        };

        // Without token.
        let header = media_browser_header(None, &client);
        assert!(header.starts_with("MediaBrowser "));
        assert!(header.contains("Client=\"Impulse\""));
        assert!(header.contains("Device=\"Test Device\""));
        assert!(header.contains("DeviceId=\"abc123\""));
        assert!(header.contains("Version=\"0.1.0\""));
        assert!(!header.contains("Token="));

        // With token.
        let header = media_browser_header(Some("tok123"), &client);
        assert!(header.starts_with("MediaBrowser Token=\"tok123\""));
        assert!(header.contains("Client=\"Impulse\""));
    }

    #[test]
    fn api_key_query_encoding() {
        assert_eq!(api_key_query("abc123"), "ApiKey=abc123");
        assert_eq!(
            api_key_query("tok+with/special=chars"),
            "ApiKey=tok%2Bwith%2Fspecial%3Dchars"
        );
    }

    #[test]
    fn with_api_key_appends_correctly() {
        let base = "http://example.com/stream";
        let result = with_api_key(base, "tok123");
        assert_eq!(result, "http://example.com/stream?ApiKey=tok123");

        let base_with_query = "http://example.com/stream?static=true";
        let result = with_api_key(base_with_query, "tok123");
        assert_eq!(
            result,
            "http://example.com/stream?static=true&ApiKey=tok123"
        );
    }
}
