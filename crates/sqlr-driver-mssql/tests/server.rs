//! Introspection corners, statement execution and connection failures on SQL Server 2025.

mod support;

use std::sync::Arc;

use sqlr_core::{
    ConnectionConfig, ConstraintDef, Driver, ErrorKind, Execution, FkAction, ObjectDef, ObjectKind,
    ObjectRef, Secrets, Value,
};
use sqlr_driver_mssql::SqlServerDriver;
use sqlr_testkit::service;
use support::server;

fn object(kind: ObjectKind, schema: Option<&str>, name: &str, parent: Option<&str>) -> ObjectRef {
    ObjectRef {
        kind,
        database: None,
        schema: schema.map(String::from),
        name: name.into(),
        parent: parent.map(String::from),
        signature: None,
    }
}

async fn run(conn: &Arc<dyn sqlr_core::Connection>, sql: &str) {
    conn.relational()
        .unwrap()
        .execute(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
}

#[tokio::test]
async fn transaction_commands_succeed_without_procedure_transaction_count_errors() {
    sqlr_testkit::skip_container_tests!();
    let (_lock, conn) = server().await;
    let rel = conn.relational().unwrap();
    run(&conn, "CREATE TABLE #transaction_commands (id INT)").await;
    for ending in ["COMMIT", "ROLLBACK"] {
        run(&conn, "-- open a transaction\nBEGIN TRANSACTION;").await;
        rel.execute_with(
            "INSERT INTO #transaction_commands VALUES (@P1)",
            &[Value::Int(1)],
        )
        .await
        .unwrap();
        run(&conn, ending).await;
        for sql in [
            "SELECT @@TRANCOUNT",
            "SELECT COUNT(*) FROM #transaction_commands",
        ] {
            let Execution::Rows(mut rows) = rel.execute(sql).await.unwrap() else {
                panic!("expected rows");
            };
            let chunk = rows.next_chunk(1).await.unwrap().unwrap();
            let expected = if sql == "SELECT @@TRANCOUNT" { 0 } else { 1 };
            assert_eq!(Value::from_cell(chunk.cell(0, 0)), Value::Int(expected));
            rows.close().await.unwrap();
        }
    }
}

#[tokio::test]
async fn begin_end_blocks_keep_their_output_rowsets() {
    sqlr_testkit::skip_container_tests!();
    let (_lock, conn) = server().await;
    let rel = conn.relational().unwrap();
    run(&conn, "CREATE TABLE #block_output (id INT)").await;
    run(&conn, "INSERT INTO #block_output VALUES (1)").await;
    let Execution::Rows(mut rows) = rel
        .execute("BEGIN UPDATE #block_output SET id = id + 1 OUTPUT inserted.id; END")
        .await
        .unwrap()
    else {
        panic!("a BEGIN/END block must keep its OUTPUT rowset");
    };
    let chunk = rows.next_chunk(1).await.unwrap().unwrap();
    assert_eq!(Value::from_cell(chunk.cell(0, 0)), Value::Int(2));
    rows.close().await.unwrap();
}

#[tokio::test]
async fn schema_corners_and_object_loading() {
    sqlr_testkit::skip_container_tests!();
    let (_c, conn) = server().await;
    for sql in [
        "CREATE SCHEMA shop",
        "CREATE TABLE shop.parent (id int NOT NULL PRIMARY KEY, a int NOT NULL, b int NOT NULL, \
         CONSTRAINT uq_ab UNIQUE (a, b))",
        "CREATE TABLE shop.child (id int NOT NULL PRIMARY KEY, a int NULL, b int NULL, \
         pid int NULL, area AS (a * b) PERSISTED, \
         CONSTRAINT fk_pid FOREIGN KEY (pid) REFERENCES shop.parent (id) \
         ON DELETE SET NULL ON UPDATE NO ACTION, \
         CONSTRAINT fk_ab FOREIGN KEY (a, b) REFERENCES shop.parent (a, b))",
        "CREATE TABLE shop.child2 (id int NOT NULL PRIMARY KEY, pid int NOT NULL DEFAULT 0, \
         CONSTRAINT fk_c2 FOREIGN KEY (pid) REFERENCES shop.parent (id) \
         ON DELETE SET DEFAULT ON UPDATE CASCADE)",
        "CREATE UNIQUE INDEX ux_child_a ON shop.child (a) WHERE a IS NOT NULL",
        "CREATE VIEW shop.v (x, y) AS SELECT a, b FROM shop.child",
    ] {
        run(&conn, sql).await;
    }
    let intro = conn.relational().unwrap().introspect().unwrap();
    let snapshot = intro.load_schema(None, "shop").await.unwrap();
    assert_eq!(snapshot.engine, "sqlserver");
    let child = snapshot
        .objects
        .iter()
        .find_map(|o| match o {
            ObjectDef::Table(t) if t.table.name == "child" => Some(t),
            _ => None,
        })
        .unwrap();
    let area = child.columns.iter().find(|c| c.name == "area").unwrap();
    assert!(area.generated.is_some() && area.generated_stored);
    let actions: Vec<_> = child
        .constraints
        .iter()
        .filter_map(|c| match c {
            ConstraintDef::ForeignKey {
                name,
                columns,
                on_delete,
                on_update,
                ..
            } => Some((name.clone().unwrap(), columns.len(), *on_delete, *on_update)),
            _ => None,
        })
        .collect();
    assert!(actions.contains(&("fk_pid".into(), 1, FkAction::SetNull, FkAction::NoAction)));
    assert!(actions.contains(&("fk_ab".into(), 2, FkAction::NoAction, FkAction::NoAction)));
    let child2 = snapshot
        .objects
        .iter()
        .find_map(|o| match o {
            ObjectDef::Table(t) if t.table.name == "child2" => Some(t),
            _ => None,
        })
        .unwrap();
    assert!(child2.constraints.iter().any(|c| matches!(
        c,
        ConstraintDef::ForeignKey {
            on_delete: FkAction::SetDefault,
            on_update: FkAction::Cascade,
            ..
        }
    )));
    let ux = child
        .indexes
        .iter()
        .find(|i| i.name == "ux_child_a")
        .unwrap();
    assert!(ux.unique && ux.predicate.is_some());
    let parent = snapshot
        .objects
        .iter()
        .find_map(|o| match o {
            ObjectDef::Table(t) if t.table.name == "parent" => Some(t),
            _ => None,
        })
        .unwrap();
    assert!(parent.constraints.iter().any(|c| matches!(
        c, ConstraintDef::Unique { columns, .. } if columns.len() == 2)));
    let view = snapshot
        .objects
        .iter()
        .find_map(|o| match o {
            ObjectDef::View(v) => Some(v),
            _ => None,
        })
        .unwrap();
    assert!(
        view.query.to_uppercase().starts_with("SELECT"),
        "{}",
        view.query
    );

    // Objects by reference.
    let db = intro
        .load_object(&object(ObjectKind::Database, None, "master", None))
        .await
        .unwrap();
    assert!(matches!(db, ObjectDef::Database(d) if d.name == "master"));
    let schema = intro
        .load_object(&object(ObjectKind::Schema, None, "shop", None))
        .await
        .unwrap();
    assert!(matches!(schema, ObjectDef::Schema(s) if s.name == "shop"));
    let view = intro
        .load_object(&object(ObjectKind::View, Some("shop"), "v", None))
        .await
        .unwrap();
    assert!(matches!(view, ObjectDef::View(_)));
    let index = intro
        .load_object(&object(
            ObjectKind::Index,
            Some("shop"),
            "ux_child_a",
            Some("child"),
        ))
        .await
        .unwrap();
    assert!(matches!(index, ObjectDef::Index { index, .. } if index.name == "ux_child_a"));
    for missing in [
        object(ObjectKind::Index, Some("shop"), "nope", Some("child")),
        object(ObjectKind::Table, Some("shop"), "nope", None),
        object(ObjectKind::View, Some("shop"), "child", None),
    ] {
        let err = intro.load_object(&missing).await.unwrap_err();
        assert!(err.message.contains("not found"), "{err:?}");
    }
    let err = intro
        .load_object(&object(ObjectKind::Role, None, "f", None))
        .await
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unsupported);
    let err = intro.load_schema(Some("other"), "shop").await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unsupported);
    assert!(intro.load_schema(Some("master"), "shop").await.is_ok());

    run(&conn, "CREATE ROLE sqlr_cov_role").await;
    let roles = intro.list_roles().await.unwrap();
    run(&conn, "DROP ROLE sqlr_cov_role").await;
    assert!(roles.contains(&"sqlr_cov_role".to_string()), "{roles:?}");
}

