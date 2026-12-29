//! First start: copies a 9Router installation's data over, as Node Busbar does. The original is
//! never written to, and nothing Busbar already has is overwritten.

use std::path::Path;

use anyhow::Context;
use rusqlite::{Connection, OpenFlags};

/// Runs only for the default data directory, before anything is created in it.
pub fn import_on_first_start(config: &busbar_core::config::Config) {
    if config.data_dir != busbar_core::config::default_data_dir() {
        return;
    }
    let source = busbar_core::config::legacy_data_dir();
    if let Err(error) = import_9router_data(&source, &config.data_dir) {
        eprintln!("could not copy the 9Router data into {}: {error:#}", config.data_dir.display());
    }
}

/// Stops a start whose import failed: the empty database it would create counts as Busbar's own from
/// then on, and the 9Router data would never be copied.
pub fn refuse_to_start_empty(config: &busbar_core::config::Config) -> anyhow::Result<()> {
    if config.data_dir != busbar_core::config::default_data_dir() || config.database.is_some() {
        return Ok(());
    }
    refuse_without_import(&busbar_core::config::legacy_data_dir(), &config.data_dir)
}

fn refuse_without_import(source: &Path, data_dir: &Path) -> anyhow::Result<()> {
    let original = source.join("db").join("data.sqlite");
    anyhow::ensure!(
        data_dir.join("db").join("data.sqlite").exists() || !original.exists(),
        "{} was not copied into {}, see the message above. Fix that and start again; to start with no data, move {} away first",
        original.display(),
        data_dir.display(),
        source.display(),
    );
    Ok(())
}

fn import_9router_data(source: &Path, data_dir: &Path) -> anyhow::Result<()> {
    let target = data_dir.join("db");
    if target.join("data.sqlite").exists() || !source.is_dir() {
        return Ok(());
    }
    // It holds keys: nobody else may read it, not even while the copy runs.
    let created = !data_dir.exists();
    std::fs::create_dir_all(data_dir)?;
    if created {
        busbar_core::platform::restrict_to_user(data_dir);
    }
    copy_missing(source, data_dir, true)?;
    let original = source.join("db").join("data.sqlite");
    if !original.exists() {
        return Ok(());
    }
    // A new database beside a log that belongs to another one is a broken database.
    if ["data.sqlite-wal", "data.sqlite-shm"].iter().any(|name| target.join(name).exists()) {
        eprintln!("9Router database not copied: {} holds files of another database", target.display());
        return Ok(());
    }
    std::fs::create_dir_all(&target)?;
    // Its own name: two first starts must not write into one file.
    let staged = target.join(format!("data.sqlite.importing-{}", std::process::id()));
    snapshot(&original, &staged)?;
    busbar_core::platform::restrict_to_user(&staged);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o600))?;
    }
    install(&staged, &target.join("data.sqlite"))?;
    Ok(())
}

/// Puts the finished `staged` file at `path` unless something is there by now: a second first start
/// may have installed its own, and may already be writing to it.
fn install(staged: &Path, path: &Path) -> std::io::Result<()> {
    let result = match std::fs::hard_link(staged, path) {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
            // No hard links on this filesystem: one installer at a time.
            let lock = beside(path, ".lock");
            std::fs::OpenOptions::new().write(true).create_new(true).open(&lock).and_then(|_| {
                let moved = if path.exists() { Ok(()) } else { std::fs::rename(staged, path) };
                let _ = std::fs::remove_file(&lock);
                moved
            })
        }
        _ => Ok(()),
    };
    let _ = std::fs::remove_file(staged);
    result
}

/// One consistent image of `original`, committed log included, written to `staged`.
fn snapshot(original: &Path, staged: &Path) -> anyhow::Result<()> {
    let into = |database: &Connection| {
        // Left by a start that stopped half way.
        let _ = std::fs::remove_file(staged);
        database.execute("VACUUM INTO ?1", [staged.to_string_lossy().as_ref()])
    };
    // The index file is there while a 9Router has the database open: read beside it.
    if beside(original, "-shm").exists()
        && Connection::open_with_flags(original, OpenFlags::SQLITE_OPEN_READ_ONLY).and_then(|database| into(&database)).is_ok()
    {
        return Ok(());
    }
    // Nobody has it open (or its index is stale): SQLite would have to write beside the original,
    // so it works on a copy.
    let scratch = beside(staged, ".scratch");
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch)?;
    let copy = scratch.join("data.sqlite");
    let result = (|| {
        std::fs::copy(original, &copy)?;
        for suffix in ["-wal", "-journal"] {
            if beside(original, suffix).exists() {
                std::fs::copy(beside(original, suffix), beside(&copy, suffix))?;
            }
        }
        into(&Connection::open(&copy)?).with_context(|| format!("copy {}", original.display()))?;
        anyhow::Ok(())
    })();
    let _ = std::fs::remove_dir_all(&scratch);
    if result.is_err() {
        let _ = std::fs::remove_file(staged);
    }
    result
}

fn beside(database: &Path, suffix: &str) -> std::path::PathBuf {
    let mut path = database.as_os_str().to_owned();
    path.push(suffix);
    path.into()
}

