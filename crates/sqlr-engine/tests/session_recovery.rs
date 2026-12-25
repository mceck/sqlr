//! A tab's session recovers from a server that stopped answering: a statement the server
//! never ends must not leave the tab unable to run anything else.

use std::sync::Arc;
use std::time::Duration;

use sqlr_core::{
    CommitMode, ConnectionProfile, DriverError, Endpoint, ErrorKind, Secrets, TableColumn,
    TableInfo, TableRef, TransferOptions,
};
use sqlr_engine::{
    DriverRegistry, Engine, JobOutcome, LoadState, QueryId, QueryStatus, SessionKey, SessionStatus,
    TxPhase,
};
use sqlr_testkit::{FakeDriver, FakeScript};

use crate::support;
use support::{TIMEOUT, config, dev, no_repaint, wait_until};

/// The engine gives a connection up this long after an unanswered cancel.
const GRACE: Duration = Duration::from_millis(200);

/// An engine whose statements containing "hang" never get an answer, with tab 1's session.
fn hanging(profile: ConnectionProfile) -> (Engine, Arc<FakeDriver>, SessionKey) {
    let fake = FakeDriver::new(FakeScript {
        rows: 10,
        hang_matching: Some("hang".into()),
        ..Default::default()
    });
    let mut drivers = DriverRegistry::default();
    drivers.register(fake.clone());
    let engine = Engine::new(drivers, no_repaint());
    engine.set_cancel_grace(GRACE);
    engine.connect(config("c", "fake"), Secrets::default(), profile);
    assert!(wait_until(TIMEOUT, || matches!(
        engine.session_status("c"),
        Some(SessionStatus::Connected(_))
    )));
    let key = engine.session("c", Some(1));
    (engine, fake, key)
}

fn status(engine: &Engine, q: QueryId) -> QueryStatus {
    engine.result(q).expect("result").read().status.clone()
}

fn settled(engine: &Engine, q: QueryId) -> QueryStatus {
    assert!(
        wait_until(TIMEOUT, || status(engine, q) != QueryStatus::Running),
        "query {q:?} still running"
    );
    status(engine, q)
}

fn messages(engine: &Engine, q: QueryId) -> Vec<String> {
    let result = engine.result(q).expect("result");
    let r = result.read();
    r.messages.iter().map(|m| m.text.clone()).collect()
}

/// Starts a statement the server never answers and waits until the driver has it.
fn start_hanging(engine: &Engine, fake: &FakeDriver, key: &SessionKey) -> QueryId {
    let before = fake.executed().len();
    let q = engine.execute_in(key, None, "select hang".into(), 100);
    assert!(
        wait_until(TIMEOUT, || fake.executed().len() > before),
        "the statement never reached the driver"
    );
    assert_eq!(status(engine, q), QueryStatus::Running);
    q
}

#[test]
fn a_cancel_the_server_never_answers_frees_the_tab() {
    let (engine, fake, key) = hanging(dev());
    let stuck = start_hanging(&engine, &fake, &key);

    engine.cancel(stuck);
    let operation = || {
        engine
            .operations()
            .into_iter()
            .find(|o| o.label == "select hang")
            .expect("the operation of the statement")
            .state
    };
    assert_eq!(operation(), sqlr_engine::OperationState::Cancelling);
    assert_eq!(settled(&engine, stuck), QueryStatus::Cancelled);
    assert!(
        messages(&engine, stuck)
            .iter()
            .any(|m| m.contains("did not answer the cancel")),
        "{:?}",
        messages(&engine, stuck)
    );
    // The engine no longer waits for the server, and does not say it does.
    assert!(
        wait_until(Duration::from_secs(1), || operation()
            == sqlr_engine::OperationState::Cancelled),
        "{:?}",
        operation()
    );

    // The next statement on the tab runs on a new connection.
    let next = engine.execute_in(&key, None, "select 1".into(), 100);
    assert!(
        matches!(settled(&engine, next), QueryStatus::Ready { .. }),
        "{:?}",
        status(&engine, next)
    );
    assert_eq!(fake.connects().len(), 3, "explorer, tab, and the tab again");
}

#[test]
fn rerunning_a_tab_whose_statement_never_ends_works() {
    // What a tab does on Run: close the previous result, then execute.
    let (engine, fake, key) = hanging(dev());
    let stuck = start_hanging(&engine, &fake, &key);
    engine.close_result(stuck);

    let next = engine.execute_in(&key, None, "select 1".into(), 100);
    assert!(
        matches!(settled(&engine, next), QueryStatus::Ready { .. }),
        "{:?}",
        status(&engine, next)
    );
    assert!(
        messages(&engine, next)
            .iter()
            .any(|m| m.contains("ran on a new connection")),
        "{:?}",
        messages(&engine, next)
    );
}