#[tokio::test]
async fn cte_writes_report_their_affected_rows() {
    sqlr_testkit::skip_container_tests!();
    let (_lock, conn) = server().await;
    let rel = conn.relational().unwrap();
    run(&conn, "CREATE SCHEMA shop").await;
    run(&conn, "CREATE TABLE shop.t (id int PRIMARY KEY, v int)").await;
    run(&conn, "INSERT INTO shop.t VALUES (1, 10), (2, 20)").await;
    for (sql, expected) in [
        (
            "WITH chosen AS (SELECT * FROM shop.t WHERE id = 1) UPDATE chosen SET v = 11",
            1,
        ),
        (
            "WITH chosen AS (SELECT * FROM shop.t WHERE id = 2) DELETE FROM chosen",
            1,
        ),
        (
            "WITH source AS (SELECT 3 AS id, 30 AS v) INSERT INTO shop.t SELECT * FROM source",
            1,
        ),
    ] {
        match rel.execute(sql).await.unwrap() {
            Execution::Affected(actual) => assert_eq!(actual, expected, "{sql}"),
            Execution::Rows(_) => panic!("expected affected rows: {sql}"),
        }
    }
    let Execution::Rows(mut rows) = rel.execute(
        "WITH chosen AS (SELECT * FROM shop.t WHERE id = 1) UPDATE chosen SET v = 12 OUTPUT inserted.v"
    ).await.unwrap() else {
        panic!("OUTPUT must preserve its rowset");
    };
    assert_eq!(
        rows.next_chunk(10).await.unwrap().unwrap().cell(0, 0),
        sqlr_core::Cell::Int(12)
    );
}

