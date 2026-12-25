//! What a statement answers: every type, large results, errors with their reason and
//! place, compile errors and `DBMS_OUTPUT`.

mod support;

use std::sync::Arc;

use sqlr_core::{ColumnKind, Connection, DriverError, ErrorKind, Execution, NodePath, Value};
use sqlr_testkit::unique_name;

async fn run(conn: &Arc<dyn Connection>, sql: &str) {
    conn.relational()
        .unwrap()
        .execute(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
}

async fn failure(conn: &Arc<dyn Connection>, sql: &str) -> DriverError {
    conn.relational()
        .unwrap()
        .execute(sql)
        .await
        .err()
        .unwrap_or_else(|| panic!("{sql} must fail"))
}

/// The columns (name and type) and the rows of a query, read in pages of `page` rows.
async fn read(
    conn: &Arc<dyn Connection>,
    sql: &str,
    page: usize,
) -> (Vec<(String, String, ColumnKind)>, Vec<Vec<Value>>) {
    let Execution::Rows(mut stream) = conn
        .relational()
        .unwrap()
        .execute(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
    else {
        panic!("{sql}: no rows");
    };
    let columns = stream
        .columns()
        .iter()
        .map(|c| (c.name.clone(), c.type_name.clone(), c.kind))
        .collect();
    let mut rows = Vec::new();
    while let Some(chunk) = stream.next_chunk(page).await.unwrap() {
        for row in 0..chunk.len() {
            rows.push(
                (0..chunk.columns().len())
                    .map(|col| Value::from_cell(chunk.cell(row, col)))
                    .collect(),
            );
        }
    }
    stream.close().await.unwrap();
    (columns, rows)
}

/// A page is read in a time that grows with its size, not with the square of it: these 20 MB
/// took 13 s in a release build.
#[tokio::test]
async fn a_page_of_many_megabytes_does_not_take_seconds() {
    sqlr_testkit::skip_container_tests!();
    let conn = support::connect().await;
    let columns: Vec<String> = (0..20)
        .map(|c| format!("rpad(to_char(level * {c} + level), 1000, to_char(level)) c{c}"))
        .collect();
    let sql = format!(
        "select {} from dual connect by level <= 1100",
        columns.join(", ")
    );
    let start = std::time::Instant::now();
    let (_, rows) = read(&conn, &sql, 1000).await;
    assert_eq!(rows.len(), 1100);
    let Value::Text(last) = &rows[1099][19] else {
        panic!("{:?}", rows[1099][19]);
    };
    assert_eq!(last.len(), 1000);
    assert!(last.starts_with("22000"), "{last}");
    assert!(
        start.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

/// Column, declared type, literal, the value read, the type name shown.
fn samples() -> Vec<(&'static str, &'static str, Value, &'static str)> {
    let long = "TIMESTAMP '2026-12-24 10:11:12.123456789'";
    vec![
        ("NUMBER", "-0.000001", text("-0.000001"), "NUMBER"),
        ("NUMBER(10,2)", "99.5", text("99.5"), "NUMBER(10,2)"),
        ("FLOAT", "3.25", text("3.25"), "FLOAT"),
        ("BINARY_FLOAT", "1.1f", Value::Float(1.1), "BINARY_FLOAT"),
        (
            "BINARY_DOUBLE",
            "-2.5d",
            Value::Float(-2.5),
            "BINARY_DOUBLE",
        ),
        ("NCHAR(2)", "N'日本'", text("日本"), "NCHAR(2)"),
        ("NVARCHAR2(20)", "N'Zoë'", text("Zoë"), "NVARCHAR2(20)"),
        ("CLOB", "'a clob'", text("a clob"), "CLOB"),
        ("NCLOB", "N'日本'", text("日本"), "NCLOB"),
        (
            "RAW(4)",
            "HEXTORAW('DEAD')",
            Value::Bytes(vec![0xde, 0xad]),
            "RAW(4)",
        ),
        (
            "DATE",
            "DATE '2026-12-24'",
            text("2026-12-24 00:00:00"),
            "DATE",
        ),
        (
            "TIMESTAMP(9)",
            long,
            text("2026-12-24 10:11:12.123456789"),
            "TIMESTAMP(9)",
        ),
        (
            "TIMESTAMP WITH TIME ZONE",
            "TIMESTAMP '2026-01-01 00:30:00 +05:30'",
            text("2026-01-01 00:30:00.000000 +05:30"),
            "TIMESTAMP WITH TIME ZONE",
        ),
        (
            "INTERVAL YEAR TO MONTH",
            "INTERVAL '-3-4' YEAR TO MONTH",
            text("-03-04"),
            "INTERVAL YEAR TO MONTH",
        ),
        (
            "INTERVAL DAY TO SECOND",
            "INTERVAL '5 06:07:08.9' DAY TO SECOND",
            text("+05 06:07:08.900000"),
            "INTERVAL DAY TO SECOND",
        ),
        ("BOOLEAN", "TRUE", Value::Bool(true), "BOOLEAN"),
        (
            "JSON",
            "JSON('{\"k\":[1,2]}')",
            text("{\"k\":[1,2]}"),
            "JSON",
        ),
        (
            "XMLTYPE",
            "XMLTYPE('<a>t</a>')",
            text("<a>t</a>\n"),
            "XMLTYPE",
        ),
    ]
}

#[tokio::test]
async fn every_type_is_read_and_its_text_can_be_written_back() {
    sqlr_testkit::skip_container_tests!();
    let conn = support::connect().await;
    let name = unique_name("SQLR_TYPES").to_uppercase();
    let samples = samples();
    let columns: Vec<String> = samples
        .iter()
        .enumerate()
        .map(|(i, (ty, ..))| format!("c{i} {ty}"))
        .collect();
    run(
        &conn,
        &format!(
            "CREATE TABLE {name} (id NUMBER PRIMARY KEY, {})",
            columns.join(", ")
        ),
    )
    .await;
    let literals: Vec<&str> = samples.iter().map(|(_, literal, ..)| *literal).collect();
    run(
        &conn,
        &format!("INSERT INTO {name} VALUES (1, {})", literals.join(", ")),
    )
    .await;
    run(&conn, &format!("INSERT INTO {name} (id) VALUES (2)")).await;

    let (columns, rows) = read(&conn, &format!("SELECT * FROM {name} ORDER BY id"), 100).await;
    for (i, (ty, _, value, shown)) in samples.iter().enumerate() {
        assert_eq!(&rows[0][i + 1], value, "{ty}");
        assert_eq!(rows[1][i + 1], Value::Null, "a NULL {ty}");
        assert_eq!(&columns[i + 1].1, shown);
    }

    // An edit binds the text a cell shows, whatever the session's date formats are.
    for (i, (ty, _, value, _)) in samples.iter().enumerate() {
        if *ty == "XMLTYPE" {
            continue; // a bind cannot become an XMLTYPE without its constructor
        }
        conn.relational()
            .unwrap()
            .execute_with(
                &format!("UPDATE {name} SET c{i} = :1 WHERE id = 2"),
                std::slice::from_ref(value),
            )
            .await
            .unwrap_or_else(|e| panic!("{ty}: {e:?}"));
    }
    let (_, rows) = read(&conn, &format!("SELECT * FROM {name} ORDER BY id"), 100).await;
    for (i, (ty, ..)) in samples.iter().enumerate() {
        if *ty != "XMLTYPE" {
            assert_eq!(rows[0][i + 1], rows[1][i + 1], "{ty}");
        }
    }
    run(&conn, &format!("DROP TABLE {name} PURGE")).await;
}

#[tokio::test]
async fn a_result_is_read_to_its_end_and_leaves_nothing_behind() {
    sqlr_testkit::skip_container_tests!();
    let conn = support::connect().await;
    let (_, rows) = read(
        &conn,
        "SELECT LEVEL n, 'same' s FROM dual CONNECT BY LEVEL <= 1050",
        200,
    )
    .await;
    assert_eq!(rows.len(), 1050);
    assert_eq!(rows[1049], [Value::Int(1050), text("same")]);

    // Rows that take many network packets, then another statement.
    let wide = "SELECT RPAD('x', 4000, 'x') w, LEVEL n FROM dual CONNECT BY LEVEL <= 150";
    let (_, rows) = read(&conn, wide, 40).await;
    assert_eq!(rows.len(), 150);
    assert!(rows.iter().all(|r| r[0] == text(&"x".repeat(4000))));
    assert_eq!(
        read(&conn, "SELECT 7 n FROM dual", 10).await.1,
        [[Value::Int(7)]]
    );
}

#[tokio::test]
async fn statements_do_not_use_up_the_cursors_of_the_session() {
    sqlr_testkit::skip_container_tests!();
    let conn = support::connect().await;
    // The server allows 300 open cursors.
    for i in 0..350 {
        // A result left after its first page, and a statement that fails.
        let sql = format!("SELECT LEVEL + {i} FROM dual CONNECT BY LEVEL <= 500");
        let Execution::Rows(mut rows) = conn.relational().unwrap().execute(&sql).await.unwrap()
        else {
            panic!("no rows");
        };
        rows.next_chunk(10).await.unwrap();
        rows.close().await.unwrap();
        let e = failure(&conn, &format!("SELECT {i} FROM sqlr_nope")).await;
        assert!(e.message.starts_with("ORA-00942"), "{i}: {e:?}");
    }
}

/// A load writes its rows one INSERT at a time, each with its values as binds.
#[tokio::test]
async fn a_load_does_not_use_up_the_cursors_of_the_session() {
    sqlr_testkit::skip_container_tests!();
    let conn = support::connect().await;
    let name = unique_name("SQLR_LOAD").to_uppercase();
    for (ty, value) in [
        ("NUMBER(9)", Value::Int(7)),
        ("NUMBER(10,2)", text("12.50")),
        ("BINARY_DOUBLE", Value::Float(1.5)),
        ("VARCHAR2(20)", text("Ada")),
        ("DATE", text("2024-01-31")),
        ("TIMESTAMP", text("2024-01-31 10:20:30")),
        ("CLOB", text("a few words")),
    ] {
        run(&conn, &format!("CREATE TABLE {name} (v {ty})")).await;
        let sql = format!("INSERT INTO {name} (v) VALUES (:1)");
        // The server allows 300 open cursors.
        for row in 0..320 {
            conn.relational()
                .unwrap()
                .execute_with(&sql, std::slice::from_ref(&value))
                .await
                .unwrap_or_else(|e| panic!("{ty}, row {row}: {e:?}"));
        }
        run(&conn, &format!("DROP TABLE {name} PURGE")).await;
    }
}

/// The lists of the Explorer are read page by page, each with a cursor of its own.
#[tokio::test]
async fn long_lists_do_not_use_up_the_cursors_of_the_session() {
    sqlr_testkit::skip_container_tests!();
    let conn = support::connect().await;
    let functions = NodePath(vec!["MDSYS".into(), "functions".into()]);
    let mut pages = 0;
    // The server allows 300 open cursors.
    while pages < 350 {
        let listed = conn.browse(&functions).await.unwrap_or_else(|e| {
            panic!("after {pages} pages: {e:?}");
        });
        assert!(listed.len() > 100);
        pages += listed.len() / 100;
    }
}

#[tokio::test]
async fn an_error_has_its_reason_and_place_and_the_transaction_goes_on() {
    sqlr_testkit::skip_container_tests!();
    let conn = support::connect().await;
    let name = unique_name("SQLR_ERR").to_uppercase();
    run(
        &conn,
        &format!("CREATE TABLE {name} (id NUMBER PRIMARY KEY)"),
    )
    .await;
    run(&conn, conn.relational().unwrap().dialect().begin_sql()).await;
    run(&conn, &format!("INSERT INTO {name} VALUES (1)")).await;

    let sql = format!("\n  SELECT 'città', nope FROM {name}");
    let e = failure(&conn, &sql).await;
    assert_eq!(e.message, "ORA-00904: \"NOPE\": invalid identifier");
    assert_eq!(e.kind, ErrorKind::Syntax);
    assert_eq!(e.position, sql.chars().position(|c| c == 'n'));

    // The place of a constraint is not in the text, and its values are a detail.
    let e = failure(&conn, &format!("INSERT INTO {name} VALUES (1)")).await;
    assert!(e.message.starts_with("ORA-00001"), "{e:?}");
    assert!(!e.message.contains("ORA-03301"), "{e:?}");
    assert!(e.detail.unwrap().contains("already exists"));
    assert_eq!(e.position, None);

    let (_, rows) = read(&conn, &format!("SELECT COUNT(*) FROM {name}"), 10).await;
    assert_eq!(rows, [[Value::Int(1)]], "the transaction is still open");
    run(&conn, "ROLLBACK").await;
    let (_, rows) = read(&conn, &format!("SELECT COUNT(*) FROM {name}"), 10).await;
    assert_eq!(rows, [[Value::Int(0)]]);
    run(&conn, &format!("DROP TABLE {name} PURGE")).await;
}

#[tokio::test]
async fn a_program_that_does_not_compile_is_an_error() {
    sqlr_testkit::skip_container_tests!();
    let conn = support::connect().await;
    let name = unique_name("SQLR_BAD").to_uppercase();
    for sql in [
        format!("CREATE OR REPLACE PROCEDURE {name} IS BEGIN sqlr_nope; END;"),
        format!("CREATE OR REPLACE\nPROCEDURE {name} IS\nBEGIN\n  sqlr_nope;\nEND;"),
        format!("CREATE OR REPLACE PROCEDURE \"SQLR_TEST\".\"{name}\" IS\nBEGIN sqlr_nope; END;"),
    ] {
        let e = failure(&conn, &sql).await;
        assert!(
            e.message.contains("does not compile")
                && e.message.contains("'SQLR_NOPE' must be declared"),
            "{e:?}"
        );
        let at = sql.find("sqlr_nope").unwrap();
        assert_eq!(e.position, Some(at), "{sql}");
    }
    run(
        &conn,
        &format!("CREATE OR REPLACE PROCEDURE {name} IS BEGIN NULL; END;"),
    )
    .await;
    run(&conn, &format!("DROP PROCEDURE {name}")).await;
}

#[tokio::test]
async fn dbms_output_is_a_notice() {
    sqlr_testkit::skip_container_tests!();
    let conn = support::connect().await;
    let db = conn.relational().unwrap();
    run(
        &conn,
        "BEGIN DBMS_OUTPUT.PUT_LINE('città'); DBMS_OUTPUT.PUT_LINE('two'); END;",
    )
    .await;
    assert_eq!(db.take_notices().await, ["città", "two"]);
    assert!(db.take_notices().await.is_empty());
    run(
        &conn,
        "BEGIN FOR i IN 1..2000 LOOP DBMS_OUTPUT.PUT_LINE('line ' || i); END LOOP; END;",
    )
    .await;
    let lines = db.take_notices().await;
    assert_eq!((lines.len(), lines[1999].as_str()), (2000, "line 2000"));
}

/// The server counts one for each run of a block, which is no row of a table.
#[tokio::test]
async fn a_block_counts_no_rows() {
    sqlr_testkit::skip_container_tests!();
    let conn = support::connect().await;
    let db = conn.relational().unwrap();
    for sql in [
        "BEGIN NULL; END;",
        "DECLARE n NUMBER; BEGIN n := 1; END;",
        "CALL DBMS_OUTPUT.PUT_LINE('x')",
    ] {
        let Execution::Affected(count) = db.execute(sql).await.unwrap() else {
            panic!("{sql}: rows");
        };
        assert_eq!(count, 0, "{sql}");
    }
}

/// A value read is a value that can be written back: a copy is equal to its source.
#[tokio::test]
async fn floats_and_local_timestamps_are_copied_exactly() {
    sqlr_testkit::skip_container_tests!();
    let conn = support::connect().await;
    let db = conn.relational().unwrap();
    let name = unique_name("SQLR_COPY").to_uppercase();
    let local = "local_at TIMESTAMP WITH LOCAL TIME ZONE";
    run(
        &conn,
        &format!("CREATE TABLE {name} (id NUMBER, f FLOAT, d BINARY_DOUBLE, {local})"),
    )
    .await;
    run(&conn, "ALTER SESSION SET TIME_ZONE = '-05:30'").await;
    let insert = format!("INSERT INTO {name} VALUES (:1, :2, :3, :4)");
    for (id, x) in [3.24, -1.0 / 3.0, 1e-90, 0.0, 1e300]
        .into_iter()
        .enumerate()
    {
        let f = if x > 1e100 { 0.0 } else { x };
        let at = "2026-01-01 03:04:05.500000".to_string();
        let row = [
            Value::Int(id as i64),
            Value::Float(f),
            Value::Float(x),
            Value::Text(at.clone()),
        ];
        db.execute_with(&insert, &row).await.unwrap();
        let sql = format!("SELECT TO_CHAR(f), d, local_at FROM {name} WHERE id = {id}");
        let (_, rows) = read(&conn, &sql, 10).await;
        assert_eq!(rows[0][1..], [Value::Float(x), Value::Text(at)], "{x}");
        if id == 0 {
            assert_eq!(rows[0][0], Value::Text("3.24".into()));
        }
    }
    run(&conn, "ALTER SESSION SET TIME_ZONE = '+02:00'").await;
    let (_, rows) = read(&conn, &format!("SELECT local_at FROM {name}"), 1).await;
    let moved = Value::Text("2026-01-01 10:34:05.500000".into());
    assert!(rows.iter().all(|r| r[0] == moved), "{rows:?}");
    run(&conn, &format!("DROP TABLE {name} PURGE")).await;
}
