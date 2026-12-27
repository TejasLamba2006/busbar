//! A daemon started on another port than the configured one, driven through the real binary.

use std::{net::TcpListener, path::Path, process::Command};

fn busbar(home: &Path, configured: u16, args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_rs-router"))
        .args(args)
        .env("BUSBAR_RUNTIME", "1")
        .env("HOME", home)
        .env("DATA_DIR", home.join("data"))
        .env("HOST", "127.0.0.1")
        .env("PORT", configured.to_string())
        .output()
        .expect("run the binary");
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    (out.status.success(), text)
}

struct StopOnDrop<'a>(&'a Path, u16);
impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        busbar(self.0, self.1, &["stop"]);
    }
}

#[test]
fn commands_find_the_daemon_on_the_port_it_was_started_with() {
    let home = tempfile::tempdir().expect("home");
    let home = home.path();
    let sockets = [(); 2].map(|()| TcpListener::bind("127.0.0.1:0").expect("free port"));
    let [configured, typed] = sockets.map(|socket| socket.local_addr().expect("address").port());
    let _cleanup = StopOnDrop(home, configured);

    let (ok, text) = busbar(home, configured, &["--port", &typed.to_string(), "start"]);
    assert!(ok, "{text}");

    let (_, status) = busbar(home, configured, &["status"]);
    assert!(status.contains(&format!("http://127.0.0.1:{typed}")), "{status}");

    // A second server on the same data directory would fight the first over the database.
    let (_, again) = busbar(home, configured, &["start"]);
    assert!(!again.contains("started in background"), "{again}");
    assert!(TcpListener::bind(("127.0.0.1", configured)).is_ok(), "a second server is listening");

    // A graceful stop goes through the shutdown endpoint, so it has to reach the real port.
    let (ok, stopped) = busbar(home, configured, &["stop"]);
    assert!(ok && stopped.contains("stopped"), "{stopped}");
    assert!(TcpListener::bind(("127.0.0.1", typed)).is_ok(), "the daemon still listens");

    // A restart takes the configured port again.
    let (ok, text) = busbar(home, configured, &["--port", &typed.to_string(), "start"]);
    assert!(ok, "{text}");
    let (ok, restarted) = busbar(home, configured, &["restart"]);
    assert!(ok && restarted.contains(&format!(":{configured}")), "{restarted}");
    assert!(TcpListener::bind(("127.0.0.1", typed)).is_ok(), "the old daemon still listens");
}