#[tokio::test]
async fn statements_report_rows_counts_and_errors() {
    sqlr_testkit::skip_container_tests!();
    let (_c, conn) = server().await;
    let rel = conn.relational().unwrap();
    run(&conn, "CREATE SCHEMA shop").await;
    run(
        &conn,
        "CREATE TABLE shop.t (id int PRIMARY KEY, v nvarchar(20))",
    )
    .await;
    let affected = |e: Execution| match e {
        Execution::Affected(n) => n,
        Execution::Rows(_) => panic!("rows"),
    };
    assert_eq!(
        affected(
            rel.execute("INSERT INTO shop.t VALUES (1, N'a'), (2, N'b')")
                .await
                .unwrap()
        ),
        2
    );
    assert_eq!(
        affected(
            rel.execute_with(
                "UPDATE shop.t SET v = @P1 WHERE id = @P2",
                &[Value::Text("z".into()), Value::Int(1)]
            )
            .await
            .unwrap()
        ),
        1
    );
    // A row value holding the word OUTPUT is not an OUTPUT clause: the count must survive.
    assert_eq!(
        affected(
            rel.execute("UPDATE shop.t SET v = N'a OUTPUT b' WHERE id = 1")
                .await
                .unwrap()
        ),
        1
    );
    // MERGE needs its terminating semicolon.
    let merged = rel
        .execute(
            "MERGE shop.t AS d USING (SELECT 3 AS id, N'c' AS v) AS s ON d.id = s.id \
             WHEN NOT MATCHED THEN INSERT (id, v) VALUES (s.id, s.v)",
        )
        .await
        .unwrap();
    assert_eq!(affected(merged), 1);
    // OUTPUT returns rows; a statement with no result set yields a zero count.
    let Execution::Rows(mut s) = rel
        .execute("DELETE FROM shop.t OUTPUT deleted.id WHERE id = 3")
        .await
        .unwrap()
    else {
        panic!("rows")
    };
    assert_eq!(s.next_chunk(10).await.unwrap().unwrap().len(), 1);
    assert!(s.next_chunk(10).await.unwrap().is_none());
    s.close().await.unwrap();
    assert_eq!(affected(rel.execute("SET NOCOUNT ON").await.unwrap()), 0);
    // Paging: a small chunk size splits the result.
    let Execution::Rows(mut s) = rel
        .execute("SELECT id FROM shop.t ORDER BY id")
        .await
        .unwrap()
    else {
        panic!("rows")
    };
    assert_eq!(s.next_chunk(1).await.unwrap().unwrap().len(), 1);
    assert_eq!(s.next_chunk(1).await.unwrap().unwrap().len(), 1);
    assert!(s.next_chunk(1).await.unwrap().is_none());

    let Err(e) = rel.execute("SELECT FROM WHERE").await else {
        panic!("syntax")
    };
    assert_eq!(e.kind, ErrorKind::Syntax);
    let Err(e) = rel.execute("INSERT INTO shop.t VALUES (1, N'dup')").await else {
        panic!("duplicate")
    };
    assert_eq!(e.kind, ErrorKind::Other);
    let Err(e) = rel
        .execute_with("SELECT FROM WHERE @P1", &[Value::Int(1)])
        .await
    else {
        panic!("syntax")
    };
    assert_eq!(e.kind, ErrorKind::Syntax);
}

