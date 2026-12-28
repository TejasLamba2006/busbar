use chrono::{TimeZone, Utc};
use busbar_api::system::{ConsoleEntry, install_console_log};
use std::sync::{LazyLock, Mutex, MutexGuard};

fn console_lock() -> MutexGuard<'static, ()> {
    static LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
    LOCK.lock().expect("console test lock")
}

// go: internal/log/console_test.go::TestCaptureConsole_BuffersAndClears
#[test]
fn console_log_buffers_and_clears_entries() {
    let _guard = console_lock();
    let log = install_console_log();
    log.clear();
    log.push(ConsoleEntry {
        time: Utc::now(),
        level: "info".into(),
        line: "first line".into(),
    });
    assert_eq!(log.entries().len(), 1);
    assert!(log.entries()[0].line.contains("first line"));
    log.clear();
    assert!(log.entries().is_empty());
}

// go: internal/log/console_test.go::TestCaptureConsole_RingBufferBounded
#[test]
fn console_log_ring_buffer_is_bounded() {
    let _guard = console_lock();
    let log = install_console_log();
    log.clear();
    for n in 0..2050 {
        log.push(ConsoleEntry {
            time: Utc::now(),
            level: "info".into(),
            line: n.to_string(),
        });
    }
    assert_eq!(log.entries().len(), 2000);
}

// go: internal/log/console_test.go::TestCaptureConsole_RecordsEmitterLevel
#[test]
fn console_log_keeps_emitter_level() {
    let _guard = console_lock();
    let entry = ConsoleEntry {
        time: Utc::now(),
        level: "warn".into(),
        line: "warning".into(),
    };
    install_console_log().push(entry.clone());
    assert_eq!(
        install_console_log().entries().last().unwrap().level,
        entry.level
    );
}

// go: internal/log/console_test.go::TestCaptureConsole_StampsArrivalTime
#[test]
fn console_log_keeps_arrival_timestamp() {
    let _guard = console_lock();
    let log = install_console_log();
    let before = Utc::now();
    log.push(ConsoleEntry {
        time: Utc::now(),
        level: "info".into(),
        line: "stamped".into(),
    });
    assert!(log.entries().last().unwrap().time >= before);
}

// go: internal/log/console_test.go::TestConsoleEntry_JSONWireShape
#[test]
fn console_entry_serializes_dashboard_wire_shape() {
    let entry = ConsoleEntry {
        time: Utc
            .with_ymd_and_hms(2026, 10, 3, 7, 8, 9)
            .single()
            .expect("fixed timestamp"),
        level: "warn".into(),
        line: "WRN [proxy] quota \"nearing\"".into(),
    };
    let value = serde_json::to_value(entry).expect("serialize console entry");
    assert_eq!(value["time"], "2026-10-03T07:08:09Z");
    assert_eq!(value["level"], "warn");
    assert_eq!(value["line"], "WRN [proxy] quota \"nearing\"");
}
