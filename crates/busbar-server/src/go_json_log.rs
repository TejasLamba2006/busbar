use tracing::{Event, Subscriber, field::{Field, Visit}};
use tracing_subscriber::{fmt::{FmtContext, FormatEvent, FormatFields, format::Writer}, registry::LookupSpan};

pub struct GoJsonFormat;

impl<S, N> FormatEvent<S, N> for GoJsonFormat
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        _: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> std::fmt::Result {
        let mut fields = JsonFields::default();
        event.record(&mut fields);
        let level = match *event.metadata().level() {
            tracing::Level::DEBUG => "DBG",
            tracing::Level::INFO => "INF",
            tracing::Level::WARN => "WRN",
            tracing::Level::ERROR => "ERR",
            tracing::Level::TRACE => "TRC",
        };
        let mut entry = serde_json::Map::new();
        entry.insert(
            "time".into(),
            serde_json::Value::String(
                chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
            ),
        );
        entry.insert("level".into(), serde_json::Value::String(level.into()));
        entry.insert(
            "tag".into(),
            fields
                .0
                .remove("tag")
                .unwrap_or_else(|| serde_json::Value::String(event.metadata().target().into())),
        );
        entry.insert(
            "msg".into(),
            fields
                .0
                .remove("message")
                .unwrap_or(serde_json::Value::String(String::new())),
        );
        entry.extend(fields.0);
        writeln!(writer, "{}", serde_json::Value::Object(entry))
    }
}

#[derive(Default)]
struct JsonFields(serde_json::Map<String, serde_json::Value>);

impl Visit for JsonFields {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(
            field.name().into(),
            serde_json::Value::String(format!("{value:?}").trim_matches('"').into()),
        );
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().into(), value.into());
    }
    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.insert(field.name().into(), value.into());
    }
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0.insert(field.name().into(), value.into());
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.insert(field.name().into(), value.into());
    }
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.0.insert(field.name().into(), serde_json::json!(value));
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    use super::*;
    use tracing_subscriber::prelude::*;

    #[derive(Clone)]
    struct ArcWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for ArcWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .map_err(|_| std::io::Error::other("output lock poisoned"))?
                .write(bytes)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.0
                .lock()
                .map_err(|_| std::io::Error::other("output lock poisoned"))?
                .flush()
        }
    }

    // go: internal/log/log_test.go::TestJSONLogOutput
    #[test]
    fn json_log_output_contains_tag_and_request_id() {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let output = ArcWriter(Arc::clone(&buffer));
        let subscriber = tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .event_format(GoJsonFormat)
                .with_ansi(false)
                .with_writer(move || output.clone()),
        );
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(tag = "test", req_id = "req_test123", "hello JSON log");
        });
        let output = String::from_utf8(buffer.lock().expect("output lock").clone())
            .expect("UTF-8 JSON log");
        let entry: serde_json::Value = serde_json::from_str(output.trim()).expect("JSON log");
        assert_eq!(entry["tag"], "test");
        assert_eq!(entry["req_id"], "req_test123");
        assert_eq!(entry["level"], "INF");
        assert_eq!(entry["msg"], "hello JSON log");
        let timestamp = entry["time"].as_str().expect("JSON timestamp");
        chrono::DateTime::parse_from_rfc3339(timestamp).expect("RFC3339Nano timestamp");
    }
}
