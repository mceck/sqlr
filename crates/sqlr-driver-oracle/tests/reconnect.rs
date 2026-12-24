//! The session carries on after a failed statement, and after a call that was given up.

mod support;

use sqlr_core::{ErrorKind, Execution, Value};

async fn one(conn: &std::sync::Arc<dyn sqlr_core::Connection>) -> String {
    let Execution::Rows(mut rows) = conn
        .relational()
        .unwrap()
        .execute("SELECT 1 FROM dual")
        .await
        .unwrap()
    else {
        panic!("no rows");
    };
    let chunk = rows.next_chunk(10).await.unwrap().unwrap();
    Value::from_cell(chunk.cell(0, 0)).display().into_owned()
}

#[tokio::test]
async fn the_session_survives_a_failed_statement() {
    sqlr_testkit::skip_container_tests!();
    let conn = support::connect().await;
    assert_eq!(one(&conn).await, "1");
    let err = conn
        .relational()
        .unwrap()
        .execute("SELECT * FROM sqlr_no_such_table")
        .await
        .err()
        .expect("the statement fails");
    assert_eq!(err.kind, ErrorKind::Syntax, "{err:?}");
    assert!(err.message.starts_with("ORA-00942"), "{err:?}");
    // The next statements run, repeatedly.
    assert_eq!(one(&conn).await, "1");
    assert!(
        conn.relational()
            .unwrap()
            .execute("DROP TABLE sqlr_no_such_table")
            .await
            .is_err()
    );
    assert_eq!(one(&conn).await, "1");
    assert!(conn.ping().await.is_ok());
}

#[tokio::test]
async fn a_call_given_up_halfway_does_not_answer_the_next_one() {
    sqlr_testkit::skip_container_tests!();
    let conn = support::connect().await;
    let sleep = conn
        .relational()
        .unwrap()
        .execute("BEGIN DBMS_SESSION.SLEEP(1); END;");
    let given_up = tokio::time::timeout(std::time::Duration::from_millis(200), sleep).await;
    assert!(given_up.is_err());
    assert_eq!(one(&conn).await, "1");
}
