//! Release versions and the platform's release triple.

use semver::Version;

use super::UpdateError;
use super::github::REPO;

const LINUX_GNU_X86_64: &str = "x86_64-unknown-linux-gnu";
const LINUX_GNU_AARCH64: &str = "aarch64-unknown-linux-gnu";
const APPLE_DARWIN_X86_64: &str = "x86_64-apple-darwin";
const APPLE_DARWIN_AARCH64: &str = "aarch64-apple-darwin";

/// Release triple for this build's OS and CPU, matching the release workflow's asset names.
pub fn target_triple() -> Result<&'static str, UpdateError> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Ok(LINUX_GNU_X86_64),
        ("linux", "aarch64") => Ok(LINUX_GNU_AARCH64),
        ("macos", "x86_64") => Ok(APPLE_DARWIN_X86_64),
        ("macos", "aarch64") => Ok(APPLE_DARWIN_AARCH64),
        (os, arch) => Err(UpdateError::Unsupported(format!(
            "{os}/{arch}; download the release from https://github.com/{REPO}/releases/latest"
        ))),
    }
}

/// Parses a release tag such as `v0.1.0`; the leading `v` is optional.
fn parse_version(v: &str) -> Result<Version, UpdateError> {
    Version::parse(v.trim_start_matches('v'))
        .map_err(|e| UpdateError::Release(format!("bad version '{v}': {e}")))
}

/// True when `tag` is a newer version than `current`.
pub fn is_newer(tag: &str, current: &str) -> Result<bool, UpdateError> {
    Ok(parse_version(tag)? > parse_version(current)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(is_newer("v0.0.28", "0.0.27").unwrap());
        assert!(is_newer("v0.1.0", "0.0.27").unwrap());
        assert!(is_newer("v1.0.0", "1.0.0-rc.1").unwrap());
        assert!(!is_newer("v0.0.27", "0.0.27").unwrap());
        assert!(!is_newer("v0.0.9", "0.0.27").unwrap());
        assert!(is_newer("nightly", "0.0.27").is_err());
    }
}
