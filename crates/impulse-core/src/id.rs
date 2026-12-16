//! Identifiers for Jellyfin items and server sources.

/// A Jellyfin item identifier (the server's UUID string).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ItemId(pub String);

impl ItemId {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ItemId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Which kind of media server a source points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Provider {
    Jellyfin,
}

/// Identifies one server instance. Two accounts on the same server are two
/// distinct sources (chilpa's SourceId pattern), so the UI never assumes a
/// single global "current server".
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SourceId {
    pub provider: Provider,
    pub instance: String,
}

impl SourceId {
    pub fn jellyfin(instance: impl Into<String>) -> Self {
        Self {
            provider: Provider::Jellyfin,
            instance: instance.into(),
        }
    }

    /// Parses the [`Display`](std::fmt::Display) form (`jellyfin:<instance>`)
    /// back into a `SourceId`. The instance itself may contain colons (a URL),
    /// so only the first separator is significant. Returns `None` for strings
    /// without a separator or with an unknown provider.
    pub fn parse(s: &str) -> Option<Self> {
        let (provider, instance) = s.split_once(':')?;
        let provider = match provider {
            "jellyfin" => Provider::Jellyfin,
            _ => return None,
        };
        Some(Self {
            provider,
            instance: instance.to_string(),
        })
    }
}

impl std::fmt::Display for SourceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let provider = match self.provider {
            Provider::Jellyfin => "jellyfin",
        };
        write!(f, "{provider}:{}", self.instance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_id_roundtrips_through_display_parse() {
        let s = SourceId::jellyfin("http://srv:8096");
        assert_eq!(SourceId::parse(&s.to_string()), Some(s));
        // Instance may itself contain colons (a URL) — only the first splits.
        let s2 = SourceId::jellyfin("https://music.example.com:443/base");
        assert_eq!(SourceId::parse(&s2.to_string()), Some(s2));
    }

    #[test]
    fn source_id_parse_rejects_unknown_provider() {
        assert!(SourceId::parse("subsonic:http://x").is_none());
        assert!(SourceId::parse("nocolonhere").is_none());
    }
}
