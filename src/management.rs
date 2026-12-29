//! Authentication and secret storage for the management REST API.
//!
//! The token is deliberately independent from the per-process Splash key. It is
//! stable across server restarts so local CLI clients and remote clients can use
//! the same credential. The token is never included in API responses or logs.

use crate::config::Config;
use crate::error::ApiError;
use anyhow::{Context, Result, bail};
use axum::http::HeaderMap;
use axum::http::header::AUTHORIZATION;
use base64::Engine as _;
use std::path::Path;

pub const TOKEN_ENV: &str = "FREESIDE_MANAGEMENT_TOKEN";
pub const TOKEN_FILE: &str = "management-token";

#[derive(Clone)]
pub struct ManagementAuth {
    token: String,
}

impl ManagementAuth {
    /// Loads the token for a resolved configuration. The state directory is
    /// used instead of `config.json`, which remains operator-owned and must not
    /// contain a server-generated secret.
    pub fn load_for_config(cfg: &Config) -> Result<Self> {
        let state_dir = cfg
            .splash
            .state_file
            .parent()
            .unwrap_or_else(|| Path::new("."));
        Self::load(state_dir)
    }

    /// Loads an environment token, an existing token file, or creates a new
    /// random token file with mode `0600`. Empty environment values are ignored.
    pub fn load(state_dir: &Path) -> Result<Self> {
        if let Some(token) = std::env::var(TOKEN_ENV)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        {
            validate_token(&token)?;
            return Ok(Self { token });
        }

        let path = state_dir.join(TOKEN_FILE);
        if path.is_file() {
            let token = std::fs::read_to_string(&path)
                .with_context(|| format!("read management token {}", path.display()))?
                .trim()
                .to_string();
            validate_token(&token)?;
            // Secret files must not be group/other readable. This also repairs
            // permissions left by an older manual installation.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                    .with_context(|| format!("secure management token {}", path.display()))?;
            }
            return Ok(Self { token });
        }

        let token = generate_token()?;
        write_token_file(&path, &token)?;
        Ok(Self { token })
    }

    /// Returns the token for internal HTTP clients (CLI). Callers must not log
    /// or print it.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Validates exactly one RFC 7235 Bearer Authorization header. Network
    /// allowlists remain a separate authorization layer for WireGuard sources.
    pub fn authenticate(&self, headers: &HeaderMap) -> Result<(), ApiError> {
        let mut values = headers.get_all(AUTHORIZATION).iter();
        let Some(value) = values.next() else {
            return Err(unauthorized());
        };
        if values.next().is_some() {
            return Err(unauthorized());
        }
        let value = value.to_str().map_err(|_| unauthorized())?;
        let Some((scheme, token)) = value.split_once(' ') else {
            return Err(unauthorized());
        };
        if !scheme.eq_ignore_ascii_case("bearer")
            || !constant_time_eq(token.as_bytes(), self.token.as_bytes())
        {
            return Err(unauthorized());
        }
        Ok(())
    }
}

fn unauthorized() -> ApiError {
    ApiError::new(
        401,
        "unauthorized",
        "missing or invalid Bearer token for the management API",
    )
}

fn validate_token(token: &str) -> Result<()> {
    if token.is_empty() {
        bail!("management token must not be empty");
    }
    if token.chars().any(char::is_whitespace) {
        bail!("management token must not contain whitespace");
    }
    Ok(())
}

fn generate_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).context("generate management API token")?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

fn write_token_file(path: &Path, token: &str) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    // Use a temporary file and atomic rename so a concurrent CLI invocation
    // never observes a partially written token.
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    use std::io::Write as _;
    temp.write_all(token.as_bytes())?;
    temp.write_all(b"\n")?;
    temp.as_file().sync_all()?;
    temp.persist(path)
        .map_err(|err| err.error)
        .with_context(|| format!("write management token {}", path.display()))?;
    Ok(())
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    // Length is public metadata; the comparison itself does not short-circuit
    // on the first differing byte.
    let mut difference = left.len() ^ right.len();
    let max_len = left.len().max(right.len());
    for index in 0..max_len {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        difference |= usize::from(a ^ b);
    }
    difference == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn accepts_only_the_configured_bearer_token() {
        let auth = ManagementAuth {
            token: "test-token".into(),
        };
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer test-token"));
        assert!(auth.authenticate(&headers).is_ok());

        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_static("Bearer wrong-token"),
        );
        assert_eq!(auth.authenticate(&headers).unwrap_err().status, 401);

        headers.remove(AUTHORIZATION);
        assert_eq!(auth.authenticate(&headers).unwrap_err().status, 401);
    }

    #[test]
    fn creates_a_private_stable_token_file() {
        let dir = tempfile::tempdir().unwrap();
        let first = ManagementAuth::load(dir.path()).unwrap();
        let second = ManagementAuth::load(dir.path()).unwrap();
        assert_eq!(first.token(), second.token());
        let path = dir.path().join(TOKEN_FILE);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}
