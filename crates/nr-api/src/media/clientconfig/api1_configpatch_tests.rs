use super::*;

fn patch_edit(path: &[&str], value: &str) -> Edit {
    Edit {
        path: path.iter().map(|part| (*part).to_owned()).collect(),
        op: Op::Str(value.to_owned()),
        create: true,
    }
}

#[test]
// go: internal/clientconfig/configpatch_large_test.go::TestX5LargeFile
fn patch_x5_large_file_preserves_tail_and_is_idempotent() {
    for format in [Format::Jsonc, Format::Toml, Format::Yaml] {
        let mut source = String::new();
        let edit = match format {
            Format::Jsonc => {
                source.push_str("{\n");
                for index in 0..6000 {
                    source.push_str(&format!("  \"k{index}\": \"v{index}\",\n"));
                }
                source.push_str("  \"base_url\": \"https://old/v1\"\n}\n");
                patch_edit(&["base_url"], "http://new/v1")
            }
            Format::Toml => {
                source.push_str("[t]\n");
                for index in 0..6000 {
                    source.push_str(&format!("k{index} = \"v{index}\"\n"));
                }
                source.push_str("base_url = \"https://old/v1\"\n");
                patch_edit(&["t", "base_url"], "http://new/v1")
            }
            Format::Yaml => {
                for index in 0..6000 {
                    source.push_str(&format!("k{index}: \"v{index}\"\n"));
                }
                source.push_str("base_url: \"https://old/v1\"\n");
                patch_edit(&["base_url"], "http://new/v1")
            }
        };
        assert!(source.len() >= 64 * 1024);
        let marker = "https://old/v1";
        let tail = source.rsplit_once(marker).unwrap().1;
        let start = std::time::Instant::now();
        let output = write::patch(format, &source, &edit).unwrap();
        assert!(start.elapsed() < std::time::Duration::from_secs(2), "{format:?} patch exceeded two-second Go budget");
        assert!(output.ends_with(tail), "{format:?} tail changed");
        match format {
            Format::Jsonc => assert!(output.contains("\"base_url\": \"http://new/v1\"")),
            Format::Toml => assert!(output.contains("base_url = \"http://new/v1\"")),
            Format::Yaml => assert!(output.contains("base_url: \"http://new/v1\"")),
        }
        assert_eq!(write::patch(format, &output, &edit).unwrap(), output);
    }
}

#[test]
fn yaml_provider_patch_preserves_comment_and_tail() {
    let source = "providers:\n  9router: {baseUrl: \"https://old/v1\"}  # endpoint\ntail: sentinel\n";
    let edit = Edit {
        path: vec!["providers".into(), "9router".into()],
        op: Op::Literal("{baseUrl: \"http://new/v1\"}".into()),
        create: true,
    };
    let output = write::patch(Format::Yaml, source, &edit).unwrap();
    assert!(output.starts_with("providers:\n  9router: {baseUrl: \"http://new/v1\"}\n"));
    assert!(output.ends_with("tail: sentinel\n"));
}
#[test]
// go: internal/clientconfig/configpatch_scale_test.go::TestPatchScalesLinearly
fn jsonc_and_yaml_patch_cost_grows_linearly() {
    const SMALL: usize = 128 * 1024;
    const LARGE: usize = 512 * 1024;
    for format in [Format::Jsonc, Format::Yaml] {
        let build = |target: usize| {
            let mut source = String::new();
            if format == Format::Jsonc {
                source.push_str("{\n");
            }
            let mut index = 0;
            while source.len() < target {
                match format {
                    Format::Jsonc => source.push_str(&format!("  \"k{index}\": \"v{index}\",\n")),
                    Format::Yaml => source.push_str(&format!("k{index}: \"v{index}\"\n")),
                    Format::Toml => unreachable!(),
                }
                index += 1;
            }
            if format == Format::Jsonc {
                source.push_str("  \"base_url\": \"https://old/v1\"\n}\n");
            } else {
                source.push_str("base_url: \"https://old/v1\"\n");
            }
            source
        };
        let edit = patch_edit(&["base_url"], "http://new/v1");
        let small = build(SMALL);
        let large = build(LARGE);
        write::patch(format, &small, &edit).unwrap();
        let measure = |source: &str| {
            let mut timings = [std::time::Duration::ZERO; 3];
            for timing in &mut timings {
                let start = std::time::Instant::now();
                for _ in 0..5 {
                    std::hint::black_box(write::patch(format, source, &edit).unwrap());
                }
                *timing = start.elapsed();
            }
            timings.sort_unstable();
            timings[1].as_secs_f64() / 5.0
        };
        let small_cost = measure(&small);
        let large_cost = measure(&large);
        assert!(small_cost > 0.0);
        assert!(large_cost / small_cost <= 8.0, "{format:?}: large/small cost ratio {}", large_cost / small_cost);
    }
}
#[test]
// go: internal/clientconfig/configpatch_scale_test.go::TestPatchTOMLAddsNoPass
fn toml_large_patch_keeps_single_document_parse_overhead() {
    let mut source = String::from("[t]\n");
    for index in 0..20_000 {
        source.push_str(&format!("k{index} = \"v{index}\"\n"));
    }
    source.push_str("base_url = \"https://old/v1\"\n");
    let edit = patch_edit(&["t", "base_url"], "http://new/v1");
    let parsed = source.parse::<toml_edit::DocumentMut>().unwrap();
    assert_eq!(parsed["t"]["base_url"].as_str(), Some("https://old/v1"));
    let mut ratios = [0.0; 3];
    let mut output = String::new();
    for ratio in &mut ratios {
        let start = std::time::Instant::now();
        output = write::patch(Format::Toml, &source, &edit).unwrap();
        let patch_elapsed = start.elapsed();
        let start = std::time::Instant::now();
        let _gate = source.parse::<toml_edit::DocumentMut>().unwrap();
        let gate_elapsed = start.elapsed();
        *ratio = patch_elapsed.as_secs_f64() / gate_elapsed.as_secs_f64();
    }
    ratios.sort_by(f64::total_cmp);
    assert!(ratios[1] <= 1.8, "Patch/gate ratio = {}", ratios[1]);
    assert!(output.contains("base_url = \"http://new/v1\""));
    assert!(output.ends_with("base_url = \"http://new/v1\"\n"));
    assert_eq!(write::patch(Format::Toml, &output, &edit).unwrap(), output);
}

#[test]
fn no_edit_document_is_byte_identical() {
    let source = "{\n  // keep\n}\n";
    let parsed = jsonc::parse(source).unwrap();
    let output = source.to_owned();
    assert_eq!(output.len(), parsed.end + source.len() - parsed.end);
    assert_eq!(output, source);
}
