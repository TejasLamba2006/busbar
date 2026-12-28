//! Replace a file through a temp file in the same directory, so a failure before the
//! rename leaves the previous content intact (Go `internal/atomicfile`).

use std::{
    fs,
    io::{self, Write},
    path::Path,
};

#[derive(Debug, thiserror::Error)]
#[error("atomicfile: write failed: {0}")]
pub struct WriteFailed(pub String);

/// Default mode for a new credential file (Go `constants.FilePermKey`).
pub const FILE_PERM_KEY: u32 = 0o600;

/// Writes `content` to `path`. `perm` (0 = owner-only) applies to a new file; an
/// existing file keeps its mode. A missing parent is created 0700.
pub fn write_file(path: &Path, content: &[u8], perm: u32) -> Result<(), WriteFailed> {
    if path.as_os_str().is_empty() {
        return Err(WriteFailed("empty path".into()));
    }
    let fail = |what: &str, e: io::Error| WriteFailed(format!("{what} {}: {e}", path.display()));
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    create_private_dir(dir).map_err(|e| fail("create parent of", e))?;
    let perm = match fs::metadata(path) {
        Ok(m) => mode_of(&m),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if perm == 0 {
                FILE_PERM_KEY
            } else {
                perm
            }
        }
        Err(e) => return Err(fail("stat", e)),
    };
    let base = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut tmp = tempfile::Builder::new()
        .prefix(&format!(".tmp-{base}-"))
        .tempfile_in(dir)
        .map_err(|e| fail("create temp for", e))?;
    tmp.write_all(content)
        .map_err(|e| fail("write temp for", e))?;
    tmp.as_file()
        .sync_all()
        .map_err(|e| fail("sync temp for", e))?;
    set_mode(tmp.as_file(), perm).map_err(|e| fail("chmod temp for", e))?;
    if perm & 0o077 == 0 {
        crate::platform::restrict_to_user(tmp.path());
    }
    tmp.persist(path)
        .map_err(|e| fail("rename onto", e.error))?;
    sync_dir(dir);
    Ok(())
}

fn create_private_dir(dir: &Path) -> io::Result<()> {
    if dir.exists() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)?;
        crate::platform::restrict_to_user(dir);
        Ok(())
    }
}

#[cfg(unix)]
fn mode_of(m: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    m.permissions().mode() & 0o777
}
#[cfg(not(unix))]
fn mode_of(_: &fs::Metadata) -> u32 {
    FILE_PERM_KEY
}

#[cfg(unix)]
fn set_mode(f: &fs::File, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    f.set_permissions(fs::Permissions::from_mode(mode))
}
#[cfg(not(unix))]
fn set_mode(_: &fs::File, _: u32) -> io::Result<()> {
    Ok(())
}

/// Best effort: a filesystem that cannot sync a directory has nothing more to give.
fn sync_dir(dir: &Path) {
    if let Ok(f) = fs::File::open(dir) {
        let _ = f.sync_all();
    }
}
