//! GitHub client: finds the latest release, downloads its asset and checks the digest.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use sha2::{Digest, Sha256};
use ureq::tls::{Certificate, TlsConfig};

use super::UpdateError;

pub const REPO: &str = "LeoBorai/dato";

const TIMEOUT: Duration = Duration::from_secs(60);
const MAX_RELEASE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_ASSET_BYTES: u64 = 256 * 1024 * 1024;
const USER_AGENT: &str = "dato-update";

/// The release asset for this system, as GitHub describes it.
#[derive(Debug, PartialEq, Eq)]
pub struct Asset {
    pub tag: String,
    pub name: String,
    pub url: String,
    /// Lowercase hex SHA-256 reported by GitHub.
    pub sha256: String,
}

/// Picks this system's asset out of the API's release JSON.
pub fn parse_release(body: &str, triple: &str) -> Result<Asset, UpdateError> {
    let release: Value =
        serde_json::from_str(body).map_err(|e| UpdateError::Release(e.to_string()))?;
    let tag = release
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or_else(|| UpdateError::Release("no tag_name".into()))?
        .to_string();
    let name = format!("dato-{tag}-{triple}.tar.gz");
    let asset = release
        .get("assets")
        .and_then(Value::as_array)
        .and_then(|a| a.iter().find(|a| a["name"].as_str() == Some(&name)))
        .ok_or_else(|| UpdateError::NoAsset {
            tag: tag.clone(),
            name: name.clone(),
        })?;
    let url = asset["browser_download_url"]
        .as_str()
        .ok_or_else(|| UpdateError::Release("asset has no browser_download_url".into()))?
        .to_string();
    let sha256 = asset["digest"]
        .as_str()
        .and_then(|d| d.strip_prefix("sha256:"))
        .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| UpdateError::NoDigest(name.clone()))?
        .to_ascii_lowercase();
    Ok(Asset {
        tag,
        name,
        url,
        sha256,
    })
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Fails unless `bytes` hash to `expected`.
pub fn verify(bytes: &[u8], expected: &str) -> Result<(), UpdateError> {
    let actual = sha256_hex(bytes);
    if actual == expected {
        Ok(())
    } else {
        Err(UpdateError::Mismatch {
            expected: expected.to_string(),
            actual,
        })
    }
}

fn agent() -> ureq::Agent {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let certs: Vec<Certificate<'static>> = rustls_native_certs::load_native_certs()
        .certs
        .iter()
        .map(|c| Certificate::from_der(c.as_ref()).to_owned())
        .collect();
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .https_only(true)
        .tls_config(
            TlsConfig::builder()
                .root_certs(certs.into())
                .unversioned_rustls_crypto_provider(provider)
                .build(),
        );
    ureq::Agent::new_with_config(config.build())
}

fn get_bytes(
    agent: &ureq::Agent,
    url: &str,
    accept: &str,
    limit: u64,
) -> Result<Vec<u8>, UpdateError> {
    let req_err = |e: ureq::Error| UpdateError::Request(e.to_string());
    let mut response = agent
        .get(url)
        .header("User-Agent", USER_AGENT)
        .header("Accept", accept)
        .call()
        .map_err(req_err)?;
    response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(req_err)
}

/// Client for the GitHub API and release downloads.
pub struct GitHub {
    agent: ureq::Agent,
}

impl GitHub {
    pub fn new() -> Self {
        Self { agent: agent() }
    }

    /// The latest release's asset for `triple`.
    pub fn latest(&self, triple: &str) -> Result<Asset, UpdateError> {
        let api = format!("https://api.github.com/repos/{REPO}/releases/latest");
        let body = get_bytes(
            &self.agent,
            &api,
            "application/vnd.github+json",
            MAX_RELEASE_BYTES,
        )?;
        let body = String::from_utf8(body).map_err(|e| UpdateError::Release(e.to_string()))?;
        parse_release(&body, triple)
    }

    /// Downloads the asset and returns its bytes only if they match GitHub's digest.
    pub fn download(&self, asset: &Asset) -> Result<Vec<u8>, UpdateError> {
        let bytes = get_bytes(
            &self.agent,
            &asset.url,
            "application/octet-stream",
            MAX_ASSET_BYTES,
        )?;
        verify(&bytes, &asset.sha256)?;
        Ok(bytes)
    }
}

impl Default for GitHub {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const TRIPLE: &str = "x86_64-unknown-linux-gnu";

    fn release(digest: Option<&str>) -> String {
        let mut asset = json!({
            "name": format!("dato-v0.2.0-{TRIPLE}.tar.gz"),
            "browser_download_url": "https://github.com/LeoBorai/dato/releases/download/v0.2.0/a.tar.gz",
        });
        if let Some(d) = digest {
            asset["digest"] = json!(d);
        }
        json!({
            "tag_name": "v0.2.0",
            "assets": [{"name": "other.zip", "digest": "sha256:00"}, asset],
        })
        .to_string()
    }

    #[test]
    fn parses_matching_asset() {
        let hash = "A".repeat(64);
        let asset = parse_release(&release(Some(&format!("sha256:{hash}"))), TRIPLE).unwrap();
        assert_eq!(asset.tag, "v0.2.0");
        assert_eq!(asset.name, format!("dato-v0.2.0-{TRIPLE}.tar.gz"));
        assert_eq!(asset.sha256, "a".repeat(64));
    }

    #[test]
    fn refuses_missing_or_malformed_digest() {
        for d in [None, Some("sha1:abc"), Some("sha256:xyz")] {
            assert!(matches!(
                parse_release(&release(d), TRIPLE),
                Err(UpdateError::NoDigest(_))
            ));
        }
    }

    #[test]
    fn reports_missing_asset() {
        let body = release(Some(&format!("sha256:{}", "a".repeat(64))));
        assert!(matches!(
            parse_release(&body, "aarch64-apple-darwin"),
            Err(UpdateError::NoAsset { .. })
        ));
    }

    #[test]
    fn verifies_checksum() {
        let data = b"hello";
        let good = sha256_hex(data);
        assert_eq!(
            good,
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        assert!(verify(data, &good).is_ok());
        assert!(matches!(
            verify(data, &"0".repeat(64)),
            Err(UpdateError::Mismatch { .. })
        ));
    }
}
