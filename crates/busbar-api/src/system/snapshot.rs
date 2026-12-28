use std::{
    fs::{self, OpenOptions},
    io::Write as _,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};

use chrono::{NaiveDateTime, Utc};
use serde::{Serialize, de::{Deserializer as _, IgnoredAny, MapAccess, Visitor}};

pub static LOCK: LazyLock<Arc<tokio::sync::Mutex<()>>> =
    LazyLock::new(|| Arc::new(tokio::sync::Mutex::new(())));

const SNAPSHOT_TIME: &str = "%Y%m%dT%H%M%S%.f";

#[derive(Clone)]
pub(crate) struct SnapshotFile {
    pub(crate) name: String,
    pub(crate) sequence: u64,
}

/// Go `writeSnapshotLocked`: list this kind, then publish one new file stamped with the current
/// UTC time. The caller holds [`LOCK`] when writers can race.
pub fn write_snapshot(
    directory: &Path,
    prefix: &str,
    payload: &impl Serialize,
    keep: usize,
) -> Result<PathBuf, String> {
    if !matches!(prefix, "busbar-daily-" | "busbar-safety-") {
        return Err("invalid snapshot prefix".to_owned());
    }
    fs::create_dir_all(directory).map_err(|_| "snapshot directory creation failed".to_owned())?;
    let body = serde_json::to_vec(payload).map_err(|_| "snapshot encoding failed".to_owned())?;
    let files = list_snapshots(directory, prefix)?;
    let stamp = Utc::now().format("%Y%m%dT%H%M%S%.9f").to_string();
    create_snapshot(directory, prefix, &files, keep, &body, &stamp, &mut |staged, path| {
        fs::hard_link(staged, path)
    })
}

/// Go `createSnapshot`: stage `body` in a 0600 file, publish it under `stamp` through `link`
/// (which, unlike a rename, cannot replace another writer's snapshot), prune this kind to `keep`,
/// and report the path only while it still names the staged file. `files` is the caller's
/// directory listing, which may be stale when independent gateways share the directory.
pub(crate) fn create_snapshot(
    directory: &Path,
    prefix: &str,
    files: &[SnapshotFile],
    keep: usize,
    body: &[u8],
    stamp: &str,
    link: &mut dyn FnMut(&Path, &Path) -> std::io::Result<()>,
) -> Result<PathBuf, String> {
    let mut sequence = next_sequence(files, prefix, stamp)?;
    let staged = directory.join(format!(".snapshot-{}", uuid::Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&staged)
        .map_err(|_| "snapshot staging file creation failed".to_owned())?;
    busbar_core::platform::restrict_to_user(&staged);
    let result = (|| {
        file.write_all(body)
            .map_err(|_| "snapshot write failed".to_owned())?;
        file.sync_all()
            .map_err(|_| "snapshot sync failed".to_owned())?;
        drop(file);

        let published = loop {
            let suffix = if sequence == 0 {
                String::new()
            } else {
                format!("_{sequence:020}")
            };
            let path = directory.join(format!("{prefix}{stamp}{suffix}.json"));
            match link(&staged, &path) {
                Ok(()) => break path,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    sequence = sequence
                        .checked_add(1)
                        .ok_or_else(|| "snapshot sequence exhausted".to_owned())?;
                }
                Err(error) => return Err(format!("snapshot publish failed: {}", error.kind())),
            }
        };
        if let Err(error) = prune(directory, prefix, keep) {
            tracing::warn!(error = %error, "snapshot pruning failed");
        }
        let staged_metadata = fs::metadata(&staged)
            .map_err(|_| "snapshot staging file metadata failed".to_owned())?;
        let published_metadata = fs::symlink_metadata(&published)
            .map_err(|_| "published snapshot was pruned".to_owned())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if (staged_metadata.dev(), staged_metadata.ino())
                != (published_metadata.dev(), published_metadata.ino())
            {
                return Err("published snapshot was replaced during pruning".to_owned());
            }
        }
        #[cfg(not(unix))]
        if staged_metadata.len() != published_metadata.len() {
            return Err("published snapshot was replaced during pruning".to_owned());
        }
        Ok(published)
    })();
    let cleanup = fs::remove_file(&staged);
    if let Err(error) = cleanup
        && result.is_ok()
    {
        tracing::warn!(error = %error, "staged snapshot cleanup failed");
    }
    result
}

pub(crate) fn list_snapshots(directory: &Path, prefix: &str) -> Result<Vec<SnapshotFile>, String> {
    let entries = fs::read_dir(directory).map_err(|_| "snapshot directory read failed".to_owned())?;
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|_| "snapshot directory read failed".to_owned())?;
        if !entry
            .file_type()
            .map_err(|_| "snapshot file metadata failed".to_owned())?
            .is_file()
        {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Some(sequence) = snapshot_sequence(&name, prefix) else {
            continue;
        };
        files.push(SnapshotFile { name, sequence });
    }
    files.sort_by(|left, right| left.sequence.cmp(&right.sequence).then_with(|| left.name.cmp(&right.name)));
    Ok(files)
}

pub fn snapshot_sequence(name: &str, prefix: &str) -> Option<u64> {
    let name = name.strip_prefix(prefix)?.strip_suffix(".json")?;
    let (stamp, sequence) = match name.split_once('_') {
        Some((stamp, suffix)) if suffix.len() == 20 && suffix.bytes().all(|byte| byte.is_ascii_digit()) => {
            (stamp, suffix.parse().ok()?)
        }
        Some(_) => return None,
        None => (name, 0),
    };
    if stamp.len() != 25
        || !stamp.bytes().enumerate().all(|(index, byte)| match index {
            8 => byte == b'T',
            15 => byte == b'.',
            _ => byte.is_ascii_digit(),
        })
        || NaiveDateTime::parse_from_str(stamp, SNAPSHOT_TIME).is_err()
    {
        return None;
    }
    Some(sequence)
}

fn next_sequence(files: &[SnapshotFile], prefix: &str, stamp: &str) -> Result<u64, String> {
    let Some(last) = files.last() else {
        return Ok(0);
    };
    if last.sequence != 0 {
        return last
            .sequence
            .checked_add(1)
            .ok_or_else(|| "snapshot sequence exhausted".to_owned());
    }
    let latest_stamp = last
        .name
        .strip_prefix(prefix)
        .and_then(|name| name.split('_').next())
        .unwrap_or_default();
    Ok(u64::from(latest_stamp >= stamp))
}

fn prune(directory: &Path, prefix: &str, keep: usize) -> Result<(), String> {
    if keep == 0 {
        return Ok(());
    }
    let files = list_snapshots(directory, prefix)?;
    let mut remaining = keep;
    let mut cut = files.len();
    while cut > 0 && remaining > 0 {
        cut -= 1;
        if is_complete(&directory.join(&files[cut].name)) {
            remaining -= 1;
        }
    }
    for file in files.iter().take(cut) {
        fs::remove_file(directory.join(&file.name))
            .map_err(|_| "old snapshot removal failed".to_owned())?;
    }
    Ok(())
}

pub fn is_complete(path: &Path) -> bool {
    struct ObjectVisitor;

    impl<'de> Visitor<'de> for ObjectVisitor {
        type Value = ();

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a JSON object")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok(())
        }
    }

    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    let mut deserializer = serde_json::Deserializer::from_reader(file);
    match deserializer.deserialize_map(ObjectVisitor) {
        Ok(()) => deserializer.end().is_ok(),
        Err(_) => false,
    }
}
