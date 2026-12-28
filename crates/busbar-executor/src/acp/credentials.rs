use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use serde_json::json;

#[derive(Clone, Debug, Default)]
pub struct Credentials {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: Option<SystemTime>,
}

pub struct AccountDir {
    pub root: PathBuf,
}

#[cfg(unix)]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    if path.exists() {
        return Ok(());
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

#[cfg(not(unix))]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    fs::create_dir_all(path)
}

impl AccountDir {
    pub fn new(root: impl AsRef<Path>) -> std::io::Result<Self> {
        create_private_dir(root.as_ref())?;
        let root = root.as_ref().canonicalize()?;
        create_private_dir(&root.join(".gemini/antigravity-cli/cache"))?;
        Ok(Self { root })
    }

    pub fn write_credentials(&self, credentials: &Credentials) -> Result<(), String> {
        if credentials.access_token.is_empty() || credentials.refresh_token.is_empty() {
            return Err("incomplete credentials: access and refresh tokens are required".into());
        }
        let app_data = self.root.join(".gemini/antigravity-cli");
        let now = SystemTime::now();
        let expiry = credentials
            .expires_at
            .filter(|value| *value > now)
            .unwrap_or(now + Duration::from_secs(3600));
        let expires_in = expiry
            .duration_since(now)
            .unwrap_or_default()
            .as_secs()
            .max(60);
        let expiry = chrono::DateTime::<chrono::Utc>::from(expiry)
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let token = serde_json::to_vec(&json!({"token":{"access_token":credentials.access_token,"token_type":"Bearer","refresh_token":credentials.refresh_token,"expiry":expiry,"expires_in":expires_in},"auth_method":"consumer"})).map_err(|error| error.to_string())?;
        busbar_core::atomicfile::write_file(&app_data.join("antigravity-oauth-token"), &token, 0o600)
            .map_err(|error| error.to_string())?;
        let state = serde_json::to_vec(&json!({"methodId":"oauth-personal"}))
            .map_err(|error| error.to_string())?;
        busbar_core::atomicfile::write_file(&app_data.join("cache/acp-auth-state.json"), &state, 0o600)
            .map_err(|error| error.to_string())
    }

    pub fn clear(&self) -> std::io::Result<()> {
        let app_data = self.root.join(".gemini/antigravity-cli");
        for path in [
            app_data.join("antigravity-oauth-token"),
            app_data.join("cache/acp-auth-state.json"),
        ] {
            match fs::remove_file(path) {
                Ok(()) => (),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}
