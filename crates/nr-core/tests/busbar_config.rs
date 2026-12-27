//! Port and data directory as Busbar, over an explicit environment.

use std::collections::HashMap;

use nr_core::config::{Config, EnvSource, write_port_file};

fn config(env: &[(&str, &str)], busbar: bool) -> Config {
    let env: HashMap<String, String> = env.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect();
    Config::from_source_as(&EnvSource::new(move |k| env.get(k).cloned(), HashMap::new()), &[], busbar)
}

#[test]
fn busbar_uses_its_own_data_dir_and_the_saved_port_and_an_explicit_value_wins() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_str().unwrap();

    assert_eq!(config(&[("DATA_DIR", data)], true).port, 20128);
    assert_eq!(config(&[("DATA_DIR", data)], false).port, 20130);
    write_port_file(dir.path(), 4321).unwrap();
    assert_eq!(config(&[("DATA_DIR", data)], true).port, 4321);
    assert_eq!(config(&[("DATA_DIR", data)], false).port, 20130, "rs-router ignores port.json");
    assert_eq!(config(&[("DATA_DIR", data), ("PORT", "5000")], true).port, 5000);

    // Windows keeps them in %APPDATA% without the leading dot.
    let dot = if cfg!(windows) { "" } else { "." };
    assert!(config(&[], true).data_dir.ends_with(format!("{dot}busbar")));
    assert!(config(&[], false).data_dir.ends_with(format!("{dot}9router")));
}
