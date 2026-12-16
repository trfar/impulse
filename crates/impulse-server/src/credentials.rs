//! Persisted session credentials.
//!
//! Jellyfin's token model exists precisely so clients can avoid storing
//! passwords: after password auth the server hands out an access token, and
//! every subsequent request authenticates with that token alone. Impulse
//! persists the token (plus the server URL and username, for pre-filling the
//! login form) through a [`CredentialStore`] and restores the session on
//! launch without asking for a password again.
//!
//! The trait is the test seam — it mirrors [`crate::net::Net`]'s injection
//! pattern. [`KeyringCredentialStore`] is the production implementation,
//! backed by the platform credential store (Keychain / Credential Manager /
//! Secret Service); [`FileCredentialStore`] is the plaintext-on-disk fallback
//! for environments with no reachable store (auto-login WMs without a Secret
//! Service daemon), and [`FallbackCredentialStore`] composes the two so the
//! keyring wins whenever it is reachable. [`MemoryCredentialStore`] covers
//! tests and headless runs.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

/// A saved session: everything needed to resume without a password.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredCredentials {
    /// Normalized server URL, e.g. `https://jellyfin.example.com`.
    pub server_url: String,
    /// Username the session belongs to (pre-fills the login form).
    pub username: String,
    /// Jellyfin access token; every API request authenticates with this.
    pub token: String,
    /// User id the token was issued for. Informational — requests only need
    /// the token — but kept so a restored session is fully equivalent.
    pub user_id: Option<String>,
}

impl StoredCredentials {
    /// Serialize for storage in an opaque secret (keyrings hold strings).
    /// Serialization of this struct cannot fail; on the impossible error we
    /// return an empty string, which [`Self::from_json`] rejects on load.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Deserialize from [`Self::to_json`]; `None` when the stored value is
    /// corrupt or was written by an incompatible version.
    pub fn from_json(json: &str) -> Option<Self> {
        serde_json::from_str(json).ok()
    }
}

/// Persistence for [`StoredCredentials`]. Implementations must be usable from
/// any thread: the app loads at boot (UI thread) and saves after auth (a
/// worker task).
pub trait CredentialStore: Send + Sync {
    /// The saved session, if any. Backends that error (locked keyring, no
    /// daemon, headless) must degrade to `None` — persistence is best-effort
    /// and must never break or block startup.
    fn load(&self) -> Option<StoredCredentials>;

    /// Persist `creds`, replacing any previous session. Best-effort: an error
    /// means "will not restore next launch", not a failure of this session.
    fn save(&self, creds: &StoredCredentials) -> Result<(), String>;

    /// Forget the saved session (e.g. the token came back revoked/expired).
    fn clear(&self);
}

/// OS credential store via the `keyring` crate: Keychain on macOS, Credential
/// Manager on Windows, Secret Service (dbus) on Linux. The session is kept as
/// one opaque JSON secret under a fixed service/account pair.
///
/// Every operation is best-effort: a missing or unreachable credential store
/// (headless CI, locked keyring) degrades to `load() == None` rather than
/// erroring, per the [`CredentialStore`] contract. Note the underlying calls
/// are synchronous (D-Bus on Linux), so they can block briefly when the
/// desktop bus is unhealthy — acceptable for boot-time load and post-auth
/// save, but not for hot paths.
pub struct KeyringCredentialStore {
    service: &'static str,
    username: &'static str,
}

impl KeyringCredentialStore {
    /// Service/account pair the session is stored under.
    pub const DEFAULT_SERVICE: &'static str = "impulse";
    pub const DEFAULT_ACCOUNT: &'static str = "jellyfin-session";

    /// Store under [`Self::DEFAULT_SERVICE`] / [`Self::DEFAULT_ACCOUNT`].
    pub fn new() -> Self {
        Self {
            service: Self::DEFAULT_SERVICE,
            username: Self::DEFAULT_ACCOUNT,
        }
    }

    /// Store under a custom service/account pair (tests use this to avoid
    /// touching real sessions).
    pub fn with_service(service: &'static str, username: &'static str) -> Self {
        Self { service, username }
    }

    fn entry(&self) -> Result<keyring::Entry, keyring::Error> {
        keyring::Entry::new(self.service, self.username)
    }
}

impl Default for KeyringCredentialStore {
    fn default() -> Self {
        Self::new()
    }
}

impl CredentialStore for KeyringCredentialStore {
    fn load(&self) -> Option<StoredCredentials> {
        let entry = self.entry().ok()?;
        let json = entry.get_password().ok()?;
        StoredCredentials::from_json(&json)
    }