#[test]
fn a_statement_queued_behind_a_stuck_one_cancels_at_once() {
    let (engine, fake, key) = hanging(dev());
    let _stuck = start_hanging(&engine, &fake, &key);
    let queued = engine.execute_in(&key, None, "select 1".into(), 100);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(status(&engine, queued), QueryStatus::Running);

    engine.cancel(queued);
    // Long before any grace: the queued statement never reached the server.
    assert!(
        wait_until(Duration::from_millis(100), || status(&engine, queued)
            == QueryStatus::Cancelled),
        "{:?}",
        status(&engine, queued)
    );
    assert_eq!(fake.executed(), ["select hang"]);
}

/// The plan asked for while a stopped statement still holds the connection comes from the
/// connection that replaces it.
#[test]
fn an_explain_behind_a_stuck_statement_gets_a_new_connection() {
    let (engine, fake, key) = hanging(dev());
    let stuck = start_hanging(&engine, &fake, &key);
    engine.cancel(stuck);
    let job = engine.explain(&key, "select 1".into(), false);
    assert!(wait_until(TIMEOUT, || engine
        .job(job)
        .is_some_and(|j| j.outcome.is_some())));
    let outcome = engine.job(job).unwrap().outcome.unwrap();
    // The fake has no plans: what matters is who says so.
    assert!(
        matches!(&outcome, JobOutcome::Failed(e) if e.kind != ErrorKind::Connection),
        "{outcome:?}"
    );
    assert_eq!(status(&engine, stuck), QueryStatus::Cancelled);
}

#[test]
fn a_statement_queued_inside_a_lost_transaction_is_not_moved() {
    let (engine, fake, key) = hanging(ConnectionProfile {
        commit_mode: CommitMode::Manual,
        ..dev()
    });
    let stuck = start_hanging(&engine, &fake, &key);
    assert!(wait_until(TIMEOUT, || engine
        .transaction(&key)
        .is_some_and(|t| t.phase == TxPhase::Open)));
    let queued = engine.execute_in(&key, None, "select 1".into(), 100);

    engine.cancel(stuck);
    assert_eq!(settled(&engine, stuck), QueryStatus::Cancelled);
    // It belonged to the transaction the dropped connection took with it.
    let QueryStatus::Failed(e) = settled(&engine, queued) else {
        panic!("{:?}", status(&engine, queued));
    };
    assert_eq!(e.kind, ErrorKind::Connection);
    assert!(
        messages(&engine, stuck)
            .iter()
            .any(|m| m.contains("The transaction was lost")),
        "{:?}",
        messages(&engine, stuck)
    );
    assert_eq!(engine.transaction(&key).unwrap().phase, TxPhase::Idle);

    // The tab works again.
    let next = engine.execute_in(&key, None, "select 2".into(), 100);
    assert!(matches!(settled(&engine, next), QueryStatus::Ready { .. }));
}

#[test]
fn a_cancel_the_server_answers_keeps_the_connection() {
    let fake = FakeDriver::new(FakeScript {
        rows: 10,
        block_on_fetch: true,
        ..Default::default()
    });
    let mut drivers = DriverRegistry::default();
    drivers.register(fake.clone());
    let engine = Engine::new(drivers, no_repaint());
    engine.set_cancel_grace(GRACE);
    engine.connect(config("c", "fake"), Secrets::default(), dev());
    let key = engine.session("c", Some(1));
    let q = engine.execute_in(&key, None, "select 1".into(), 100);
    assert!(wait_until(TIMEOUT, || fake.blocked_fetches() == 1));
    engine.cancel(q);
    assert_eq!(settled(&engine, q), QueryStatus::Cancelled);

    std::thread::sleep(GRACE * 3);
    let next = engine.execute_in(&key, None, "select 2".into(), 100);
    // Blocks again on the fake; what matters is that it ran on the same connection.
    assert!(wait_until(TIMEOUT, || fake.blocked_fetches() == 2));
    engine.cancel(next);
    assert_eq!(settled(&engine, next), QueryStatus::Cancelled);
    assert_eq!(fake.connects().len(), 2, "explorer and tab only");
}

