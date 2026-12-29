//! What a user of Busbar 1.x (Node) meets on the first start after an npm update, through the real binary.

use std::{
    fs,
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

fn command(home: &Path, port: u16, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_busbar"));
    command
        .args(args)
        .env("HOME", home)
        .env("APPDATA", home)
        .env_remove("DATA_DIR")
        .env("HOST", "127.0.0.1")
        .env("PORT", port.to_string())
        .stdin(Stdio::null());
    command
}

fn busbar(home: &Path, port: u16, args: &[&str]) -> (bool, String) {
    let out = command(home, port, args).output().expect("run the binary");
    let text =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    (out.status.success(), text)
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|socket| socket.local_addr())
        .expect("free port")
        .port()
}

/// Where Busbar 1.x writes `launcher.pid`, and what it copied its data from.
fn legacy_dir(home: &Path) -> std::path::PathBuf {
    home.join(if cfg!(windows) { "9router" } else { ".9router" })
}

struct NodeServer {
    child: Child,
    _data: tempfile::TempDir,
}

impl NodeServer {
    /// A running server with the record of a 1.x launcher. This binary stands in for `node`, which
    /// a machine that builds Busbar need not have.
    fn start(home: &Path, port: u16) -> Self {
        let data = tempfile::tempdir().expect("data directory");
        let child = command(home, port, &["serve"])
            .env("DATA_DIR", data.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the stand-in");
        for _ in 0..200 {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let server = Self { child, _data: data };
        server.record(home, port, "busbar");
        server
    }

    fn record(&self, home: &Path, port: u16, exe: &str) {
        fs::create_dir_all(legacy_dir(home)).expect("legacy directory");
        let record = serde_json::json!({"cliPid": self.child.id(), "serverPid": null, "port": port, "exe": exe});
        fs::write(legacy_dir(home).join("launcher.pid"), record.to_string())
            .expect("launcher record");
    }

    fn runs(&mut self) -> bool {
        self.child.try_wait().expect("child status").is_none()
    }
}

impl Drop for NodeServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct StopOnDrop<'a>(&'a Path, u16);
impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        busbar(self.0, self.1, &["stop"]);
    }
}

#[test]
fn start_replaces_a_node_server_that_still_runs() {
    let home = tempfile::tempdir().expect("home");
    let port = free_port();
    let _cleanup = StopOnDrop(home.path(), port);
    let mut node = NodeServer::start(home.path(), port);

    let (ok, text) = busbar(home.path(), port, &["start"]);
    assert!(ok && text.contains("started in background"), "{text}");
    assert!(!node.runs(), "the old server still runs");
}

#[test]
fn stop_ends_a_node_server_and_spares_every_other_program() {
    let home = tempfile::tempdir().expect("home");
    let port = free_port();
    let mut node = NodeServer::start(home.path(), port);

    // The pid now belongs to something else, or the record is about another port.
    for (recorded, exe) in [(port, "node"), (port.wrapping_add(1), "busbar")] {
        node.record(home.path(), recorded, exe);
        let (_, text) = busbar(home.path(), port, &["stop"]);
        assert!(text.contains("not running") && node.runs(), "{text}");
    }

    node.record(home.path(), port, "busbar");
    let (ok, text) = busbar(home.path(), port, &["stop"]);
    assert!(ok && text.contains("stopped (pid"), "{text}");
    assert!(!node.runs(), "the old server still runs");
}

#[test]
fn a_9router_database_that_cannot_be_copied_stops_the_start() {
    let home = tempfile::tempdir().expect("home");
    let original = legacy_dir(home.path()).join("db/data.sqlite");
    fs::create_dir_all(original.parent().unwrap()).unwrap();
    fs::write(&original, "damaged, or not readable for this user").unwrap();

    let mut server = command(home.path(), free_port(), &["serve"])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let ended = (0..100).find_map(|_| {
        std::thread::sleep(Duration::from_millis(50));
        server.try_wait().unwrap()
    });
    let _ = server.kill();
    let text = String::from_utf8(server.wait_with_output().unwrap().stderr).unwrap();
    assert!(
        ended.is_some_and(|status| !status.success()),
        "it serves an empty database: {text}"
    );
    assert!(text.contains("was not copied"), "{text}");
    let database = home
        .path()
        .join(if cfg!(windows) { "busbar" } else { ".busbar" })
        .join("db/data.sqlite");
    assert!(!database.exists(), "the next start would not try again");
}

#[test]
fn a_start_that_cannot_back_up_the_database_says_why() {
    let home = tempfile::tempdir().expect("home");
    let database = home
        .path()
        .join(if cfg!(windows) { "busbar" } else { ".busbar" })
        .join("db/data.sqlite");
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    fs::write(&database, "damaged ".repeat(200)).unwrap();

    let (ok, text) = busbar(home.path(), free_port(), &["serve"]);
    assert!(
        !ok && text.contains("back up") && text.contains("file is not a database"),
        "{text}"
    );
}
