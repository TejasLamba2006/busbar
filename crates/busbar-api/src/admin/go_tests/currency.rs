use serde_json::{Map, Value, json};

use super::super::currency::{merge_refreshed_rates, normalize_display_currency, refresh_from};
use super::super::test_support::{call, json_request, mock_server, test_state};

fn rate_keys(rates: &Map<String, Value>) -> Vec<String> {
    let mut keys: Vec<String> = rates.keys().cloned().collect();
    keys.sort();
    keys
}

fn capped_rate_keys(n: usize) -> Vec<String> {
    (0..n)
        .map(|i| {
            format!(
                "A{}{}",
                (b'A' + (i / 26) as u8) as char,
                (b'A' + (i % 26) as u8) as char
            )
        })
        .collect()
}

// go: internal/handlers/dashboard/currency_test.go::TestNormalizeDisplayCurrency
#[test]
fn normalize_display_currency_cases() {
    for (name, input) in [
        ("null", Value::Null),
        ("scalar", json!("IDR")),
        ("empty object", json!({})),
        ("malformed code", json!({"code": "RUPIAH"})),
    ] {
        assert!(normalize_display_currency(&input).is_none(), "case: {name}");
    }

    let got = normalize_display_currency(&json!({"code": " idr "})).unwrap();
    assert_eq!(got["code"], "IDR");
    assert_eq!(got["showBoth"], false);
    assert_eq!(got["rates"], json!({}));
    assert!(got.get("updatedAt").is_none());

    let got = normalize_display_currency(&json!({
        "code": "IDR", "showBoth": true,
        "rates": {"idr": 16400.0, "eur": 0.92, "usd": "1", "gbp": -1.0, "jpy": null,
                  "not-a-code": 5.0, "sgd": 1.34}
    }))
    .unwrap();
    assert_eq!(
        rate_keys(got["rates"].as_object().unwrap()),
        ["EUR", "IDR", "SGD"]
    );
    assert_eq!(got["showBoth"], true);

    let too_many: Map<String, Value> = capped_rate_keys(30)
        .into_iter()
        .map(|code| (code, json!(1.5)))
        .collect();
    let got = normalize_display_currency(&json!({"code": "USD", "rates": too_many})).unwrap();
    assert_eq!(
        rate_keys(got["rates"].as_object().unwrap()),
        capped_rate_keys(24)
    );

    let got = normalize_display_currency(&json!({"code": "EUR", "showBoth": false})).unwrap();
    assert_eq!(got["showBoth"], false);

    let got =
        normalize_display_currency(&json!({"code": "IDR", "updatedAt": "2026-10-18T09:00:00Z"}))
            .unwrap();
    assert_eq!(got["updatedAt"], "2026-10-18T09:00:00Z");
    let got =
        normalize_display_currency(&json!({"code": "IDR", "updatedAt": "yesterday"})).unwrap();
    assert!(got.get("updatedAt").is_none());
}