#[test]
fn a_cancel_that_ends_the_server_session_is_a_cancel() {
    // SQL Server cancels with `KILL`: the statement fails as a lost connection.
    let fake = FakeDriver::new(FakeScript {
        rows: 10,
        block_fetch_matching: Some("slow".into()),
        cancel_closes_connection: true,
        ..Default::default()
    });
    let mut drivers = DriverRegistry::default();
    drivers.register(fake.clone());
    let engine = Engine::new(drivers, no_repaint());
    engine.connect(config("c", "fake"), Secrets::default(), dev());
    let key = engine.session("c", Some(1));
    let q = engine.execute_in(&key, None, "select slow".into(), 100);
    assert!(wait_until(TIMEOUT, || fake.blocked_fetches() == 1));

    engine.cancel(q);
    assert_eq!(settled(&engine, q), QueryStatus::Cancelled);
    // A cancelled read is never run again on a new connection.
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(fake.executed(), ["select slow"]);

    // The next statement reconnects instead of failing on the ended session.
    let next = engine.execute_in(&key, None, "select 1".into(), 100);
    assert!(matches!(settled(&engine, next), QueryStatus::Ready { .. }));
    assert_eq!(fake.connects().len(), 3, "explorer, tab, and the tab again");
}

#[test]
fn a_write_after_an_open_result_whose_connection_died_runs_on_a_new_one() {
    let fake = FakeDriver::new(FakeScript {
        rows: 1200,
        close_fails_matching: Some("big".into()),
        ..Default::default()
    });
    let mut drivers = DriverRegistry::default();
    drivers.register(fake.clone());
    let engine = Engine::new(drivers, no_repaint());
    engine.connect(config("c", "fake"), Secrets::default(), dev());
    let key = engine.session("c", Some(1));
    let open = engine.execute_in(&key, None, "select big".into(), 100);
    assert_eq!(settled(&engine, open), QueryStatus::Ready { more: true });
    // The explorer connects by itself, and may be the slower of the two.
    assert!(
        wait_until(TIMEOUT, || fake.connects().len() == 2),
        "explorer and tab"
    );

    // Closing the open result finds the connection gone before the write reaches it.
    let write = engine.execute_in(&key, None, "insert into t values (1)".into(), 100);
    assert!(
        matches!(settled(&engine, write), QueryStatus::Ready { .. }),
        "{:?}",
        status(&engine, write)
    );
    assert_eq!(fake.connects().len(), 3, "the tab reconnected");
    assert_eq!(fake.executed(), ["select big", "insert into t values (1)"]);
    assert!(
        messages(&engine, write)
            .iter()
            .any(|m| m == "Connection restored"),
        "{:?}",
        messages(&engine, write)
    );
}

#[test]
fn a_write_after_a_dead_open_result_inside_a_transaction_fails() {
    let fake = FakeDriver::new(FakeScript {
        rows: 1200,
        close_fails_matching: Some("big".into()),
        ..Default::default()
    });
    let mut drivers = DriverRegistry::default();
    drivers.register(fake.clone());
    let engine = Engine::new(drivers, no_repaint());
    engine.connect(
        config("c", "fake"),
        Secrets::default(),
        ConnectionProfile {
            commit_mode: CommitMode::Manual,
            ..dev()
        },
    );
    let key = engine.session("c", Some(1));
    let open = engine.execute_in(&key, None, "select big".into(), 100);
    assert_eq!(settled(&engine, open), QueryStatus::Ready { more: true });

    let write = engine.execute_in(&key, None, "insert into t values (1)".into(), 100);
    let QueryStatus::Failed(e) = settled(&engine, write) else {
        panic!("{:?}", status(&engine, write));
    };
    assert_eq!(e.kind, ErrorKind::Connection);
    assert!(
        !fake.executed().iter().any(|s| s.starts_with("insert")),
        "{:?}",
        fake.executed()
    );
    assert!(
        messages(&engine, write)
            .iter()
            .any(|m| m.contains("The transaction was lost")),
        "{:?}",
        messages(&engine, write)
    );
}

