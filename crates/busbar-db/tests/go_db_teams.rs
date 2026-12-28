use chrono::{Duration, Utc};
use busbar_db::{
    Db,
    repo::{Repo, Team, TeamUpdate},
    schema,
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("teams.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}
fn team(name: &str, budget: Option<f64>, duration: Option<&str>) -> Team {
    Team {
        id: String::new(),
        name: name.into(),
        description: String::new(),
        status: "active".into(),
        max_budget_usd: budget,
        budget_duration: duration.map(str::to_owned),
        budget_reset_at: None,
        created_at: String::new(),
        updated_at: String::new(),
        archived_at: None,
        extra: Default::default(),
    }
}
fn create(repo: &Repo, name: &str, budget: Option<f64>, duration: Option<&str>) -> Team {
    let mut value = team(name, budget, duration);
    repo.create_team(&mut value).expect("create team");
    value
}
fn seed_key(repo: &Repo, id: &str, key: &str, name: &str) {
    repo.db()
        .with(|conn| {
            conn.execute(
                "INSERT INTO apiKeys(id,key,name,isActive,createdAt) VALUES(?,?,?,1,?)",
                rusqlite::params![id, key, name, "2026-01-01T00:00:00Z"],
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
            .map(|_| ())
        })
        .expect("seed API key");
}

#[test]
// go: internal/db/teams_test.go::TestTeamCreateAndGetDefaults
fn test_team_create_and_get_defaults() {
    let (_dir, repo) = setup();
    let created = create(&repo, "eng", None, None);
    assert!(repo.get_team("no-such-id").expect("unknown team").is_none());
    assert_eq!(created.status, "active");
    assert_eq!(created.description, "");
    assert!(
        created.max_budget_usd.is_none()
            && created.budget_duration.is_none()
            && created.budget_reset_at.is_none()
            && created.archived_at.is_none()
    );
    assert!(
        !created.id.is_empty()
            && !created.created_at.is_empty()
            && created.created_at == created.updated_at
    );
    assert!(created.created_at.ends_with('Z') && created.created_at.contains('.'));
    let got = repo
        .get_team(&created.id)
        .expect("read team")
        .expect("team row");
    assert_eq!((got.id, got.name), (created.id, "eng".into()));
}

#[test]
// go: internal/db/teams_test.go::TestTeamCreateValidation
fn test_team_create_validation() {
    let (_dir, repo) = setup();
    for (label, input) in [
        ("empty name", team("   ", None, None)),
        ("long name", team(&"x".repeat(201), None, None)),
        ("amount without duration", team("a", Some(5.0), None)),
        ("duration without amount", team("b", None, Some("1d"))),
        ("negative amount", team("c", Some(-1.0), Some("1d"))),
        ("zero amount", team("d", Some(0.0), Some("1d"))),
        ("unknown duration", team("e", Some(5.0), Some("2d"))),
    ] {
        let mut input = input;
        assert!(repo.create_team(&mut input).is_err(), "{label}");
    }
    let mut boundary = team(&"x".repeat(200), None, None);
    repo.create_team(&mut boundary)
        .expect("200-character team name");
}

#[test]
// go: internal/db/teams_test.go::TestTeamCreateBudgetMintsReset
fn test_team_create_budget_mints_reset() {
    let (_dir, repo) = setup();
    let before = Utc::now();
    let created = create(&repo, "budgeted", Some(25.0), Some("7d"));
    assert_eq!(created.max_budget_usd, Some(25.0));
    assert_eq!(created.budget_duration.as_deref(), Some("7d"));
    let reset = chrono::DateTime::parse_from_rfc3339(
        created.budget_reset_at.as_deref().expect("budget reset"),
    )
    .expect("parse reset")
    .with_timezone(&Utc);
    let delta = reset - before;
    assert!(
        delta >= Duration::days(7) - Duration::milliseconds(5)
            && delta <= Duration::days(7) + Duration::minutes(1),
        "reset delta {delta}"
    );
}

#[test]
// go: internal/db/teams_test.go::TestTeamDuplicateNameCaseInsensitive
fn test_team_duplicate_name_case_insensitive() {
    let (_dir, repo) = setup();
    create(&repo, "eng", None, None);
    for duplicate in ["eng", "ENG"] {
        let mut duplicate = team(duplicate, None, None);
        assert!(
            repo.create_team(&mut duplicate).is_err(),
            "duplicate name accepted"
        );
    }
}

#[test]
// go: internal/db/teams_test.go::TestTeamUpdateBudgetRules
fn test_team_update_budget_rules() {
    let (_dir, repo) = setup();
    let created = create(&repo, "u", None, None);
    let enabled = repo
        .update_team(
            &created.id,
            &TeamUpdate {
                max_budget_usd_present: true,
                max_budget_usd: Some(10.0),
                budget_duration_present: true,
                budget_duration: Some("1d".into()),
                ..Default::default()
            },
        )
        .expect("enable budget");
    let first_reset = enabled.budget_reset_at.clone().expect("reset stamped");
    let edited = repo
        .update_team(
            &created.id,
            &TeamUpdate {
                max_budget_usd_present: true,
                max_budget_usd: Some(20.0),
                ..Default::default()
            },
        )
        .expect("edit budget");
    assert_eq!(edited.max_budget_usd, Some(20.0));
    assert_eq!(
        edited.budget_reset_at.as_deref(),
        Some(first_reset.as_str())
    );
    let cleared = repo
        .update_team(
            &created.id,
            &TeamUpdate {
                max_budget_usd_present: true,
                budget_duration_present: true,
                ..Default::default()
            },
        )
        .expect("clear budget");
    assert!(
        cleared.max_budget_usd.is_none()
            && cleared.budget_duration.is_none()
            && cleared.budget_reset_at.is_none()
    );
    assert!(
        repo.update_team(
            &created.id,
            &TeamUpdate {
                max_budget_usd_present: true,
                max_budget_usd: Some(5.0),
                ..Default::default()
            }
        )
        .is_err(),
        "one-sided budget accepted"
    );
    let other = create(&repo, "other", None, None);
    assert!(
        repo.update_team(
            &other.id,
            &TeamUpdate {
                name: Some("U".into()),
                ..Default::default()
            }
        )
        .is_err(),
        "case-insensitive rename collision accepted"
    );
    repo.archive_team(&other.id).expect("archive");
    assert!(
        repo.update_team(
            &other.id,
            &TeamUpdate {
                name: Some("fresh".into()),
                ..Default::default()
            }
        )
        .is_err(),
        "archived team updated"
    );
}

#[test]
// go: internal/db/teams_test.go::TestTeamArchiveClosesBindingsAndIsIdempotent
fn test_team_archive_closes_bindings_and_is_idempotent() {
    let (_dir, repo) = setup();
    let created = create(&repo, "a", None, None);
    seed_key(&repo, "k1", "sk-key-1", "Key 1");
    repo.assign_api_key_billing_team("k1", &created.id)
        .expect("assign");
    std::thread::sleep(std::time::Duration::from_millis(2));
    repo.archive_team(&created.id).expect("archive");
    let archived = repo
        .get_team(&created.id)
        .expect("get archived")
        .expect("team");
    assert_eq!(archived.status, "archived");
    assert!(archived.archived_at.is_some());
    let history = repo.list_api_key_billing_history("k1").expect("history");
    assert_eq!(history.len(), 1);
    assert!(history[0].valid_to.is_some());
    assert!(
        repo.list_team_members(&created.id)
            .expect("members")
            .is_empty()
    );
    assert!(repo.assign_api_key_billing_team("k1", &created.id).is_err());
    repo.archive_team(&created.id).expect("idempotent archive");
    assert!(repo.list_teams(false).expect("active teams").is_empty());
    assert_eq!(repo.list_teams(true).expect("all teams").len(), 1);
}

#[test]
// go: internal/db/teams_test.go::TestAssignUnassignAndBillingHistory
fn test_assign_unassign_and_billing_history() {
    let (_dir, repo) = setup();
    let first = create(&repo, "t1", None, None);
    let second = create(&repo, "t2", None, None);
    seed_key(&repo, "k1", "sk-key-1", "Key 1");
    assert!(repo.assign_api_key_billing_team("k1", "nope").is_err());
    assert!(repo.assign_api_key_billing_team("nope", &first.id).is_err());
    repo.assign_api_key_billing_team("k1", &first.id)
        .expect("assign");
    let history = repo
        .list_api_key_billing_history("k1")
        .expect("first binding");
    assert_eq!(history.len(), 1);
    let members = repo.list_team_members(&first.id).expect("members");
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].api_key_name, "Key 1");
    repo.assign_api_key_billing_team("k1", &first.id)
        .expect("idempotent reassign");
    assert_eq!(
        repo.list_api_key_billing_history("k1")
            .expect("idempotent history")
            .len(),
        1
    );
    let updated = repo.assign_api_key_billing_team_expected("k1", &second.id, Some("stale"));
    assert!(updated.is_err(), "stale assignment expectation accepted");
    std::thread::sleep(std::time::Duration::from_millis(2));
    repo.assign_api_key_billing_team_expected("k1", &second.id, Some(&first.id))
        .expect("expected reassignment");
    let history = repo
        .list_api_key_billing_history("k1")
        .expect("assignment history");
    assert_eq!(history.len(), 2);
    assert_eq!(
        history[0].valid_to.as_deref(),
        Some(history[1].valid_from.as_str())
    );
    assert!(
        repo.list_team_members(&first.id)
            .expect("old members")
            .is_empty()
    );
    assert!(
        !repo
            .unassign_api_key_billing_team("k1", &first.id)
            .expect("wrong-team unassign")
    );
    assert!(
        repo.unassign_api_key_billing_team("k1", &second.id)
            .expect("unassign")
    );
    assert!(
        !repo
            .unassign_api_key_billing_team("k1", &second.id)
            .expect("repeat unassign")
    );
}

#[test]
// go: internal/db/teams_test.go::TestAssignConcurrentDetectionViaUniqueIndex
fn test_assign_concurrent_detection_via_unique_index() {
    let (_dir, repo) = setup();
    let created = create(&repo, "c", None, None);
    seed_key(&repo, "k1", "sk-key-1", "Key 1");
    repo.db().with(|conn| conn.execute("INSERT INTO api_key_billing_team_history(id,api_key_id,team_id,valid_from,created_at) VALUES('rival','k1',?,?,'2026-01-01T00:00:00Z')", rusqlite::params![created.id,"2026-01-01T00:00:00Z"]).map_err(|error| busbar_db::Error::Db(error.to_string())).map(|_| ())).expect("seed rival binding");
    let duplicate = repo.db().with(|conn| conn.execute("INSERT INTO api_key_billing_team_history(id,api_key_id,team_id,valid_from,created_at) VALUES('rival2','k1',?,?,'2026-01-01T00:00:00Z')", rusqlite::params![created.id,"2026-01-01T00:00:00Z"]).map_err(|error| busbar_db::Error::Db(error.to_string())).map(|_| ()));
    assert!(
        duplicate.is_err(),
        "second active binding bypassed partial unique index"
    );
    let history = repo
        .list_api_key_billing_history("k1")
        .expect("read rival binding");
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].id, "rival");
    assert!(history[0].valid_to.is_none());
}

