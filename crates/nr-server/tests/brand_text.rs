//! The command texts a user reads name the running product; the mode is fixed per process.

use std::process::Command;

fn run(busbar: bool, args: &[&str]) -> String {
    let home = tempfile::tempdir().expect("home");
    let mut command = Command::new(env!("CARGO_BIN_EXE_rs-router"));
    command.args(args).env_remove("BUSBAR_RUNTIME").env("HOME", home.path()).env("DATA_DIR", home.path().join("data"));
    if busbar {
        command.env("BUSBAR_RUNTIME", "1");
    }
    let out = command.output().expect("run the binary");
    String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
}

#[test]
fn connect_texts_name_the_running_product() {
    for (busbar, name, server) in [(false, "rs-router", "9router"), (true, "busbar", "Busbar")] {
        let help = run(busbar, &["connect", "--help"]);
        assert!(help.starts_with(&format!("{name} connect <server-url>")), "{help}");
        let missing = run(busbar, &["connect"]);
        assert!(missing.contains(&format!("{name} connect <server-url>")), "{missing}");
        let commands = run(busbar, &["--help"]);
        assert!(commands.contains(&format!("Point the local CLI tools at a {server} server")), "{commands}");
    }
}