#[test]
fn a_statement_queued_inside_a_transaction_the_connection_lost_does_not_run() {
    let fake = FakeDriver::new(FakeScript {
        affected: Some(1),
        connection_error_matching: Some("boom".into()),
        ..Default::default()
    });
    let mut drivers = DriverRegistry::default();
    drivers.register(fake.clone());
    let engine = Engine::new(drivers, no_repaint());
    engine.connect(config("c", "fake"), Secrets::default(), dev());
    let key = engine.session("c", Some(1));
    let begin = engine.execute_in(&key, None, "begin".into(), 100);
    assert!(matches!(settled(&engine, begin), QueryStatus::Ready { .. }));

    // Issued together: the second waits behind the first, whose connection drops.
    let lost = engine.execute_in(&key, None, "insert into t values ('boom')".into(), 100);
    let queued = engine.execute_in(&key, None, "insert into t values (2)".into(), 100);
    assert!(matches!(settled(&engine, lost), QueryStatus::Failed(_)));
    let QueryStatus::Failed(e) = settled(&engine, queued) else {
        panic!("{:?}", status(&engine, queued));
    };
    assert_eq!(e.kind, ErrorKind::Connection);
    // On a new connection it would have committed on its own, outside the transaction.
    assert!(
        !fake.executed().iter().any(|s| s.contains("(2)")),
        "{:?}",
        fake.executed()
    );
    assert_eq!(engine.transaction(&key).unwrap().phase, TxPhase::Idle);
}

#[test]
fn a_transfer_preview_reruns_a_read_the_server_closed_while_idle() {
    let fake = FakeDriver::new(FakeScript {
        rows: 3,
        connection_error_once: Some("SELECT * FROM".into()),
        ..Default::default()
    });
    let mut drivers = DriverRegistry::default();
    drivers.register(fake.clone());
    let engine = Engine::new(drivers, no_repaint());
    engine.connect(config("c", "fake"), Secrets::default(), dev());
    assert!(wait_until(TIMEOUT, || matches!(
        engine.session_status("c"),
        Some(SessionStatus::Connected(_))
    )));

    let job = engine.probe_source(
        Endpoint::Table {
            conn: "c".into(),
            table: TableRef {
                database: None,
                schema: None,
                name: "t".into(),
            },
        },
        TransferOptions::default(),
    );
    assert!(wait_until(TIMEOUT, || engine
        .job(job)
        .is_some_and(|j| j.outcome.is_some())));
    match engine.job(job).unwrap().outcome.unwrap() {
        JobOutcome::Probed(probe) => assert_eq!(probe.rows.len(), 3),
        other => panic!("the preview must recover on a new connection: {other:?}"),
    }
    assert_eq!(
        fake.executed()
            .iter()
            .filter(|sql| sql.starts_with("SELECT * FROM"))
            .count(),
        2,
        "{:?}",
        fake.executed()
    );
    assert_eq!(fake.connects().len(), 2, "the explorer session reconnected");
}

#[test]
fn a_preview_that_loses_the_connection_while_reading_fails_the_session() {
    let fake = FakeDriver::new(FakeScript {
        rows: 3,
        fail_after_chunks: Some((
            0,
            DriverError::new(
                ErrorKind::Connection,
                "server closed the connection unexpectedly",
            ),
        )),
        ..Default::default()
    });
    let mut drivers = DriverRegistry::default();
    drivers.register(fake);
    let engine = Engine::new(drivers, no_repaint());
    engine.connect(config("c", "fake"), Secrets::default(), dev());
    assert!(wait_until(TIMEOUT, || matches!(
        engine.session_status("c"),
        Some(SessionStatus::Connected(_))
    )));

    let job = engine.probe_source(
        Endpoint::Table {
            conn: "c".into(),
            table: TableRef {
                database: None,
                schema: None,
                name: "t".into(),
            },
        },
        TransferOptions::default(),
    );
    assert!(wait_until(TIMEOUT, || engine
        .job(job)
        .is_some_and(|j| j.outcome.is_some())));
    match engine.job(job).unwrap().outcome.unwrap() {
        JobOutcome::Failed(e) => assert_eq!(e.kind, ErrorKind::Connection, "{e:?}"),
        other => panic!("the read must report the connection it lost: {other:?}"),
    }
    assert!(
        matches!(engine.session_status("c"), Some(SessionStatus::Failed(_))),
        "the next preview must reconnect"
    );
}

#[test]
fn describing_a_table_after_a_lost_connection_reconnects() {
    let table = TableRef {
        database: None,
        schema: None,
        name: "orders".into(),
    };
    let info = TableInfo {
        table: table.clone(),
        columns: vec![TableColumn {
            automatic: false,
            name: "id".into(),
            type_name: "int8".into(),
            nullable: false,
            default: None,
            generated: false,
        }],
        primary_key: vec!["id".into()],
        unique_keys: Vec::new(),
    };
    let fake = FakeDriver::new(FakeScript {
        tables: vec![info.clone()],
        connection_error_matching: Some("select fail".into()),
        ..Default::default()
    });
    let mut drivers = DriverRegistry::default();
    drivers.register(fake);
    let engine = Engine::new(drivers, no_repaint());
    engine.connect(config("c", "fake"), Secrets::default(), dev());
    assert!(wait_until(TIMEOUT, || matches!(
        engine.session_status("c"),
        Some(SessionStatus::Connected(_))
    )));

    let lost = engine.execute("c", "select fail".into(), 100);
    assert!(matches!(settled(&engine, lost), QueryStatus::Failed(_)));
    assert!(wait_until(TIMEOUT, || matches!(
        engine.session_status("c"),
        Some(SessionStatus::Failed(_))
    )));

    engine.describe(&SessionKey::meta("c"), table.clone());
    assert!(
        wait_until(TIMEOUT, || matches!(
            engine.table_info("c", &table),
            Some(LoadState::Ready(_))
        )),
        "describing the target must reconnect: {:?}",
        engine.table_info("c", &table)
    );
    assert_eq!(engine.table_info("c", &table), Some(LoadState::Ready(info)));
}

