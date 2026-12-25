//! `dato update`: replaces the running binary with the latest GitHub release.
//!
//! Nothing runs unless the user types the command: no background version check, no telemetry.
//! The release's SHA-256 comes from the GitHub API (the asset `digest`), is shown to the user
//! with a link to the asset, and must be confirmed before anything is downloaded. The download
//! is hashed and compared with that digest before the binary is touched.

mod github;
mod install;
mod version;

use std::io::{self, BufRead, IsTerminal, Write};

use thiserror::Error;

use self::github::{Asset, GitHub};
use self::install::install;
use self::version::{is_newer, target_triple};

#[derive(Debug, Error)]
pub enum UpdateError {
    #[error("unsupported platform: {0}")]
    Unsupported(String),
    #[error("cannot reach GitHub: {0}")]
    Request(String),
    #[error("unexpected release data from GitHub: {0}")]
    Release(String),
    #[error("release {tag} has no asset named {name}")]
    NoAsset { tag: String, name: String },
    #[error("GitHub published no sha256 digest for {0}; refusing to update")]
    NoDigest(String),
    #[error("checksum mismatch: GitHub says {expected}, the download is {actual}")]
    Mismatch { expected: String, actual: String },
    #[error("a terminal is needed to confirm the update")]
    NotInteractive,
    #[error("the archive has no `dato` binary")]
    NoBinary,
    #[error("cannot replace the binary: {0}")]
    Replace(String),
}

/// Shows what will be installed and asks. Anything but `y`/`yes` declines.
fn confirm(asset: &Asset, current: &str, input: &mut dyn BufRead, out: &mut dyn Write) -> bool {
    let _ = writeln!(
        out,
        "Update dato {current} -> {tag}\n\n  asset   {name}\n  sha256  {sha}\n  link    {url}\n\n\
         The sha256 above is the one GitHub reports for the asset. Open the link to check it \
         yourself.",
        tag = asset.tag,
        name = asset.name,
        sha = asset.sha256,
        url = asset.url,
    );
    let _ = write!(out, "Download, verify and install? [y/N] ");
    let _ = out.flush();
    let mut line = String::new();
    input.read_line(&mut line).is_ok()
        && matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// Runs `dato update`. Returns the message to print on success.
pub fn run() -> Result<String, UpdateError> {
    let current = env!("CARGO_PKG_VERSION");
    let github = GitHub::new();
    let asset = github.latest(target_triple()?)?;

    if !is_newer(&asset.tag, current)? {
        return Ok(format!("dato {current} is up to date"));
    }

    if !io::stdin().is_terminal() {
        return Err(UpdateError::NotInteractive);
    }

    if !confirm(&asset, current, &mut io::stdin().lock(), &mut io::stderr()) {
        return Ok("update cancelled".into());
    }

    eprintln!("downloading {}", asset.name);

    let archive = github.download(&asset)?;
    let exe = install(&archive)?;

    Ok(format!(
        "updated dato {current} -> {} ({})",
        asset.tag,
        exe.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset() -> Asset {
        Asset {
            tag: "v0.2.0".into(),
            name: "n.tar.gz".into(),
            url: "https://example.test/n.tar.gz".into(),
            sha256: "a".repeat(64),
        }
    }

    #[test]
    fn prompt_shows_digest_and_link_and_defaults_to_no() {
        for (answer, expected) in [
            ("y\n", true),
            ("YES\n", true),
            ("\n", false),
            ("n\n", false),
            ("", false),
        ] {
            let mut out = Vec::new();
            let got = confirm(&asset(), "0.1.0", &mut answer.as_bytes(), &mut out);
            assert_eq!(got, expected, "answer {answer:?}");
            let shown = String::from_utf8(out).unwrap();
            assert!(shown.contains(&"a".repeat(64)));
            assert!(shown.contains("https://example.test/n.tar.gz"));
        }
    }
}
