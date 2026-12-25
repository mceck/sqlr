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
