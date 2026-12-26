use super::*;

/// xxd-style dump: `head` distinct rows, `zero` zero-fill rows, `tail` distinct rows; no trailing newline.
pub(super) fn xxd_dump(head: usize, zero: usize, tail: usize) -> String {
    let mut out = String::new();
    let mut off = 0usize;
    let mut row = |off: usize, first_word: &str| {
        let mut words: Vec<String> = first_word.split_whitespace().map(str::to_owned).collect();
        while words.len() < 8 {
            words.push("0000".into());
        }
        out.push_str(&format!(
            "{off:08x}: {}  {}\n",
            words.join(" "),
            ".".repeat(16)
        ));
    };
    for i in 0..head {
        row(off, &format!("00ff 01{i:02x}"));
        off += 0x10;
    }
    for _ in 0..zero {
        row(off, "0000");
        off += 0x10;
    }
    for i in 0..tail {
        row(off, &format!("0{:x}fe 02{i:02x}", i % 10));
        off += 0x10;
    }
    out.trim_end_matches('\n').to_owned()
}

/// od-style dump: bare hex offset, space-separated byte columns.
fn od_dump(zero: usize) -> String {
    let mut out = String::from(
        "000000 1f 8b 08 00 00 00 00 00 00 03 ed 5d 7d 6c 1c 55\n000010 d6 be c7 f1 9d 7b 9e 29 ee 14 25 a3 50 08 0a c3\n",
    );
    let mut off = 0x20;
    for _ in 0..zero {
        out.push_str(&format!(
            "{off:06x} 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00\n"
        ));
        off += 0x10;
    }
    out.push_str(&format!(
        "{off:06x} d3 4b 0f 51 9a 4a c6 2f 8a 7f 61 5c 30 8b 9c 0f\n"
    ));
    out
}

// go: internal/tokensaver/hexdump_filter_test.go::TestHexdumpFilterCollapsesZeroFillRuns
#[test]
fn collapses_zero_fill_runs() {
    let input = xxd_dump(4, 400, 4);
    let got = with_command(&input, "xxd payload.bin");
    for want in [
        "00000000: 00ff 0100 0000 0000 0000 0000 0000 0000  ................",
        "00000040: 0000 0000 0000 0000 0000 0000 0000 0000  ................",
        "... (rows 0x40-0x1930 identical to previous)",
        "00001970: 03fe 0203 0000 0000 0000 0000 0000 0000  ................",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
    assert!(!got.contains("00000800:"), "{got}");
    assert!(body_line_count(&got) < body_line_count(&input));
}

// go: internal/tokensaver/hexdump_filter_test.go::TestHexdumpFilterCollapsesOdStyleRows
#[test]
fn collapses_od_style_rows() {
    let input = od_dump(16);
    let got = with_command(&input, "od -A x -t x1 core");
    assert!(
        got.contains("... (rows 0x40-0xe0 identical to previous)"),
        "{got}"
    );
    assert!(!got.contains("000070 00 00 00 00"), "{got}");
    assert!(
        got.contains("000000 1f 8b 08 00 00 00 00 00 00 03 ed 5d 7d 6c 1c 55"),
        "{got}"
    );
    assert!(body_line_count(&got) < body_line_count(&input));
}

// go: internal/tokensaver/hexdump_filter_test.go::TestHexdumpFilterLeavesShortDumpUntouched
#[test]
fn leaves_short_dump_untouched() {
    let input = xxd_dump(8, 4, 4);
    assert_eq!(with_command(&input, "xxd payload.bin"), input);
}

// go: internal/tokensaver/hexdump_filter_test.go::TestHexdumpFilterNoOpWithoutHexdumpCommand
#[test]
fn no_op_without_hexdump_command() {
    let input = xxd_dump(4, 400, 4);
    assert_eq!(with_command(&input, ""), input);
}
