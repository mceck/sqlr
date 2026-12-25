//! The object editors' engine path against MySQL 8.4 and MariaDB 11.4.

// One helper for every driver suite.
#[path = "../../sqlr-engine/tests/drivers/engine_objects.rs"]
mod engine_objects;
use crate::support;

use std::time::{Duration, Instant};

use sqlr_driver_mysql::MysqlDriver;
use sqlr_engine::{
    DriverRegistry, Engine, QueryId, QueryStatus, SessionKey, SessionStatus, TxPhase,
};
use support::Server;

fn create_alter_drop(server: Server) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (container, cfg, sec) = rt.block_on(support::start(server));
    let database = cfg.values["database"].clone();
    engine_objects::create_alter_drop(MysqlDriver::new(), cfg, sec, &database, "int");
    rt.block_on(async move { drop(container) });
}

#[test]
fn engine_creates_alters_and_drops_a_table_mysql() {
    sqlr_testkit::skip_container_tests!("MYSQL");
    create_alter_drop(Server::MySql);
}

#[test]
fn engine_creates_alters_and_drops_a_table_mariadb() {
    sqlr_testkit::skip_container_tests!("MARIADB");
    create_alter_drop(Server::MariaDb);
}

fn wait(done: &dyn Fn() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    done()
}

/// Both servers undo the whole transaction of a deadlock's victim. One still shown as open
/// would let the next writes commit by themselves.
fn a_deadlock_closes_the_transaction(server: Server) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (container, cfg, sec) = rt.block_on(support::start(server));
    let mut drivers = DriverRegistry::default();
    drivers.register(MysqlDriver::new());
    let engine = Engine::new(drivers, std::sync::Arc::new(|| {}));
    for id in ["victim", "other"] {
        let mut cfg = cfg.clone();
        cfg.id = id.into();
        engine.connect(
            cfg,
            sec.clone(),
            sqlr_core::ConnectionProfile::builtins().remove(0),
        );
        assert!(wait(&|| matches!(
            engine.session_status(id),
            Some(SessionStatus::Connected(_))
        )));
    }
    let (victim, other) = (SessionKey::meta("victim"), SessionKey::meta("other"));
    let start = |key: &SessionKey, sql: &str| engine.execute_in(key, None, sql.into(), 100);
    let ends = |q: QueryId| {
        assert!(wait(&|| engine
            .result(q)
            .is_some_and(|r| r.read().status != QueryStatus::Running)));
        let result = engine.result(q).unwrap();
        let result = result.read();
        let said: Vec<String> = result.messages.iter().map(|m| m.text.clone()).collect();
        (matches!(result.status, QueryStatus::Ready { .. }), said)
    };
    let run = |key: &SessionKey, sql: &str| {
        let (ok, said) = ends(start(key, sql));
        assert!(ok, "{sql}: {said:?}");
    };
    run(&victim, "CREATE TABLE locks (id INT PRIMARY KEY, n INT)");
    run(&victim, "INSERT INTO locks VALUES (1, 0), (2, 0)");
    run(&victim, "CREATE TABLE weight (id INT PRIMARY KEY)");

    // An error that leaves the transaction open leaves it open here too.
    run(&victim, "BEGIN");
    assert!(!ends(start(&victim, "SELECT * FROM missing")).0);
    assert_eq!(engine.transaction(&victim).unwrap().phase, TxPhase::Open);
    run(&victim, "ROLLBACK");

    run(&victim, "BEGIN");
    run(&victim, "UPDATE locks SET n = 1 WHERE id = 1");
    run(&other, "BEGIN");
    // The server undoes the transaction with fewer changes.
    run(
        &other,
        "INSERT INTO weight VALUES (1),(2),(3),(4),(5),(6),(7),(8)",
    );
    run(&other, "UPDATE locks SET n = 2 WHERE id = 2");
    let waiting = start(&other, "UPDATE locks SET n = 2 WHERE id = 1");
    std::thread::sleep(Duration::from_millis(300));
    let (ok, said) = ends(start(&victim, "UPDATE locks SET n = 1 WHERE id = 2"));
    assert!(!ok, "no deadlock");
    assert!(ends(waiting).0);
    assert!(
        said.iter()
            .any(|m| m.contains("rolled back the whole transaction")),
        "{said:?}"
    );
    assert_eq!(engine.transaction(&victim).unwrap().phase, TxPhase::Idle);
    run(&other, "ROLLBACK");
    rt.block_on(async move { drop(container) });
}

