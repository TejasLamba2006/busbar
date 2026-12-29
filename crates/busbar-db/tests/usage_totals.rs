//! The usage writer puts a request's row, its session and the day's totals into one transaction.

use std::{sync::{Arc, Mutex, MutexGuard}, time::Duration};

use busbar_db::{
    Db,
    repo::{AgentSessionTokens, AgentSessionUpsert, Repo},
    schema,
    usage::{
        DailyUsageRow, RequestDetailWrite, UsageBundleWrite, UsageHistoryWrite, UsageWriter,
        drop_daily_usage_memo,
    },
};

/// The memo of the day's totals is one per process.
static MEMO: Mutex<()> = Mutex::new(());

fn setup() -> (MutexGuard<'static, ()>, tempfile::TempDir, Arc<Repo>) {
    let guard = MEMO.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    drop_daily_usage_memo();
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("data.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (guard, dir, Arc::new(Repo::new(db)))
}

fn served(model: &str) -> UsageBundleWrite {
    UsageBundleWrite {
        history: UsageHistoryWrite {
            provider: "p".into(),
            model: model.into(),
            api_key: "sk-12345***cdef".into(),
            connection_id: "c".into(),
            endpoint: "/v1/chat/completions".into(),
            prompt_tokens: 10,
            completion_tokens: 2,
            cost: 0.5,
            status: "success".into(),
            ..Default::default()
        },
        session: Some(AgentSessionUpsert {
            client_key: "client".into(),
            client_session_id: "s".into(),
            cost: 0.5,
            success: true,
            tokens: AgentSessionTokens { input: 10, output: 2, cache_read: 4, ..Default::default() },
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn number(repo: &Repo, sql: &str) -> i64 {
    repo.db()
        .with(|c| c.query_row(sql, [], |r| r.get(0)).map_err(|e| busbar_db::Error::Db(e.to_string())))
        .expect(sql)
}

fn run(repo: &Repo, sql: &str) {
    repo.db()
        .with(|c| c.execute_batch(sql).map_err(|e| busbar_db::Error::Db(e.to_string())))
        .expect(sql);
}

fn today(repo: &Repo) -> DailyUsageRow {
    let day: Option<String> = repo
        .db()
        .with(|c| c.query_row("SELECT MAX(data) FROM usageDaily", [], |r| r.get(0)).map_err(|e| busbar_db::Error::Db(e.to_string())))
        .expect("daily row");
    day.map_or_else(DailyUsageRow::default, |day| serde_json::from_str(&day).expect("daily JSON"))
}

const ROWS: &str = "SELECT COUNT(*) FROM usageHistory";
const SESSION: &str = "SELECT COALESCE(SUM(request_count),0) FROM agent_sessions";
const LIFETIME: &str = "SELECT CAST(value AS INTEGER) FROM _meta WHERE key='totalRequestsLifetime'";

#[test]
fn every_request_is_counted_once_everywhere() {
    let (_guard, _dir, repo) = setup();
    let writer = UsageWriter::new(repo.clone());
    for _ in 0..300 {
        writer.enqueue(served("m"));
    }
    // A media call has no session: it is a row, but not part of the day's chat totals.
    writer.enqueue(UsageBundleWrite { session: None, ..served("media") });
    assert!(writer.flush(Duration::from_secs(20)));
    assert_eq!((number(&repo, ROWS), number(&repo, SESSION), number(&repo, LIFETIME)), (301, 300, 301));
    let day = today(&repo);
    assert_eq!((day.requests, day.prompt_tokens, day.completion_tokens, day.cached_tokens), (300, 3000, 600, 1200));
    assert_eq!(day.cost, 150.0);
    assert_eq!(day.by_model["m|p"].requests, 300);
    assert_eq!(day.by_api_key["sk-12345***cdef|m|p"].requests, 300);
    assert_eq!(day.by_account["c"].requests, 300);
}

#[test]
fn a_batch_lands_whole_or_not_at_all() {
    let (_guard, _dir, repo) = setup();
    repo.write_usage_bundles(&[served("m")]).expect("first batch");
    run(&repo, "CREATE TRIGGER t BEFORE UPDATE ON usageDaily BEGIN SELECT RAISE(ABORT,'no'); END");
    assert!(repo.write_usage_bundles(&[served("m"), served("m")]).is_err());
    assert_eq!((number(&repo, ROWS), number(&repo, SESSION), number(&repo, LIFETIME)), (1, 1, 1));
    // The refused batch did not stay in the memo either.
    run(&repo, "DROP TRIGGER t");
    repo.write_usage_bundles(&[served("m")]).expect("batch after the failure");
    assert_eq!((number(&repo, ROWS), today(&repo).requests), (2, 2));
}

#[test]
fn one_refused_write_costs_nothing_else() {
    for (refuse, rows, sessions, days) in [
        ("BEFORE INSERT ON usageHistory WHEN NEW.model='bad'", 2, 3, 3),
        ("BEFORE INSERT ON usageDaily", 3, 3, 0),
        ("BEFORE INSERT ON agent_sessions", 3, 0, 3),
    ] {
        let (_guard, _dir, repo) = setup();
        run(&repo, &format!("CREATE TRIGGER t {refuse} BEGIN SELECT RAISE(ABORT,'no'); END"));
        let writer = UsageWriter::new(repo.clone());
        for model in ["a", "bad", "b"] {
            writer.enqueue(served(model));
        }
        assert!(writer.flush(Duration::from_secs(20)));
        assert_eq!((number(&repo, ROWS), number(&repo, SESSION), today(&repo).requests), (rows, sessions, days), "{refuse}");
    }
}

#[test]
fn request_details_land_with_their_speed_numbers_and_leave_with_them() {
    let (_guard, _dir, repo) = setup();
    let mut policy = repo.request_detail_policy();
    policy.max_records = Some(30);
    let writer = UsageWriter::new(repo.clone());
    writer.set_detail_policy(policy);
    for i in 0..50 {
        writer.enqueue(UsageBundleWrite {
            detail: Some(RequestDetailWrite {
                id: format!("r{i}"),
                data: format!(r#"{{"latency":{{"ttft":{i},"total":100}},"tokens":{{"completion_tokens":7}}}}"#).into_bytes(),
            }),
            ..served("m")
        });
        // Details are pruned by time, to the millisecond.
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(writer.flush(Duration::from_secs(20)));
    assert_eq!(number(&repo, ROWS), 50);
    assert_eq!(number(&repo, "SELECT COUNT(*) FROM requestDetails"), 30);
    assert_eq!(number(&repo, "SELECT COUNT(*) FROM requestPerf"), 30);
    assert_eq!(number(&repo, "SELECT MIN(ttftMs) FROM requestPerf JOIN requestDetails USING(id) WHERE completionTokens=7 AND totalMs=100"), 20);
}