#[test]
// go: internal/db/teams_test.go::TestTeamSpendAttributionAcrossReassignment
fn test_team_spend_attribution_across_reassignment() {
    let (_dir, repo) = setup();
    let old_team = create(&repo, "old", None, None);
    let new_team = create(&repo, "new", None, None);
    seed_key(&repo, "k1", "sk-live-key-0001", "Key 1");
    repo.db().with(|conn| {
        conn.execute("INSERT INTO api_key_billing_team_history(id,api_key_id,team_id,valid_from,valid_to,created_at) VALUES('b1','k1',?,'2026-06-01T00:00:00.000Z','2026-06-15T12:00:00.000Z','2026-06-01T00:00:00.000Z')", [&old_team.id]).map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        conn.execute("INSERT INTO api_key_billing_team_history(id,api_key_id,team_id,valid_from,created_at) VALUES('b2','k1',?,'2026-06-15T12:00:00.000Z','2026-06-15T12:00:00.000Z')", [&new_team.id]).map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        for (ts,key,client,cost,prompt,completion) in [
            ("2026-06-15T10:00:00Z", "sk-live-key-0001", "", 1.0, 100, 200),
            ("2026-06-15T11:59:59Z", "sk-live-key-0001", "", 2.0, 0, 0),
            ("2026-06-15T12:00:01Z", "sk-live-key-0001", "", 4.0, 0, 0),
            ("2026-06-15T13:00:00Z", "", "sk-live-***0001", 8.0, 0, 0),
            ("2026-06-15T13:30:00Z", "sk-other", "", 16.0, 0, 0),
        ] {
            conn.execute("INSERT INTO usageHistory(timestamp,apiKey,clientKey,promptTokens,completionTokens,cost,status) VALUES(?,?,?,?,?,?, 'success')", rusqlite::params![ts,key,client,prompt,completion,cost]).map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        }
        Ok(())
    }).expect("seed billing history and usage");
    let start = "2026-06-15T00:00:00Z";
    let end = "2026-06-16T00:00:00Z";
    assert_eq!(
        repo.spend_for_team_since(&old_team.id, start, end)
            .expect("old team spend"),
        busbar_policy::budget::Spend {
            micros: 3_000_000,
            tokens: 300
        }
    );
    assert_eq!(
        repo.spend_for_team_since(&new_team.id, start, end)
            .expect("new team spend"),
        busbar_policy::budget::Spend {
            micros: 12_000_000,
            tokens: 0
        }
    );
    assert_eq!(
        repo.spend_for_team_since(&new_team.id, start, "2026-06-15T12:00:00Z")
            .expect("pre-assignment spend")
            .micros,
        0
    );
    assert!(
        repo.unassign_api_key_billing_team("k1", &new_team.id)
            .expect("unassign")
    );
    assert_eq!(
        repo.spend_for_team_since(&new_team.id, start, end)
            .expect("historical spend")
            .micros,
        12_000_000
    );
}

