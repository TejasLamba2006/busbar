use super::*;

pub(super) fn next_dev_fixture() -> String {
    let mut b = String::from(
        "> next dev --port 3000\n  ▲ Next.js 15.1.0\n  - Local:  http://localhost:3000\n  ✓ Ready in 1.2s\n ✓ Compiled / in 214ms\nGET / 200 45ms\nGET /_next/static/css/app.css 200 3ms\nGET /api/items 200 12ms\nGET /api/broken 500 22ms\n",
    );
    for i in 0..400 {
        match i % 3 {
            0 => b.push_str("GET / 200 9ms\n"),
            1 => b.push_str("GET /_next/static/css/app.css 200 4ms\n"),
            _ => b.push_str(&format!("GET /api/items 200 {}ms\n", 7 + i % 13)),
        }
    }
    b.push_str(" ⨯ Error: Object not found\n    at handler (app/api/items/route.ts:12:5)\n");
    b
}

// go: internal/tokensaver/devserver_requests_filter_test.go::TestDevserverRequestsCollapsesNextDevFlood
#[test]
fn collapses_next_dev_flood() {
    let got = crate::cross_line::devserver(&next_dev_fixture())
        .expect("the request flood was not collapsed");
    for want in [
        "▲ Next.js 15.1.0",
        "  ✓ Ready in 1.2s",
        "GET / 200 45ms",
        "GET /_next/static/css/app.css 200 3ms",
        "GET /api/items 200 12ms",
        "GET /api/broken 500 22ms",
        " ⨯ Error: Object not found",
        "    at handler (app/api/items/route.ts:12:5)",
    ] {
        assert!(
            got.contains(want),
            "dropped {want:?}\n{}",
            truncate_for_message(&got)
        );
    }
    assert!(
        got.contains("... (400 more requests; last: GET / 200 9ms)"),
        "{}",
        truncate_for_message(&got)
    );
    assert_eq!(got.matches("GET /api/items 200").count(), 1);
}

// go: internal/tokensaver/devserver_requests_filter_test.go::TestDevserverRequestsCollapsesUvicornFlood
#[test]
fn collapses_uvicorn_flood() {
    let mut b = String::from(
        "INFO:     Started server process [4242]\nINFO:     Uvicorn running on http://127.0.0.1:8000 (Press CTRL+C to quit)\nINFO:     127.0.0.1 - \"GET /items HTTP/1.1\" 500 Internal Server Error\n",
    );
    b.push_str(&"INFO:     127.0.0.1 - \"GET /items HTTP/1.1\" 200 OK\n".repeat(300));
    b.push_str("INFO:     127.0.0.1 - \"POST /items HTTP/1.1\" 422 Unprocessable Entity\n");
    let got = crate::cross_line::devserver(&b).expect("the request flood was not collapsed");
    assert!(got.contains("Uvicorn running on http://127.0.0.1:8000"));
    assert!(got.contains("500 Internal Server Error") && got.contains("422 Unprocessable Entity"));
    assert!(
        got.contains(
            "... (299 more requests; last: INFO:     127.0.0.1 - \"GET /items HTTP/1.1\" 200 OK)"
        ),
        "{}",
        truncate_for_message(&got)
    );
}

// go: internal/tokensaver/devserver_requests_filter_test.go::TestDevserverRequestsMinSave
#[test]
fn min_save() {
    assert_eq!(
        crate::cross_line::devserver(&"GET / 200 5ms\n".repeat(90)),
        None
    );
    assert_eq!(
        crate::cross_line::devserver(&"plain log line\n".repeat(150)),
        None
    );
}

// go: internal/tokensaver/devserver_requests_filter_test.go::TestDevserverRequestsKeepsRepeatedFailures
#[test]
fn keeps_repeated_failures() {
    let input = format!(
        "▲ Next.js 15.1.0\n{}done\n",
        "POST /api/pay 500 12ms\n".repeat(100)
    );
    assert_eq!(crate::cross_line::devserver(&input), None);
}

// go: internal/tokensaver/devserver_requests_filter_test.go::TestDevserverRequestsCommandLane
#[test]
fn command_lane() {
    let cfg = RTKConfig::default();
    let got = with_command(&next_dev_fixture(), "npm run dev");
    assert!(
        got.contains("... (400 more requests; last: GET / 200 9ms)"),
        "{}",
        truncate_for_message(&got)
    );
    let vite = format!("GET / 200 3ms\n{}", "GET /api/x 200 3ms\n".repeat(300));
    assert_eq!(
        crate::match_filter(&vite, "vite build", &cfg).map(|f| f.id.as_str()),
        Some("build-vite")
    );
    for command in [
        "next dev",
        "vite",
        "flask run",
        "rails s",
        "php artisan serve",
        "python -m http.server",
        "npm start",
    ] {
        let id = crate::match_filter(&"GET / 200 3ms\n".repeat(150), command, &cfg)
            .map(|f| f.id.as_str());
        assert_eq!(id, Some("devserver-requests"), "{command}");
    }
}

// go: internal/tokensaver/devserver_requests_filter_test.go::TestDevserverRequestsToggleOff
#[test]
fn toggle_off() {
    let mut cfg = RTKConfig::default();
    cfg.filters.insert("devserver-requests".into(), false);
    let m = crate::match_filter(&"GET / 200 3ms\n".repeat(150), "npm run dev", &cfg);
    assert!(m.is_none_or(|f| f.id != "devserver-requests"));
}
