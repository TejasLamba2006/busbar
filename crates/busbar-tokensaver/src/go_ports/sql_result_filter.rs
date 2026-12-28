use super::fixtures::{MYSQL_SESSION_FIXTURE, PSQL_ERROR_FIXTURE, PSQL_SESSION_FIXTURE};
use super::*;

// go: internal/tokensaver/sql_result_filter_test.go::TestSQLResultFilterKeepsTableAndErrorPayload
#[test]
fn keeps_table_and_error_payload() {
    let got = tool_result("psql demo", PSQL_SESSION_FIXTURE);
    for want in [
        "CREATE TABLE",
        " id | name  |      email       ",
        "----+-------+-------------------",
        "  1 | alice | alice@example.com",
        "  5 | erin  | erin@example.com",
        "(5 rows)",
        "ERROR:  relation \"missing_table\" does not exist",
        "LINE 1: select * from missing_table;",
        "                ^",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
    for noise in [
        "demo=> INSERT INTO",
        "demo=> SELECT * FROM users;;",
        "psql (18.0)",
        "Type \"help\" for help.",
        "mysql>",
    ] {
        assert!(!got.contains(noise), "noise {noise:?}\n{got}");
    }
    assert!(body_line_count(&got) < body_line_count(PSQL_SESSION_FIXTURE));
}

// go: internal/tokensaver/sql_result_filter_test.go::TestSQLResultFilterCollapsesRepeatedCommandTags
#[test]
fn collapses_repeated_command_tags() {
    let got = tool_result("psql demo", PSQL_SESSION_FIXTURE);
    assert_eq!(got.matches("INSERT 0 1").count(), 1, "{got}");
}

// go: internal/tokensaver/sql_result_filter_test.go::TestSQLResultFilterKeepsQueryError
#[test]
fn keeps_query_error() {
    let got = tool_result("psql demo", PSQL_ERROR_FIXTURE);
    for want in [
        "ERROR:  syntax error at or near \";\"",
        "LINE 1: select count(*) from users where email =;",
        "                                                  ^",
        "  1 | alice | alice@example.com",
        "(1 row)",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
}

// go: internal/tokensaver/sql_result_filter_test.go::TestSQLResultFilterMySQLKeepsTableAndError
#[test]
fn mysql_keeps_table_and_error() {
    let got = tool_result("mysql demo", MYSQL_SESSION_FIXTURE);
    for want in [
        "| id | name  | email               |",
        "|  1 | alice | alice@example.com   |",
        "|  2 | bob   | bob@example.com     |",
        "+----+-------+---------------------+",
        "2 rows in set (0.00 sec)",
        "ERROR 1146 (42S02) at line 1: Table 'demo.missing_table' doesn't exist",
        "Query OK, 1 row affected (0.01 sec)",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
    for noise in [
        "Welcome to the MySQL monitor",
        "Your MySQL connection id",
        "Server version:",
        "Copyright (c) 2000",
        "Oracle is a registered trademark",
        "mysql> SELECT",
    ] {
        assert!(!got.contains(noise), "noise {noise:?}\n{got}");
    }
    assert!(body_line_count(&got) < body_line_count(MYSQL_SESSION_FIXTURE));
}

// go: internal/tokensaver/sql_result_filter_test.go::TestSQLResultFilterNoOpOnUnrelatedContent
#[test]
fn no_op_on_unrelated_content() {
    let mut input = String::from("release notes:\n");
    for i in 0..16 {
        input.push_str(&format!("- item {i}: shipped\n"));
    }
    input.push_str("all items green\n");
    assert_eq!(tool_result("cat RELEASE.md", &input), input);
}