    fn save(&self, creds: &StoredCredentials) -> Result<(), String> {
        let entry = self.entry().map_err(|e| e.to_string())?;
        entry
            .set_password(&creds.to_json())
            .map_err(|e| e.to_string())
    }

    fn clear(&self) {
        if let Ok(entry) = self.entry() {
            let _ = entry.delete_credential();
        }
    }
}

/// File-based fallback for environments where no platform credential store is
/// reachable: the session JSON lives at `<config dir>/impulse/credentials.json`
/// with `0600` permissions (owner-read-only). Weaker than an encrypted
/// keyring — the secret is plaintext at rest, protected only by file
/// permissions — so [`FallbackCredentialStore`] only uses it when the keyring
/// itself fails.
///
/// Writes go through a temp file + rename so a crash mid-write cannot leave a
/// truncated session behind.
pub struct FileCredentialStore {
    path: PathBuf,
}

impl FileCredentialStore {
    /// Store at `<config dir>/impulse/credentials.json`.
    pub fn new() -> Self {
        let path = dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("impulse")
            .join("credentials.json");
        Self { path }
    }

    /// Store at an explicit path (tests use this to avoid touching real
    /// config).
    pub fn with_path(path: PathBuf) -> Self {
        Self { path }
    }
}

impl Default for FileCredentialStore {
    fn default() -> Self {
        Self::new()
    }
}

impl CredentialStore for FileCredentialStore {
    fn load(&self) -> Option<StoredCredentials> {
        let json = std::fs::read_to_string(&self.path).ok()?;
        StoredCredentials::from_json(&json)
    }

