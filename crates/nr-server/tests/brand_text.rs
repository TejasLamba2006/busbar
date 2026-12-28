//! The command texts a user reads name the product.

use std::process::Command;

fn run(args: &[&str]) -> String {
    let home = tempfile::tempdir().expect("home");
    let mut command = Command::new(env!("CARGO_BIN_EXE_busbar"));
    command.args(args).env("HOME", home.path()).env("DATA_DIR", home.path().join("data"));
    let out = command.output().expect("run the binary");
    String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
}

#[test]
fn connect_texts_name_busbar() {
    let help = run(&["connect", "--help"]);
    assert!(help.starts_with("busbar connect <server-url>"), "{help}");
    let missing = run(&["connect"]);
    assert!(missing.contains("busbar connect <server-url>"), "{missing}");
    let commands = run(&["--help"]);
    assert!(commands.contains("Point the local CLI tools at a Busbar server"), "{commands}");
}
