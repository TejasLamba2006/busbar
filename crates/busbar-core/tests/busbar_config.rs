//! Port and data directory, over an explicit environment.

use std::collections::HashMap;

use busbar_core::config::{Config, EnvSource, write_port_file};

fn config(env: &[(&str, &str)]) -> Config {
    let env: HashMap<String, String> = env.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect();
    Config::from_source(&EnvSource::new(move |k| env.get(k).cloned(), HashMap::new()), &[])
}

#[test]
fn busbar_uses_its_data_dir_and_the_saved_port_and_an_explicit_value_wins() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_str().unwrap();

    assert_eq!(config(&[("DATA_DIR", data)]).port, 20128);
    write_port_file(dir.path(), 4321).unwrap();
    assert_eq!(config(&[("DATA_DIR", data)]).port, 4321);
    assert_eq!(config(&[("DATA_DIR", data), ("PORT", "5000")]).port, 5000);

    // Windows keeps them in %APPDATA% without the leading dot.
    let dot = if cfg!(windows) { "" } else { "." };
    assert!(config(&[]).data_dir.ends_with(format!("{dot}busbar")));
}
