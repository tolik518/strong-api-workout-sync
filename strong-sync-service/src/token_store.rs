use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::Path;

/// Authentication state persisted between runs.
///
/// Strong requires an e-mailed MFA code for password logins from unknown devices, so the
/// scheduled sync refreshes these tokens; `strong-sync-service login` creates them once.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AuthState {
    #[serde(default)]
    pub access_token: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub user_id: Option<String>,
    /// Stable id sent with password logins, like the Strong app's per-install device id.
    #[serde(default)]
    pub device_id: Option<String>,
    /// `Idempotency-Key` for refreshing the current `refresh_token`. It is written before the
    /// refresh request is sent, so a refresh whose response was lost is retried with the same key.
    #[serde(default)]
    pub refresh_idempotency_key: Option<String>,
    /// Set when an unattended password login was answered with MFA. Further password logins
    /// (each one e-mails a code) are skipped until `strong-sync-service login` succeeds.
    #[serde(default)]
    pub mfa_blocked: bool,
}

/// Loads the state from `path`. Returns `Ok(None)` if the file does not exist.
pub fn load(path: &Path) -> Result<Option<AuthState>, Box<dyn std::error::Error>> {
    if !path.exists() {
        return Ok(None);
    }
    let json = fs::read_to_string(path)?;
    Ok(Some(serde_json::from_str(&json)?))
}

/// Writes the state to `path` (permissions 0600 on Unix), replacing any previous content.
pub fn save(path: &Path, state: &AuthState) -> Result<(), Box<dyn std::error::Error>> {
    let json = serde_json::to_string_pretty(state)?;
    let tmp = path.with_extension("tmp");

    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    file.write_all(json.as_bytes())?;
    file.sync_all()?;
    fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "strong-token-store-{}-{}.json",
            name,
            std::process::id()
        ))
    }

    fn state() -> AuthState {
        AuthState {
            access_token: Some("access".into()),
            refresh_token: Some("refresh".into()),
            user_id: Some("user".into()),
            device_id: Some("device".into()),
            refresh_idempotency_key: None,
            mfa_blocked: false,
        }
    }

    #[test]
    fn load_missing_file_returns_none() {
        let path = temp_path("missing");
        let _ = fs::remove_file(&path);
        assert!(load(&path).unwrap().is_none());
    }

    #[test]
    fn save_then_load_round_trips() {
        let path = temp_path("roundtrip");
        save(&path, &state()).unwrap();
        assert_eq!(load(&path).unwrap(), Some(state()));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn load_accepts_missing_fields() {
        let path = temp_path("partial");
        fs::write(&path, r#"{"device_id":"dev"}"#).unwrap();
        let loaded = load(&path).unwrap().unwrap();
        assert_eq!(loaded.device_id.as_deref(), Some("dev"));
        assert!(loaded.refresh_token.is_none());
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn load_invalid_file_returns_error() {
        let path = temp_path("invalid");
        fs::write(&path, "not json").unwrap();
        assert!(load(&path).is_err());
        fs::remove_file(&path).unwrap();
    }
}