#[test]
fn a_deadlock_closes_the_transaction_mysql() {
    sqlr_testkit::skip_container_tests!("MYSQL");
    a_deadlock_closes_the_transaction(Server::MySql);
}

#[test]
fn a_deadlock_closes_the_transaction_mariadb() {
    sqlr_testkit::skip_container_tests!("MARIADB");
    a_deadlock_closes_the_transaction(Server::MariaDb);
}

/// A load sends many rows in one statement where the table undoes a refused one: MyISAM
/// keeps the rows before the bad one, and writing them again would repeat them.
fn a_load_writes_many_rows_at_once(server: Server) {
    use sqlr_core::{Endpoint, TableRef, TransferOptions, TransferSpec, Value};
    use sqlr_engine::JobOutcome;
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (container, cfg, sec) = rt.block_on(support::start(server));
    let database = cfg.values["database"].clone();
    let conn = cfg.id.clone();
    let mut drivers = DriverRegistry::default();
    drivers.register(MysqlDriver::new());
    let engine = Engine::new(drivers, std::sync::Arc::new(|| {}));
    engine.connect(cfg, sec, sqlr_core::ConnectionProfile::builtins().remove(0));
    assert!(wait(&|| matches!(
        engine.session_status(&conn),
        Some(SessionStatus::Connected(_))
    )));
    let run = |sql: &str| {
        let q = engine.execute_in(&SessionKey::meta(&conn), None, sql.into(), 100);
        assert!(wait(&|| engine
            .result(q)
            .is_some_and(|r| r.read().status != QueryStatus::Running)));
        let result = engine.result(q).unwrap();
        let result = result.read();
        assert!(
            matches!(result.status, QueryStatus::Ready { .. }),
            "{sql}: {:?}",
            result.status
        );
        // The last column of the first row.
        let last = result.rows.columns().len().checked_sub(1)?;
        result.rows.cell(0, last).map(Value::from_cell)
    };
    let inserts = || match run("SHOW SESSION STATUS LIKE 'Com_stmt_execute'") {
        Some(Value::Text(n)) => n.parse::<i64>().unwrap(),
        other => panic!("{other:?}"),
    };
    for engine_name in ["InnoDB", "MyISAM"] {
        run(&format!(
            "CREATE TABLE many_{engine_name} (n TINYINT NOT NULL, name VARCHAR(20)) \
             ENGINE = {engine_name}"
        ));
        let before = inserts();
        let job = engine.transfer(TransferSpec {
            source: Endpoint::Query {
                conn: conn.clone(),
                database: None,
                // The row 151 does not fit the column.
                sql: "WITH RECURSIVE s AS (SELECT 1 AS i UNION ALL SELECT i + 1 FROM s \
                      WHERE i < 300) SELECT IF(i = 151, 1000, 5) AS n, \
                      CONCAT('n', i) AS name FROM s"
                    .into(),
            },
            target: Endpoint::Table {
                conn: conn.clone(),
                table: TableRef {
                    database: None,
                    schema: Some(database.clone()),
                    name: format!("many_{engine_name}"),
                },
            },
            mapping: Vec::new(),
            options: TransferOptions {
                skip_bad_rows: true,
                ..TransferOptions::default()
            },
        });
        assert!(wait(&|| engine
            .job(job)
            .is_some_and(|j| j.outcome.is_some())));
        let outcome = engine.job(job).unwrap().outcome.unwrap();
        let JobOutcome::Imported {
            written, rejected, ..
        } = &outcome
        else {
            panic!("{outcome:?}")
        };
        assert_eq!((*written, rejected.len()), (299, 1), "{engine_name}");
        assert_eq!(rejected[0].0, 151);
        assert_eq!(
            run(&format!("SELECT COUNT(*) FROM many_{engine_name}")),
            Some(Value::Int(299)),
            "{engine_name}"
        );
        // 2 full groups, 1 tried again row by row.
        let sent = inserts() - before;
        match engine_name {
            "InnoDB" => assert!(sent < 120, "{sent}"),
            _ => assert!(sent >= 300, "{sent}"),
        }
    }
    rt.block_on(async move { drop(container) });
}

#[test]
fn a_load_writes_many_rows_at_once_mysql() {
    sqlr_testkit::skip_container_tests!("MYSQL");
    a_load_writes_many_rows_at_once(Server::MySql);
}

#[test]
fn a_load_writes_many_rows_at_once_mariadb() {
    sqlr_testkit::skip_container_tests!("MARIADB");
    a_load_writes_many_rows_at_once(Server::MariaDb);
}