/// An engine whose connects fail with `error`, once the explorer session reported it.
fn refusing(error: DriverError) -> (Engine, Arc<FakeDriver>) {
    let fake = FakeDriver::new(FakeScript {
        connect_error: Some(error),
        ..Default::default()
    });
    let mut drivers = DriverRegistry::default();
    drivers.register(fake.clone());
    let engine = Engine::new(drivers, no_repaint());
    engine.connect(config("c", "fake"), Secrets::default(), dev());
    assert!(wait_until(TIMEOUT, || matches!(
        engine.session_status("c"),
        Some(SessionStatus::Failed(_))
    )));
    (engine, fake)
}

#[test]
fn a_run_that_cannot_connect_says_why_after_one_attempt() {
    let refused = DriverError::new(ErrorKind::Auth, "password authentication failed");
    let (engine, fake) = refusing(refused.clone());
    assert_eq!(fake.connects().len(), 1);

    let q = engine.execute_in(&engine.session("c", Some(1)), None, "select 1".into(), 100);
    assert_eq!(settled(&engine, q), QueryStatus::Failed(refused));
    assert_eq!(
        fake.connects().len(),
        2,
        "the tab's own session logs in once: a server locks accounts that keep failing"
    );
}

#[test]
fn a_job_on_a_refused_explorer_session_says_why_without_another_login() {
    let refused = DriverError::new(ErrorKind::Auth, "password authentication failed");
    let (engine, fake) = refusing(refused.clone());

    let job = engine.admin_snapshot("c", sqlr_engine::AdminQuery::Sessions);
    assert!(wait_until(TIMEOUT, || engine
        .job(job)
        .is_some_and(|j| j.outcome.is_some())));
    assert_eq!(
        engine.job(job).and_then(|j| j.outcome),
        Some(JobOutcome::Failed(refused))
    );
    assert_eq!(fake.connects().len(), 1);
}

#[test]
fn an_admin_tab_reconnects_after_a_lost_connection() {
    let fake = FakeDriver::new(FakeScript {
        connection_error_matching: Some("select fail".into()),
        ..Default::default()
    });
    let mut drivers = DriverRegistry::default();
    drivers.register(fake.clone());
    let engine = Engine::new(drivers, no_repaint());
    engine.connect(config("c", "fake"), Secrets::default(), dev());
    let lost = engine.execute("c", "select fail".into(), 100);
    assert!(matches!(settled(&engine, lost), QueryStatus::Failed(_)));
    let before = fake.connects().len();

    let job = engine.admin_snapshot("c", sqlr_engine::AdminQuery::Sessions);
    assert!(wait_until(TIMEOUT, || engine
        .job(job)
        .is_some_and(|j| j.outcome.is_some())));
    let outcome = engine.job(job).and_then(|j| j.outcome);
    assert_eq!(fake.connects().len(), before + 1, "{outcome:?}");
    assert!(
        matches!(
            engine.session_status("c"),
            Some(SessionStatus::Connected(_))
        ),
        "{outcome:?}"
    );
}

#[test]
fn a_script_that_goes_on_after_errors_logs_in_once() {
    let refused = DriverError::new(ErrorKind::Auth, "password authentication failed");
    let (engine, fake) = refusing(refused);
    let key = engine.session("c", Some(1));
    let id = engine.execute_script_in(
        &key,
        None,
        vec!["select 1".into(), "select 2".into(), "select 3".into()],
        100,
        sqlr_engine::ScriptOnError::Continue,
    );
    let script = engine.script(id).expect("the script");
    assert!(wait_until(TIMEOUT, || script.read().running.is_none()
        && !script.read().output.is_empty()));
    assert_eq!(fake.connects().len(), 2, "{:?}", script.read().output);
}