fn config(values: &[(&str, &str)]) -> ConnectionConfig {
    let (host, port) = service("MSSQL");
    let mut all: std::collections::BTreeMap<String, String> = [
        ("host", host),
        ("port", port.to_string()),
        ("database", "master".into()),
        ("user", "sa".into()),
        ("encryption", "not_supported".into()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    for (k, v) in values {
        if v.is_empty() {
            all.remove(*k);
        } else {
            all.insert(k.to_string(), v.to_string());
        }
    }
    ConnectionConfig {
        id: "t".into(),
        name: "t".into(),
        driver: "sqlserver".into(),
        group: None,
        color: None,
        values: all,
        profile: None,
        save_secrets: true,
        agent_access: Default::default(),
    }
}

#[tokio::test]
async fn bad_connection_settings_fail_with_a_useful_kind() {
    sqlr_testkit::skip_container_tests!();
    let driver = SqlServerDriver::new();
    let pw = |p: &str| Secrets([("password".to_string(), p.to_string())].into());
    let good = pw("yourStrong(!)Password");
    let err = |r: Result<_, sqlr_core::DriverError>| match r {
        Err(e) => e,
        Ok(_) => panic!("connected"),
    };
    let e = err(driver
        .connect(&config(&[("encryption", "bogus")]), &good)
        .await);
    assert!(e.message.contains("invalid encryption"), "{e:?}");
    let e = err(driver.connect(&config(&[("port", "abc")]), &good).await);
    assert!(e.message.contains("invalid port"), "{e:?}");
    let e = err(driver
        .connect(&config(&[("property.1bad", "x")]), &good)
        .await);
    assert!(e.message.contains("Invalid driver property"), "{e:?}");
    // Reaching the server requires it to be up, which the shared helper guarantees.
    let _server = server().await;
    let e = err(driver.connect(&config(&[]), &pw("wrong")).await);
    assert_eq!(e.kind, ErrorKind::Auth);
    let e = err(driver.connect(&config(&[("port", "1")]), &good).await);
    assert!(
        matches!(e.kind, ErrorKind::Connection | ErrorKind::Other),
        "{e:?}"
    );
    for mode in ["on", "off", "required"] {
        let _ = driver
            .connect(&config(&[("encryption", mode)]), &good)
            .await;
    }
    assert!(driver.dialect().is_some());
    assert_eq!(driver.manifest().id, "sqlserver");
}

#[tokio::test]
async fn first_page_does_not_wait_for_the_rest_of_the_batch() {
    sqlr_testkit::skip_container_tests!();
    let (_lock, conn) = server().await;
    let rel = conn.relational().unwrap();
    let execute = rel.execute("SELECT TOP (20000) ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS n, REPLICATE('x', 1000) AS payload FROM sys.all_objects a CROSS JOIN sys.all_objects b; WAITFOR DELAY '00:00:05'");
    let Execution::Rows(mut rows) =
        tokio::time::timeout(std::time::Duration::from_secs(3), execute)
            .await
            .expect("execute must return before the trailing delay")
            .unwrap()
    else {
        panic!("rows")
    };
    let page = rows.next_chunk(100).await.unwrap().unwrap();
    assert_eq!(page.len(), 100);
    assert_eq!(page.cell(0, 0), sqlr_core::Cell::Int(1));
    tokio::time::timeout(std::time::Duration::from_secs(10), rows.close())
        .await
        .expect("closing a partial stream must drain it with bounded memory")
        .unwrap();
    let Execution::Rows(mut next) = rel.execute("SELECT 42").await.unwrap() else {
        panic!("rows")
    };
    assert_eq!(
        next.next_chunk(1).await.unwrap().unwrap().cell(0, 0),
        sqlr_core::Cell::Int(42)
    );
    next.close().await.unwrap();
}

#[tokio::test]
async fn browsing_does_not_wait_for_an_open_result_stream() {
    sqlr_testkit::skip_container_tests!();
    let (_lock, conn) = server().await;
    let Execution::Rows(mut rows) = conn
        .relational()
        .unwrap()
        .execute(
            "SELECT TOP (20000) a.object_id FROM sys.all_objects a CROSS JOIN sys.all_objects b",
        )
        .await
        .unwrap()
    else {
        panic!("rows")
    };
    rows.next_chunk(1).await.unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        conn.browse(&sqlr_core::NodePath::root()),
    )
    .await
    .expect("an open result must not block explorer metadata")
    .unwrap();
    rows.close().await.unwrap();
}

/// `PRINT`, warnings and the results nobody sees are told beside the result, and an error
/// says where it is.
#[tokio::test(flavor = "multi_thread")]
async fn the_server_s_messages_and_error_places_reach_the_caller() {
    sqlr_testkit::skip_container_tests!();
    let (_lock, conn) = server().await;
    let rel = conn.relational().unwrap();

    rel.execute("PRINT 'hello'; PRINT N'Zoë'").await.unwrap();
    assert_eq!(rel.take_notices().await, ["hello", "Zoë"]);
    assert!(rel.take_notices().await.is_empty());

    let run = rel
        .execute("PRINT 'before'; SELECT 1 AS a; PRINT 'after'; SELECT 2 AS b")
        .await
        .unwrap();
    let Execution::Rows(mut rows) = run else {
        panic!("a result");
    };
    while rows.next_chunk(10).await.unwrap().is_some() {}
    assert_eq!(rows.take_notices(), ["before", "after"]);
    // The second result still holds the connection.
    rows.close().await.unwrap();

    let error = |sql: &'static str| async move {
        match rel.execute(sql).await {
            Err(e) => e,
            Ok(Execution::Rows(mut rows)) => rows.next_chunk(10).await.expect_err("an error"),
            Ok(_) => panic!("{sql} worked"),
        }
    };
    let e = error("SELECT *\nFROM sqlr_nope").await;
    assert_eq!(e.position, Some(14), "{e:?}");
    assert!(e.message.ends_with("(Msg 208, line 1)"), "{e:?}");
    let e = error("SELEC 1").await;
    assert_eq!(e.position, Some(0), "{e:?}");
}