    fn save(&self, creds: &StoredCredentials) -> Result<(), String> {
        let dir = self.path.parent().ok_or("credentials path has no parent")?;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, creds.to_json()).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| e.to_string())?;
        }
        std::fs::rename(&tmp, &self.path).map_err(|e| e.to_string())
    }

    fn clear(&self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Composes a primary store (the platform keyring) with a fallback (the file
/// store). The primary wins whenever it is reachable; the fallback catches
/// sessions while it is not — so auto-login desktops without a Secret Service
/// daemon still resume, and a keyring that appears later simply takes over.
///
/// `load` prefers the primary but falls through to the fallback, keeping a
/// session saved during a keyring outage restorable. `save` removes any
/// fallback copy once the primary accepts the session, so the two never drift
/// into resurrecting a stale token after a keyring outage.
pub struct FallbackCredentialStore {
    primary: Arc<dyn CredentialStore>,
    fallback: Arc<dyn CredentialStore>,
}

impl FallbackCredentialStore {
    pub fn new(primary: Arc<dyn CredentialStore>, fallback: Arc<dyn CredentialStore>) -> Self {
        Self { primary, fallback }
    }
}

impl CredentialStore for FallbackCredentialStore {
    fn load(&self) -> Option<StoredCredentials> {
        self.primary.load().or_else(|| self.fallback.load())
    }

    fn save(&self, creds: &StoredCredentials) -> Result<(), String> {
        match self.primary.save(creds) {
            Ok(()) => {
                self.fallback.clear();
                Ok(())
            }
            Err(e) => self
                .fallback
                .save(creds)
                .map_err(|e2| format!("{e}; fallback also failed: {e2}")),
        }
    }

    fn clear(&self) {
        self.primary.clear();
        self.fallback.clear();
    }
}

/// In-memory store for tests and headless environments.
#[derive(Debug, Default)]
pub struct MemoryCredentialStore {
    inner: Mutex<Option<StoredCredentials>>,
}

impl CredentialStore for MemoryCredentialStore {
    fn load(&self) -> Option<StoredCredentials> {
        self.inner.lock().unwrap().clone()
    }

    fn save(&self, creds: &StoredCredentials) -> Result<(), String> {
        *self.inner.lock().unwrap() = Some(creds.clone());
        Ok(())
    }

    fn clear(&self) {
        *self.inner.lock().unwrap() = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> StoredCredentials {
        StoredCredentials {
            server_url: "https://jf.example.com".into(),
            username: "alice".into(),
            token: "tok123".into(),
            user_id: Some("uid1".into()),
        }
    }

    #[test]
    fn json_roundtrips() {
        let creds = sample();
        assert_eq!(StoredCredentials::from_json(&creds.to_json()), Some(creds));
    }

    #[test]
    fn json_roundtrips_without_user_id() {
        let creds = StoredCredentials {
            user_id: None,
            ..sample()
        };
        assert_eq!(StoredCredentials::from_json(&creds.to_json()), Some(creds));
    }

    #[test]
    fn from_json_rejects_garbage() {
        assert_eq!(StoredCredentials::from_json("not json"), None);
        // Valid JSON, missing required fields (e.g. an older schema).
        assert_eq!(StoredCredentials::from_json("{\"token\":\"t\"}"), None);
    }

    #[test]
    fn memory_store_save_load_clear() {
        let store = MemoryCredentialStore::default();
        assert_eq!(store.load(), None);

        let creds = sample();
        store.save(&creds).unwrap();
        assert_eq!(store.load(), Some(creds));

        store.clear();
        assert_eq!(store.load(), None);
    }

    #[test]
    fn memory_store_replaces_previous_session() {
        let store = MemoryCredentialStore::default();
        store.save(&sample()).unwrap();
        let next = StoredCredentials {
            token: "tok2".into(),
            ..sample()
        };
        store.save(&next).unwrap();
        assert_eq!(store.load(), Some(next));
    }

    #[test]
    fn keyring_store_roundtrip_if_available() {
        // Uses a dedicated service name so real sessions are never touched.
        let store = KeyringCredentialStore::with_service("impulse-test", "roundtrip");
        store.clear();
        if store.save(&sample()).is_err() {
            // No credential store reachable (headless CI, locked keyring);
            // the best-effort contract is satisfied.
            return;
        }
        assert_eq!(store.load(), Some(sample()));
        store.clear();
        assert_eq!(store.load(), None);
    }

    fn temp_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("impulse-cred-{}-{}.json", std::process::id(), tag))
    }

    #[test]
    fn file_store_roundtrip() {
        let path = temp_path("roundtrip");
        let store = FileCredentialStore::with_path(path.clone());
        let _ = std::fs::remove_file(&path);
        assert_eq!(store.load(), None);

        store.save(&sample()).unwrap();
        assert_eq!(store.load(), Some(sample()));

        let next = StoredCredentials {
            token: "tok2".into(),
            ..sample()
        };
        store.save(&next).unwrap();
        assert_eq!(store.load(), Some(next));

        store.clear();
        assert_eq!(store.load(), None);
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(unix)]
    #[test]
    fn file_store_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_path("perms");
        let store = FileCredentialStore::with_path(path.clone());
        store.save(&sample()).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "credentials file must be owner-read-only");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn file_store_rejects_garbage() {
        let path = temp_path("garbage");
        std::fs::write(&path, "not json").unwrap();
        let store = FileCredentialStore::with_path(path.clone());
        assert_eq!(store.load(), None);
        let _ = std::fs::remove_file(&path);
    }

    /// Stands in for an unreachable platform keyring: every operation fails.
    struct BrokenStore;
    impl CredentialStore for BrokenStore {
        fn load(&self) -> Option<StoredCredentials> {
            None
        }
        fn save(&self, _: &StoredCredentials) -> Result<(), String> {
            Err("no keyring".into())
        }
        fn clear(&self) {}
    }

    #[test]
    fn fallback_uses_file_when_primary_unreachable() {
        let file = MemoryCredentialStore::default();
        let fb = FallbackCredentialStore::new(Arc::new(BrokenStore), Arc::new(file));

        fb.save(&sample()).unwrap();
        assert_eq!(fb.load(), Some(sample()));

        fb.clear();
        assert_eq!(fb.load(), None);
    }

    #[test]
    fn fallback_prefers_primary_and_drops_stale_copy() {
        let primary = Arc::new(MemoryCredentialStore::default());
        let file = Arc::new(MemoryCredentialStore::default());
        // A stale fallback copy from a keyring-outage era.
        file.save(&StoredCredentials {
            token: "stale".into(),
            ..sample()
        })
        .unwrap();

        let fb = FallbackCredentialStore::new(primary.clone(), file.clone());

        // While the primary has a session, it wins.
        primary.save(&sample()).unwrap();
        assert_eq!(fb.load(), Some(sample()));

        // A successful primary save removes the stale fallback copy, so a
        // later keyring outage cannot resurrect the old token.
        let next = StoredCredentials {
            token: "tok2".into(),
            ..sample()
        };
        fb.save(&next).unwrap();
        assert_eq!(primary.load(), Some(next));
        assert_eq!(file.load(), None, "stale fallback copy must be removed");
    }
}
