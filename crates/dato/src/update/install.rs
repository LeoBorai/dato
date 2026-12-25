//! Installs a verified release archive over the running binary.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;

use super::UpdateError;

/// Extracts `dato` from the verified `.tar.gz` and replaces the running executable with it.
/// Returns the path that was replaced.
pub fn install(archive: &[u8]) -> Result<PathBuf, UpdateError> {
    let binary = extract_binary(archive)?;
    let exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(|e| UpdateError::Replace(e.to_string()))?;

    replace_binary(&exe, &binary)?;

    Ok(exe)
}

/// The `dato` executable inside the release archive (`<name>/dato`).
fn extract_binary(targz: &[u8]) -> Result<Vec<u8>, UpdateError> {
    let mut archive = tar::Archive::new(GzDecoder::new(targz));
    let entries = archive
        .entries()
        .map_err(|e| UpdateError::Release(format!("bad archive: {e}")))?;

    for entry in entries {
        let mut entry = entry.map_err(|e| UpdateError::Release(format!("bad archive: {e}")))?;
        let is_binary = entry.header().entry_type().is_file()
            && entry
                .path()
                .ok()
                .and_then(|p| p.file_name().map(|n| n == "dato"))
                .unwrap_or(false);
        if is_binary {
            let mut out = Vec::new();
            entry
                .read_to_end(&mut out)
                .map_err(|e| UpdateError::Release(format!("bad archive: {e}")))?;
            return Ok(out);
        }
    }

    Err(UpdateError::NoBinary)
}

/// Writes `binary` beside `target`, then renames it over `target`, so a failure never leaves a
/// partial executable behind.
fn replace_binary(target: &Path, binary: &[u8]) -> Result<(), UpdateError> {
    let fail = |e: io::Error| UpdateError::Replace(format!("{}: {e}", target.display()));
    let dir = target.parent().unwrap_or(Path::new("."));
    let mut staged = tempfile::Builder::new()
        .prefix(".dato-update-")
        .tempfile_in(dir)
        .map_err(fail)?;
    staged.write_all(binary).map_err(fail)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(staged.path(), std::fs::Permissions::from_mode(0o755))
            .map_err(fail)?;
    }
    staged.persist(target).map_err(|e| fail(e.error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targz(name: &str, data: &[u8]) -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        tar.append_data(&mut header, name, data).unwrap();
        let raw = tar.into_inner().unwrap();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&raw).unwrap();
        gz.finish().unwrap()
    }

    #[test]
    fn extracts_binary() {
        let archive = targz("dato-v0.2.0-x/dato", b"BIN");
        assert_eq!(extract_binary(&archive).unwrap(), b"BIN");
        let no_bin = targz("dato-v0.2.0-x/README.md", b"doc");
        assert!(matches!(
            extract_binary(&no_bin),
            Err(UpdateError::NoBinary)
        ));
    }

    #[test]
    fn replaces_binary() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("dato");
        std::fs::write(&target, b"old").unwrap();
        replace_binary(&target, b"new").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