/// Every result of a batch can be read in turn; the ones left when it closes are counted.
#[tokio::test(flavor = "multi_thread")]
async fn a_statement_s_results_are_read_one_after_another() {
    sqlr_testkit::skip_container_tests!();
    let (_lock, conn) = server().await;
    let rel = conn.relational().unwrap();
    let sql = "SELECT 1 AS a UNION ALL SELECT 2; SELECT 'x' AS b, 3 AS c WHERE 1 = 0; \
               SELECT 'y' AS d; SELECT 4 AS e";
    let open = async || match rel.execute(sql).await.unwrap() {
        Execution::Rows(rows) => rows,
        Execution::Affected(_) => panic!("rows"),
    };
    let mut rows = open().await;
    let mut seen = Vec::new();
    loop {
        let names: Vec<_> = rows.columns().iter().map(|c| c.name.clone()).collect();
        let mut count = 0;
        // One row at a time, so the end of a result falls between two pages too.
        while let Some(chunk) = rows.next_chunk(1).await.unwrap() {
            count += chunk.len();
        }
        seen.push((names.join(","), count));
        if !rows.next_result().await.unwrap() {
            break;
        }
    }
    let expected = [("a", 2), ("b,c", 0), ("d", 1), ("e", 1)];
    assert_eq!(seen, expected.map(|(n, c)| (n.to_string(), c)));
    assert!(rows.take_notices().is_empty());
    drop(rows);

    let mut rows = open().await;
    while rows.next_chunk(10).await.unwrap().is_some() {}
    assert!(rows.next_result().await.unwrap());
    rows.close().await.unwrap();
    let said = rows.take_notices();
    assert!(said[0].contains("2 more results"), "{said:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_schema_is_listed_and_the_role_schemas_are_not() {
    sqlr_testkit::skip_container_tests!();
    let (_lock, conn) = server().await;
    conn.relational()
        .unwrap()
        .execute("CREATE SCHEMA shop")
        .await
        .unwrap();
    let schemas = conn.browse(&sqlr_core::NodePath::default()).await.unwrap();
    let names: Vec<_> = schemas.iter().map(|n| n.name.as_str()).collect();
    assert!(names.contains(&"shop"), "{names:?}");
    assert!(!names.contains(&"db_owner"), "{names:?}");
}

/// Routines, triggers and sequences are read back as a statement that runs again.
#[tokio::test]
async fn routines_triggers_and_sequences_have_their_ddl() {
    sqlr_testkit::skip_container_tests!();
    let (_c, conn) = server().await;
    for sql in [
        "CREATE SCHEMA shop",
        "CREATE TABLE shop.t (id int NOT NULL PRIMARY KEY)",
        "CREATE PROCEDURE shop.p @a int AS\nBEGIN\n  SELECT @a; -- as written\nEND",
        "CREATE FUNCTION shop.f() RETURNS int AS BEGIN RETURN 1 END",
        "CREATE FUNCTION shop.hidden() RETURNS int WITH ENCRYPTION AS BEGIN RETURN 1 END",
        "CREATE TRIGGER shop.tr ON shop.t AFTER INSERT AS SELECT 1",
        "CREATE SEQUENCE shop.s AS int START WITH 10 INCREMENT BY 5 CYCLE",
    ] {
        run(&conn, sql).await;
    }
    let rel = conn.relational().unwrap();
    let ddl = rel.dialect().ddl_gen().unwrap();
    let intro = rel.introspect().unwrap();
    for (kind, name, parent, expected) in [
        (
            ObjectKind::Procedure,
            "p",
            None,
            "SELECT @a; -- as written\n",
        ),
        (ObjectKind::Function, "f", None, "RETURN 1"),
        (ObjectKind::Trigger, "tr", Some("t"), "AFTER INSERT"),
        (
            ObjectKind::Sequence,
            "s",
            None,
            "AS int START WITH 10 INCREMENT BY 5 CYCLE;",
        ),
    ] {
        let o = object(kind, Some("shop"), name, parent);
        let def = intro.load_object(&o).await.unwrap();
        let sql = ddl.create_ddl(&def).unwrap();
        assert!(sql.contains(expected), "{sql}");
        let drop = ddl
            .ddl(&[sqlr_core::SchemaChange::Drop {
                object: o,
                cascade: false,
            }])
            .unwrap();
        run(&conn, &drop[0]).await;
        run(&conn, &sql).await;
        run(&conn, &drop[0]).await;
    }
    let hidden = object(ObjectKind::Function, Some("shop"), "hidden", None);
    let err = intro.load_object(&hidden).await.unwrap_err();
    assert!(err.message.contains("encrypted"), "{}", err.message);
    let nope = object(ObjectKind::Function, Some("shop"), "nope", None);
    assert!(intro.load_object(&nope).await.is_err());
}

/// The owner typed for a new schema is given to it, and read back.
#[tokio::test]
async fn a_schema_is_created_for_its_owner() {
    sqlr_testkit::skip_container_tests!();
    let (_c, conn) = server().await;
    let rel = conn.relational().unwrap();
    let name = sqlr_testkit::unique_name("stock");
    let def = ObjectDef::Schema(sqlr_core::SchemaDef {
        name: name.clone(),
        owner: Some("guest".into()),
        comment: None,
    });
    let ddl = rel.dialect().ddl_gen().unwrap();
    for sql in ddl
        .ddl(&[sqlr_core::SchemaChange::Create(def.clone())])
        .unwrap()
    {
        run(&conn, &sql).await;
    }
    let read = rel
        .introspect()
        .unwrap()
        .load_object(&object(ObjectKind::Schema, None, &name, None))
        .await
        .unwrap();
    run(&conn, &format!("DROP SCHEMA [{name}]")).await;
    assert_eq!(read, def);
}