#[test]
// go: internal/db/teams_test.go::TestTeamKeyOptionsNoCredentials
fn test_team_key_options_no_credentials() {
    let (_dir, repo) = setup();
    let created = create(&repo, "opt", None, None);
    seed_key(&repo, "k1", "sk-secret-1", "Key 1");
    seed_key(&repo, "k2", "sk-secret-2", "Key 2");
    repo.assign_api_key_billing_team("k1", &created.id)
        .expect("assign key");
    let options = repo.list_team_key_options().expect("list options");
    assert_eq!(options.len(), 2);
    let first = options
        .iter()
        .find(|option| option.id == "k1")
        .expect("first key");
    assert_eq!(first.team_id.as_deref(), Some(created.id.as_str()));
    assert_eq!(first.team_name.as_deref(), Some("opt"));
    assert!(
        options
            .iter()
            .find(|option| option.id == "k2")
            .expect("second key")
            .team_id
            .is_none()
    );
    for option in options {
        let encoded = serde_json::to_string(&option).expect("encode key option");
        assert!(
            !encoded.contains("sk-secret"),
            "credentials leaked in key option: {encoded}"
        );
    }
}

#[test]
// go: internal/db/teams_test.go::TestGetActiveBillingTeamForKey
fn test_get_active_billing_team_for_key() {
    let (_dir, repo) = setup();
    let created = create(&repo, "active", None, None);
    seed_key(&repo, "k1", "sk-key-1", "Key 1");
    assert!(
        repo.get_active_billing_team_for_key("k1")
            .expect("unassigned key")
            .is_none()
    );
    repo.assign_api_key_billing_team("k1", &created.id)
        .expect("assign");
    assert_eq!(
        repo.get_active_billing_team_for_key("k1")
            .expect("active team")
            .expect("assignment")
            .id,
        created.id
    );
    repo.archive_team(&created.id).expect("archive");
    assert!(
        repo.get_active_billing_team_for_key("k1")
            .expect("archived team excluded")
            .is_none()
    );
}
