use std::io::Write;
use std::path::{Path, PathBuf};

use base64::Engine;
use rmcp::transport::auth::{
    AuthError, CredentialStore, StateStore, StoredAuthorizationState, StoredCredentials,
};

#[doc = "Atomic file write helper shared by the store implementations."]
pub fn atomic_write(path: &Path, contents: &[u8], mode: u32) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    if let Some(parent) = parent {
        std::fs::create_dir_all(parent)?;
    }

    let mut temporary_path = path.as_os_str().to_os_string();
    temporary_path.push(format!(
        ".tmp-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let temporary_path = PathBuf::from(temporary_path);

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode);
    }

    let mut file = options.open(&temporary_path)?;
    file.write_all(contents)?;
    file.sync_all()?;
    drop(file);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temporary_path, std::fs::Permissions::from_mode(mode))?;
    }

    std::fs::rename(&temporary_path, path)?;
    Ok(())
}

#[doc = "Persist OAuth credentials for one upstream as a 0600 TOML file."]
#[derive(Debug, Clone)]
pub struct FileCredentialStore {
    path: PathBuf,
}

impl FileCredentialStore {
    #[doc = "Create a store that persists credentials to the given path."]
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

#[async_trait::async_trait]
impl CredentialStore for FileCredentialStore {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        let contents = match std::fs::read_to_string(&self.path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(store_error(&self.path, error));
            }
        };

        let credentials: StoredCredentials =
            toml::from_str(&contents).map_err(|error| store_parse_error(&self.path, error))?;
        Ok(Some(credentials))
    }

    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        let contents = toml::to_string_pretty(&credentials).map_err(|error| {
            AuthError::CredentialStoreError(format!(
                "cannot serialize credentials for {}: {error}",
                self.path.display()
            ))
        })?;
        atomic_write(&self.path, contents.as_bytes(), 0o600)
            .map_err(|error| store_error(&self.path, error))?;
        Ok(())
    }

    async fn clear(&self) -> Result<(), AuthError> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(store_error(&self.path, error)),
        }
    }
}

#[doc = "Persist transient PKCE authorization state as 0600 TOML files."]
#[derive(Debug, Clone)]
pub struct FileStateStore {
    directory: PathBuf,
}

impl FileStateStore {
    #[doc = "Create a state store rooted at the given directory."]
    pub fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    #[doc = "Remove state files older than the given age."]
    pub fn prune(&self, max_age_secs: u64) {
        let Ok(entries) = std::fs::read_dir(&self.directory) else {
            return;
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(Some(state)) = read_state(&path) else {
                continue;
            };
            if state.created_at + max_age_secs < now {
                let _ = std::fs::remove_file(&path);
            }
        }
    }

    fn state_path(&self, csrf_token: &str) -> PathBuf {
        let base32 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(csrf_token.as_bytes());
        let mut file_name = String::with_capacity(base32.len() + 5);
        file_name.push_str(&base32);
        file_name.push_str(".toml");
        self.directory.join(file_name)
    }
}

#[async_trait::async_trait]
impl StateStore for FileStateStore {
    async fn save(
        &self,
        csrf_token: &str,
        state: StoredAuthorizationState,
    ) -> Result<(), AuthError> {
        let path = self.state_path(csrf_token);
        let contents = toml::to_string_pretty(&state).map_err(|error| {
            AuthError::CredentialStoreError(format!(
                "cannot serialize authorization state for {}: {error}",
                path.display()
            ))
        })?;
        atomic_write(&path, contents.as_bytes(), 0o600)
            .map_err(|error| store_error(&path, error))?;
        Ok(())
    }

    async fn load(&self, csrf_token: &str) -> Result<Option<StoredAuthorizationState>, AuthError> {
        let path = self.state_path(csrf_token);
        read_state(&path).map_err(|error| store_error(&path, error))
    }

    async fn delete(&self, csrf_token: &str) -> Result<(), AuthError> {
        let path = self.state_path(csrf_token);
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(store_error(&path, error)),
        }
    }
}

fn read_state(path: &Path) -> std::io::Result<Option<StoredAuthorizationState>> {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let state: StoredAuthorizationState = toml::from_str(&contents).map_err(|error| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("cannot parse {}: {error}", path.display()),
        )
    })?;
    Ok(Some(state))
}

fn store_error(path: &Path, error: std::io::Error) -> AuthError {
    AuthError::CredentialStoreError(format!("I/O failure for {}: {error}", path.display()))
}

fn store_parse_error(path: &Path, error: toml::de::Error) -> AuthError {
    AuthError::CredentialStoreError(format!("cannot parse {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn credential_store_round_trips_and_sets_permissions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("auth/upstream.toml");
        let store = FileCredentialStore::new(path.clone());

        assert!(store.load().await.expect("load empty").is_none());

        let token_json = serde_json::json!({
            "access_token": "secret-access",
            "token_type": "Bearer",
            "expires_in": 3600,
            "refresh_token": "secret-refresh"
        });
        let token_response = serde_json::from_value(token_json).expect("token response");
        let creds = StoredCredentials::new(
            "client-123".to_string(),
            Some(token_response),
            vec!["mcp:read".to_string()],
            Some(1_700_000_000),
        )
        .with_issuer(Some("https://idp.example.com".to_string()));

        store.save(creds).await.expect("save");
        assert!(path.exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        let loaded = store.load().await.expect("load").expect("present");
        assert_eq!(loaded.client_id, "client-123");
        assert_eq!(loaded.granted_scopes, vec!["mcp:read".to_string()]);
        assert_eq!(loaded.issuer.as_deref(), Some("https://idp.example.com"));

        store.clear().await.expect("clear");
        assert!(store.load().await.expect("after clear").is_none());
    }

    #[tokio::test]
    async fn state_store_round_trips_and_prunes_stale_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = FileStateStore::new(dir.path().to_path_buf());

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_secs();

        let mut stale: StoredAuthorizationState = serde_json::from_value(serde_json::json!({
            "pkce_verifier": "verifier-1",
            "csrf_token": "csrf-stale",
            "created_at": now.saturating_sub(1200)
        }))
        .expect("stale state");
        stale.created_at = now.saturating_sub(1200);

        let mut fresh: StoredAuthorizationState = serde_json::from_value(serde_json::json!({
            "pkce_verifier": "verifier-2",
            "csrf_token": "csrf-fresh",
            "created_at": now
        }))
        .expect("fresh state");
        fresh.created_at = now;

        store.save("csrf-stale", stale).await.expect("save stale");
        store.save("csrf-fresh", fresh).await.expect("save fresh");

        store.prune(600);

        assert!(
            store
                .load("csrf-stale")
                .await
                .expect("load stale")
                .is_none()
        );
        assert!(
            store
                .load("csrf-fresh")
                .await
                .expect("load fresh")
                .is_some()
        );

        store.delete("csrf-fresh").await.expect("delete");
        assert!(
            store
                .load("csrf-fresh")
                .await
                .expect("after delete")
                .is_none()
        );
    }
}
