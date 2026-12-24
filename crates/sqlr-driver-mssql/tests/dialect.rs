//! The dialect's generated SQL, run on SQL Server 2025.

mod support;

use sqlr_core::{Dialect, Execution, Value};
use sqlr_driver_mssql::MsDialect;
use support::server;

async fn first_cell(rel: &dyn sqlr_core::RelationalConn, sql: &str) -> String {
    let Execution::Rows(mut rows) = rel.execute(sql).await.unwrap() else {
        panic!("{sql} returned no rows");
    };
    let chunk = rows.next_chunk(10).await.unwrap().unwrap();
    Value::from_cell(chunk.cell(0, 0)).display().into_owned()
}

#[tokio::test]
async fn ddl_that_needs_a_batch_of_its_own_runs() {
    sqlr_testkit::skip_container_tests!();
    let (_c, conn) = server().await;
    let rel = conn.relational().unwrap();
    for sql in [
        "CREATE SCHEMA shop",
        "CREATE TABLE shop.t (id int primary key, v nvarchar(20))",
        "CREATE VIEW shop.v AS SELECT id FROM shop.t",
    ] {
        rel.execute(sql)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    }
    assert_eq!(first_cell(rel, "SELECT COUNT(*) FROM shop.v").await, "0");
}

#[tokio::test]
async fn upsert_toggles_literals_and_wrapping_work_on_the_server() {
    sqlr_testkit::skip_container_tests!();
    let (_c, conn) = server().await;
    let rel = conn.relational().unwrap();
    let d = MsDialect;
    rel.execute("CREATE TABLE up (id int primary key, v nvarchar(20))")
        .await
        .unwrap();
    let merge = d
        .upsert_row_sql(
            "[dbo].[up]",
            &["id".into(), "v".into()],
            &["@P1".into(), "@P2".into()],
            &["id".into()],
            &["v".into()],
        )
        .unwrap();
    for v in ["a", "città"] {
        let done = rel
            .execute_with(&merge, &[Value::Int(1), Value::Text(v.into())])
            .await
            .unwrap();
        assert!(matches!(done, Execution::Affected(1)));
    }
    assert_eq!(first_cell(rel, "SELECT v FROM up").await, "città");
    assert_eq!(first_cell(rel, "SELECT COUNT(*) FROM up").await, "1");

    let (off, on) = d.constraints_toggle_sql().unwrap();
    rel.execute(&off[0]).await.unwrap();
    rel.execute(&on[0]).await.unwrap();

    let literal = format!("SELECT {}", d.string_literal("città"));
    assert_eq!(first_cell(rel, &literal).await, "città");

    let wrapped = d.wrap_where("SELECT * FROM up ORDER BY id", "id = 1");
    assert_eq!(first_cell(rel, &wrapped).await, "1");
}

#[tokio::test]
async fn explain_returns_the_estimated_plan() {
    sqlr_testkit::skip_container_tests!();
    let (_c, conn) = server().await;
    let rel = conn.relational().unwrap();
    rel.execute("CREATE TABLE up (id int primary key)")
        .await
        .unwrap();
    let plan = rel
        .explain("SELECT * FROM up WHERE id = 1", false)
        .await
        .unwrap();
    assert!(plan.root.cost.is_some());
    assert!(
        plan.root.children.iter().any(|n| n.kind.contains("Seek")),
        "{plan:#?}"
    );
    // The session is back to normal afterwards.
    assert_eq!(first_cell(rel, "SELECT COUNT(*) FROM up").await, "0");
    assert!(rel.explain("DELETE FROM up", false).await.is_err());
}

/// The grid sends a cell back as it shows it: each type takes its own text, `NULL`, and
/// finds its row when it is the key.
#[tokio::test]
async fn an_edited_cell_of_every_type_is_written_back() {
    sqlr_testkit::skip_container_tests!();
    let (_c, conn) = server().await;
    let rel = conn.relational().unwrap();
    let types = [
        ("tinyint", "255"),
        ("smallint", "-32768"),
        ("bigint", "9223372036854775807"),
        ("bit", "1"),
        ("decimal(38,10)", "1234567890123456789012345678.0123456789"),
        ("money", "922337.5807"),
        ("smallmoney", "-214748.3648"),
        ("float", "3.141592653589793"),
        ("real", "2.5"),
        ("date", "'2026-12-24'"),
        ("time(7)", "'23:59:59.1234567'"),
        ("datetime", "'2026-12-24T10:11:12.997'"),
        ("datetime2(7)", "'2026-12-24T10:11:12.1234567'"),
        ("smalldatetime", "'2026-12-24T10:11:00'"),
        ("datetimeoffset(7)", "'2026-12-24T10:11:12.1234567+05:30'"),
        ("char(10)", "'abc'"),
        ("varchar(50)", "'hello'"),
        ("varchar(max)", "'long'"),
        ("nvarchar(50)", "N'Zoë ✓'"),
        ("nvarchar(max)", "N'✓'"),
        ("text", "'old'"),
        ("ntext", "N'old ✓'"),
        ("binary(4)", "0xDEADBEEF"),
        ("varbinary(50)", "0x0102"),
        ("varbinary(max)", "0x89504E47"),
        ("image", "0xFFD8"),
        ("uniqueidentifier", "'6F9619FF-8B86-D011-B42D-00C04FC964FF'"),
        ("xml", "'<a>1</a>'"),
        ("json", "'{\"k\":[1,2]}'"),
        ("sql_variant", "'v'"),
    ];
    let mut wrong = Vec::new();
    for (i, (ty, literal)) in types.iter().enumerate() {
        rel.execute(&format!("CREATE TABLE #ed{i} (id int primary key, v {ty})"))
            .await
            .unwrap();
        rel.execute(&format!(
            "INSERT INTO #ed{i} VALUES (1, {literal}), (2, NULL)"
        ))
        .await
        .unwrap();
        let read = |id: i32| format!("SELECT v FROM #ed{i} WHERE id = {id}");
        let Execution::Rows(mut rows) = rel.execute(&read(1)).await.unwrap() else {
            panic!("no rows");
        };
        let chunk = rows.next_chunk(1).await.unwrap().unwrap();
        let shown = Value::from_cell(chunk.cell(0, 0));
        drop(rows);
        let update = format!("UPDATE #ed{i} SET v = @P1 WHERE id = @P2");
        if let Err(e) = rel
            .execute_with(&update, &[shown.clone(), Value::Int(2)])
            .await
        {
            wrong.push(format!("{ty} <- {shown:?}: {}", e.message));
        } else if first_cell(rel, &read(2)).await != shown.display() {
            wrong.push(format!("{ty}: {}", first_cell(rel, &read(2)).await));
        }
        if let Err(e) = rel
            .execute_with(&update, &[Value::Null, Value::Int(1)])
            .await
        {
            wrong.push(format!("{ty} <- NULL: {}", e.message));
        }
        let key = format!("DELETE FROM #ed{i} WHERE v = @P1");
        let keyless = ["text", "ntext", "image", "xml", "json"].contains(ty);
        match rel.execute_with(&key, std::slice::from_ref(&shown)).await {
            _ if keyless => {}
            Ok(Execution::Affected(1)) => {}
            Ok(_) => wrong.push(format!("{ty}: no row found by {shown:?}")),
            Err(e) => wrong.push(format!("{ty} as a key: {}", e.message)),
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
