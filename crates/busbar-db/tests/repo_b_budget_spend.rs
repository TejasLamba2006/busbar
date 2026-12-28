use busbar_db::{Db, repo::Repo, schema};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("budget-spend.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn insert(
    repo: &Repo,
    timestamp: &str,
    api_key: &str,
    client_key: &str,
    prompt: i64,
    completion: i64,
    cost: f64,
) {
    repo.db().with(|conn| conn.execute("INSERT INTO usageHistory(timestamp,apiKey,clientKey,promptTokens,completionTokens,cost,status) VALUES(?1,?2,?3,?4,?5,?6,'success')", rusqlite::params![timestamp, api_key, client_key, prompt, completion, cost]).map_err(|error| busbar_db::Error::Db(error.to_string())).map(|_| ())).expect("insert history");
}

#[test]
fn test_spend_for_key_since_sums_cost_and_tokens() {
    let (_dir, repo) = setup();
    let raw = "sk-budget-spend-abcdefghij";
    assert_eq!(
        repo.spend_for_key_since(raw, "").expect("empty spend"),
        busbar_policy::budget::Spend::default()
    );
    let masked = "sk-budge***ghij";
    insert(&repo, "2026-01-01T00:00:00Z", masked, masked, 100, 50, 0.50);
    insert(&repo, "2026-01-02T00:00:00Z", masked, masked, 200, 25, 1.25);
    insert(
        &repo,
        "2026-01-02T00:00:00Z",
        "sk-someone-else-00000000",
        "other",
        999,
        999,
        99.0,
    );
    assert_eq!(
        repo.spend_for_key_since(raw, "").expect("spend"),
        busbar_policy::budget::Spend {
            micros: 1_750_000,
            tokens: 375
        }
    );
    assert_eq!(
        repo.spend_for_key_since("", "").expect("empty key"),
        busbar_policy::budget::Spend::default()
    );
}

#[test]
fn test_spend_for_key_since_window_floor() {
    let (_dir, repo) = setup();
    let raw = "sk-budget-window-abcdefgh";
    let masked = "sk-budge***efgh";
    insert(
        &repo,
        "2026-01-01T00:00:00Z",
        masked,
        masked,
        1000,
        1000,
        5.0,
    );
    insert(&repo, "2026-01-02T00:00:00Z", masked, masked, 100, 50, 1.0);
    assert_eq!(
        repo.spend_for_key_since(raw, "2026-01-02")
            .expect("window spend"),
        busbar_policy::budget::Spend {
            micros: 1_000_000,
            tokens: 150
        }
    );
    assert_eq!(
        repo.spend_for_key_since(raw, "").expect("unbounded spend"),
        busbar_policy::budget::Spend {
            micros: 6_000_000,
            tokens: 2150
        }
    );
}

#[test]
fn test_spend_for_key_since_counts_upstream_dashboard_rows() {
    let (_dir, repo) = setup();
    let raw = "sk-budget-upstream-abcdefg";
    insert(&repo, "2026-01-01T00:00:00Z", raw, "", 300, 100, 2.0);
    assert_eq!(
        repo.spend_for_key_since(raw, "")
            .expect("upstream-form spend"),
        busbar_policy::budget::Spend {
            micros: 2_000_000,
            tokens: 400
        }
    );
}

#[test]
fn test_spend_for_key_since_rounds_micros() {
    let (_dir, repo) = setup();
    let raw = "sk-budget-round-abcdefghijk";
    let masked = "sk-budge***hijk";
    insert(
        &repo,
        "2026-01-01T00:00:00Z",
        masked,
        masked,
        1,
        0,
        0.0000005,
    );
    assert_eq!(
        repo.spend_for_key_since(raw, "")
            .expect("rounded spend")
            .micros,
        1
    );
}