/// Regular files and folders only: links could point back into the original, and the pid files and
/// sockets of a running 9Router are not data. The database is not copied here.
fn copy_missing(from: &Path, to: &Path, top: bool) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let kind = entry.file_type()?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if kind.is_dir() {
            copy_missing(&entry.path(), &target, top && name == "db")?;
        } else if kind.is_file()
            && !target.exists()
            && !name.ends_with(".pid")
            && !(top && from.ends_with("db") && name.starts_with("data.sqlite"))
        {
            // A half written file would be kept for good: it lands under its name when complete.
            let staged = beside(&target, &format!(".importing-{}", std::process::id()));
            std::fs::copy(entry.path(), &staged)?;
            install(&staged, &target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn homes() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let home = tempfile::tempdir().unwrap();
        let (old, new) = (home.path().join(".9router"), home.path().join(".busbar"));
        fs::create_dir_all(old.join("db")).unwrap();
        (home, old, new)
    }

    fn rows(database: &Path) -> Vec<i64> {
        let database = Connection::open(database).unwrap();
        let mut query = database.prepare("SELECT v FROM t ORDER BY v").unwrap();
        query.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
    }

    /// A 9Router that is still running, with a row only its log holds.
    fn running(old: &Path) -> Connection {
        let database = Connection::open(old.join("db/data.sqlite")).unwrap();
        database
            .execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; CREATE TABLE t(v); INSERT INTO t VALUES (7);")
            .unwrap();
        database
    }

    #[test]
    fn rows_still_in_the_log_arrive_and_the_original_is_not_written() {
        let (_home, old, new) = homes();
        let writer = running(&old);
        fs::write(old.join("jwt-secret"), "old secret").unwrap();
        fs::write(old.join("server.pid"), "1").unwrap();
        fs::create_dir_all(&new).unwrap();
        fs::write(new.join("port.json"), "mine").unwrap();
        fs::write(old.join("port.json"), "theirs").unwrap();
        let before = (fs::read(old.join("db/data.sqlite")).unwrap(), fs::read(old.join("db/data.sqlite-wal")).unwrap());

        import_9router_data(&old, &new).unwrap();

        assert_eq!(rows(&new.join("db/data.sqlite")), [7]);
        assert_eq!(fs::read_to_string(new.join("jwt-secret")).unwrap(), "old secret");
        assert_eq!(fs::read_to_string(new.join("port.json")).unwrap(), "mine");
        assert!(!new.join("server.pid").exists());
        assert_eq!((fs::read(old.join("db/data.sqlite")).unwrap(), fs::read(old.join("db/data.sqlite-wal")).unwrap()), before);
        // Once Busbar has a database nothing is copied again.
        writer.execute("INSERT INTO t VALUES (8)", []).unwrap();
        import_9router_data(&old, &new).unwrap();
        assert_eq!(rows(&new.join("db/data.sqlite")), [7]);
    }

    #[test]
    fn a_database_left_with_its_log_by_a_crash_arrives_complete() {
        let (_home, old, new) = homes();
        let writer = running(&old);
        // What a killed process leaves: database and log, no index.
        let stopped = old.with_file_name("stopped");
        fs::create_dir_all(stopped.join("db")).unwrap();
        for name in ["data.sqlite", "data.sqlite-wal"] {
            fs::copy(old.join("db").join(name), stopped.join("db").join(name)).unwrap();
        }
        drop(writer);
        import_9router_data(&stopped, &new).unwrap();
        assert_eq!(rows(&new.join("db/data.sqlite")), [7]);
        assert!(!stopped.join("db/data.sqlite-shm").exists());
    }

    #[test]
    fn a_log_already_in_the_target_stays_and_no_database_is_put_beside_it() {
        let (_home, old, new) = homes();
        let _writer = running(&old);
        fs::create_dir_all(new.join("db")).unwrap();
        fs::write(new.join("db/data.sqlite-wal"), "someone else's").unwrap();
        import_9router_data(&old, &new).unwrap();
        assert!(!new.join("db/data.sqlite").exists());
        assert_eq!(fs::read_to_string(new.join("db/data.sqlite-wal")).unwrap(), "someone else's");
    }

    #[test]
    fn a_target_that_appears_before_the_install_is_kept() {
        let home = tempfile::tempdir().unwrap();
        let (staged, database) = (home.path().join("staged"), home.path().join("data.sqlite"));
        fs::write(&staged, "mine").unwrap();
        fs::write(&database, "the other start's").unwrap();
        install(&staged, &database).unwrap();
        assert_eq!(fs::read_to_string(&database).unwrap(), "the other start's");
        assert!(!staged.exists());
    }

    #[test]
    fn a_copy_that_fails_leaves_no_database_and_the_next_start_tries_again() {
        let (_home, old, new) = homes();
        fs::write(old.join("db/data.sqlite"), "not a database").unwrap();
        assert!(import_9router_data(&old, &new).is_err());
        assert!(!new.join("db/data.sqlite").exists());
        // The server would create an empty one, which ends the tries.
        let refusal = refuse_without_import(&old, &new).unwrap_err().to_string();
        assert!(refusal.contains("was not copied"), "{refusal}");

        fs::remove_file(old.join("db/data.sqlite")).unwrap();
        // A staging file a crash left behind is no obstacle.
        fs::write(new.join("db/data.sqlite.importing"), "half").unwrap();
        drop(running(&old));
        import_9router_data(&old, &new).unwrap();
        assert_eq!(rows(&new.join("db/data.sqlite")), [7]);
        refuse_without_import(&old, &new).unwrap();
        refuse_without_import(&old.join("none"), &new.join("none")).unwrap();
    }
}