// go: internal/handlers/dashboard/currency_test.go::TestHandleUpdateSettingsDisplayCurrency
#[tokio::test]
async fn handle_update_settings_display_currency() {
    let (_file, state) = test_state();
    let put = |body: &'static str| {
        let state = state.clone();
        async move {
            let (status, _) = call(&state, "PUT", "/api/settings", Some(body)).await;
            assert_eq!(status, 200);
        }
    };
    put(r#"{"displayCurrency":{"code":"rupiah","rates":{"IDR":-5}}}"#).await;
    let (_, body) = call(&state, "GET", "/api/settings", None).await;
    assert!(
        body.get("displayCurrency").is_none(),
        "unusable payload must clear"
    );

    put(r#"{"displayCurrency":{"code":"idr","rates":{"IDR":16400,"eur":0.92,"jpy":"x"},"showBoth":true}}"#).await;
    let (_, body) = call(&state, "GET", "/api/settings", None).await;
    let currency = &body["displayCurrency"];
    assert_eq!(currency["code"], "IDR");
    assert_eq!(currency["showBoth"], true);
    assert_eq!(
        rate_keys(currency["rates"].as_object().unwrap()),
        ["EUR", "IDR"]
    );
}

async fn refresh(
    state: &crate::ApiState,
    sources: &[String],
    payload: &str,
) -> (axum::http::StatusCode, Value) {
    let response = refresh_from(
        state,
        json_request("POST", "/api/settings/currency/refresh", payload),
        sources,
    )
    .await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

// go: internal/handlers/dashboard/currency_test.go::TestHandleRefreshCurrencyRates
#[tokio::test]
async fn handle_refresh_currency_rates() {
    let (_file, state) = test_state();
    let broken = mock_server(500, "").await;
    let good = mock_server(
        200,
        r#"{"result":"success","rates":{"IDR":16400.5,"EUR":0.92,"JPY":151.2}}"#,
    )
    .await;

    let (status, body) = refresh(
        &state,
        &[broken.clone(), good.clone()],
        r#"{"code":"IDR","showBoth":true,"codes":["IDR","EUR","JPY"]}"#,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["source"], good.as_str());
    assert_eq!(body["ratesStored"], 3);
    assert_eq!(body["displayCurrency"]["code"], "IDR");
    assert!(!body["displayCurrency"]["updatedAt"].is_null());

    let (_, settings) = call(&state, "GET", "/api/settings", None).await;
    let persisted = settings["displayCurrency"].clone();
    assert_eq!(
        rate_keys(persisted["rates"].as_object().unwrap()),
        ["EUR", "IDR", "JPY"]
    );

    let (status, _) = refresh(
        &state,
        std::slice::from_ref(&broken),
        r#"{"code":"IDR","codes":["IDR"]}"#,
    )
    .await;
    assert_eq!(status, 502);
    let (_, settings) = call(&state, "GET", "/api/settings", None).await;
    assert_eq!(
        settings["displayCurrency"], persisted,
        "a failed refresh changed the stored table"
    );

    let (status, _) = refresh(&state, &[good], r#"{"code":"IDR","codes":[]}"#).await;
    assert_eq!(status, 400);
}

async fn seed_table(state: &crate::ApiState, body: &Value) {
    let payload = json!({"displayCurrency": body}).to_string();
    let (status, _) = call(state, "PUT", "/api/settings", Some(&payload)).await;
    assert_eq!(status, 200);
}

fn fetched(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

// go: internal/handlers/dashboard/currency_test.go::TestMergeRefreshedRates
#[tokio::test]
async fn merge_refreshed_rates_cases() {
    let capped_table = json!({"code": "USD", "rates": capped_rate_keys(24).into_iter().map(|c| (c, json!(1.0))).collect::<Map<_, _>>()});
    type Case<'a> = (&'a str, Option<Value>, Value, Vec<&'a str>, Vec<String>, Vec<&'a str>);
    let cases: Vec<Case> = vec![
        (
            "no stored table",
            None,
            json!({"IDR": 16400.5, "EUR": 0.92}),
            vec!["IDR", "EUR"],
            strings(&["EUR", "IDR"]),
            vec![],
        ),
        (
            "stored rate not published is kept",
            Some(json!({"code":"IDR","showBoth":true,"rates":{"IDR":16400,"VND":26000}})),
            json!({"IDR": 16400.5}),
            vec!["IDR", "VND"],
            strings(&["IDR", "VND"]),
            vec!["VND"],
        ),
        (
            "stored rate published is overwritten",
            Some(json!({"code":"IDR","rates":{"IDR":16400,"VND":26000}})),
            json!({"IDR": 16400.5, "VND": 25860.5}),
            vec!["VND", "IDR"],
            strings(&["IDR", "VND"]),
            vec![],
        ),
        (
            "uncovered codes in request order",
            Some(json!({"code":"USD","rates":{"IDR":16400}})),
            json!({"EUR": 0.92}),
            vec!["AUD", "EUR", "IDR", "VND"],
            strings(&["EUR", "IDR"]),
            vec!["AUD", "IDR", "VND"],
        ),
        (
            "unreadable stored table is empty",
            Some(json!("IDR")),
            json!({"IDR": 16400.5}),
            vec!["IDR"],
            strings(&["IDR"]),
            vec![],
        ),
        (
            "union capped in sorted order",
            Some(capped_table),
            json!({"ZZZ": 1.5}),
            vec!["ZZZ"],
            capped_rate_keys(24),
            vec![],
        ),
    ];
    for (name, stored, fetch, codes, want_keys, want_missing) in cases {
        let (_file, state) = test_state();
        if let Some(stored) = stored {
            seed_table(&state, &stored).await;
        }
        let codes: Vec<String> = codes.iter().map(|c| (*c).to_owned()).collect();
        let (merged, missing) =
            merge_refreshed_rates(&state.repo, &fetched(fetch), &codes).expect(name);
        assert_eq!(rate_keys(&merged), want_keys, "case: {name}");
        assert_eq!(missing, want_missing, "case: {name}");
    }
}

// go: internal/handlers/dashboard/currency_test.go::TestHandleRefreshCurrencyRatesKeepsManualRates
#[tokio::test]
async fn handle_refresh_currency_rates_keeps_manual_rates() {
    let (_file, state) = test_state();
    let narrow = mock_server(200, r#"{"result":"success","rates":{"IDR":16400.5}}"#).await;
    seed_table(
        &state,
        &json!({"code":"IDR","showBoth":true,"rates":{"IDR":16400,"VND":26000}}),
    )
    .await;
    let (status, body) =
        refresh(&state, &[narrow], r#"{"code":"IDR","codes":["IDR","VND"]}"#).await;
    assert_eq!(status, 200);
    assert_eq!(body["ratesMissing"], json!(["VND"]));
    assert_eq!(body["ratesStored"], 1);
    let (_, settings) = call(&state, "GET", "/api/settings", None).await;
    let rates = settings["displayCurrency"]["rates"].as_object().unwrap();
    assert_eq!(rate_keys(rates), ["IDR", "VND"]);
    assert_eq!(rates["IDR"].as_f64(), Some(16400.5));
    assert_eq!(rates["VND"].as_f64(), Some(26000.0));
}

// go: internal/handlers/dashboard/currency_test.go::TestHandleRefreshCurrencyRatesShowBoth
#[tokio::test]
async fn handle_refresh_currency_rates_show_both() {
    let table = |flag: bool| json!({"code":"IDR","showBoth":flag,"rates":{"IDR":16400}});
    let cases = [
        (Some(table(true)), r#"{"code":"IDR","codes":["IDR"]}"#, true),
        (
            Some(table(false)),
            r#"{"code":"IDR","codes":["IDR"]}"#,
            false,
        ),
        (None, r#"{"code":"IDR","codes":["IDR"]}"#, false),
        (
            Some(table(true)),
            r#"{"code":"IDR","showBoth":false,"codes":["IDR"]}"#,
            false,
        ),
    ];
    for (stored, payload, want) in cases {
        let (_file, state) = test_state();
        let provider = mock_server(200, r#"{"result":"success","rates":{"IDR":16400.5}}"#).await;
        if let Some(stored) = stored {
            seed_table(&state, &stored).await;
        }
        let (status, _) = refresh(&state, &[provider], payload).await;
        assert_eq!(status, 200);
        let (_, settings) = call(&state, "GET", "/api/settings", None).await;
        assert_eq!(
            settings["displayCurrency"]["showBoth"], want,
            "payload {payload}"
        );
    }
}

const FULL_TABLE: [&str; 24] = [
    "AUD", "BRL", "CAD", "CHF", "CNY", "CZK", "DKK", "EUR", "GBP", "HKD", "HUF", "IDR", "ILS",
    "INR", "JPY", "KRW", "MXN", "MYR", "NOK", "NZD", "PHP", "SEK", "SGD", "VND",
];

async fn store_full_table(state: &crate::ApiState) {
    let mut rates: Map<String, Value> = FULL_TABLE
        .iter()
        .map(|c| ((*c).to_owned(), json!(1.0)))
        .collect();
    rates.insert("VND".into(), json!(26000.0));
    seed_table(state, &json!({"code": "IDR", "rates": rates})).await;
}

// go: internal/handlers/dashboard/currency_refresh_cap_test.go::TestRefreshKeepsEveryStoredCodeWhenTheUnionOverflows
#[tokio::test]
async fn refresh_keeps_every_stored_code_when_the_union_overflows() {
    for (name, fetch) in [
        ("after", json!({"THB": 36.1})),
        ("before", json!({"AED": 3.6725})),
        ("several", json!({"AED": 3.6725, "ZWL": 361.9})),
    ] {
        let (_file, state) = test_state();
        store_full_table(&state).await;
        let (merged, _) = merge_refreshed_rates(&state.repo, &fetched(fetch), &[]).unwrap();
        assert_eq!(merged["VND"].as_f64(), Some(26000.0), "case: {name}");
        assert!(merged.len() <= 24, "case: {name}");
    }
}

// go: internal/handlers/dashboard/currency_refresh_cap_test.go::TestRefreshKeepsTheStoredTableWhenTheProviderPublishesNothingUsable
#[tokio::test]
async fn refresh_keeps_the_stored_table_when_the_provider_publishes_nothing_usable() {
    let (_file, state) = test_state();
    store_full_table(&state).await;
    let (merged, _) = merge_refreshed_rates(&state.repo, &Map::new(), &[]).unwrap();
    assert_eq!(merged["VND"].as_f64(), Some(26000.0));
    assert_eq!(merged.len(), FULL_TABLE.len());
}
