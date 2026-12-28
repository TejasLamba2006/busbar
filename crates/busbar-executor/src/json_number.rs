use serde_json::Value;

pub(crate) fn json_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // go: internal/proxy/executor/json_number_test.go::TestJSONNumberReadsBothJSONNumberShapes
    #[test]
    fn reads_integer_and_decimal_json_numbers_only() {
        for (input, expected) in [
            (json!(1.5), 1.5),
            (json!(2), 2.0),
            (json!(0), 0.0),
            (json!(9007199254740993i64), 9007199254740992.0),
        ] {
            assert_eq!(json_number(&input), Some(expected));
        }
        for input in [
            json!("2"),
            Value::Null,
            json!(true),
            json!([1]),
            json!({"a":1}),
        ] {
            assert_eq!(json_number(&input), None);
        }
    }
}
