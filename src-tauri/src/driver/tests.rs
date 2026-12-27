use std::str::FromStr;
use std::time::Duration;

use sqlx::sqlite::SqliteConnectOptions;

use super::sqlite::Sqlite;
use super::*;

async fn memory_db() -> Sqlite {
    let opts = SqliteConnectOptions::from_str("sqlite::memory:").unwrap();
    let db = Sqlite::connect(opts, 1).await.unwrap();
    run_all(
        &db,
        "CREATE TABLE person (id INTEGER PRIMARY KEY, name TEXT NOT NULL, score REAL, photo BLOB);
         INSERT INTO person VALUES (1, 'Ann', 1.5, NULL), (2, 'O''Brien', NULL, x'00ff');
         CREATE TABLE log (msg TEXT);",
    )
    .await
    .unwrap();
    db
}

#[tokio::test]
async fn browses_schema() {
    let db = memory_db().await;
    assert_eq!(db.schemas().await.unwrap(), vec!["main"]);
    assert_eq!(db.tables("main").await.unwrap(), vec!["log", "person"]);
    let cols = db.columns("main", "person").await.unwrap();
    let summary: Vec<_> = cols.iter().map(|c| (c.name.as_str(), c.primary_key, c.nullable)).collect();
    assert_eq!(summary, [("id", true, true), ("name", false, false), ("score", false, true), ("photo", false, true)]);
    assert!(db.columns("main", "log").await.unwrap().iter().all(|c| !c.primary_key));
}

#[tokio::test]
async fn renders_values_as_text() {
    let db = memory_db().await;
    let page = run_all(&db, "SELECT id, name, score, photo FROM person ORDER BY id").await.unwrap();
    let names: Vec<_> = page.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "name", "score", "photo"]);
    assert_eq!(page.rows[0], vec![Some("1".into()), Some("Ann".into()), Some("1.5".into()), None]);
    assert_eq!(page.rows[1][1].as_deref(), Some("O'Brien"));
    assert_eq!(page.rows[1][2], None);
    assert!(page.rows[1][3].as_deref().unwrap().starts_with('<'), "non-UTF-8 blob shown as a type marker");
}

#[tokio::test]
async fn pages_large_results_lazily() {
    let db = memory_db().await;
    let mut cur = db
        .query("WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 2500) SELECT x FROM n")
        .await
        .unwrap();
    let first = cur.fetch(1000).await.unwrap();
    assert_eq!((first.rows.len(), first.done), (1000, false));
    assert_eq!(first.rows[999][0].as_deref(), Some("1000"));
    let second = cur.fetch(1000).await.unwrap();
    assert_eq!(second.rows[0][0].as_deref(), Some("1001"));
    let last = cur.fetch(1000).await.unwrap();
    assert_eq!((last.rows.len(), last.done), (500, true));
}

#[tokio::test]
async fn empty_result_keeps_header_and_dml_counts_rows() {
    let db = memory_db().await;
    let empty = run_all(&db, "SELECT id, name FROM person WHERE id < 0").await.unwrap();
    assert!(empty.rows.is_empty());
    assert_eq!(empty.columns.len(), 2);
    let dml = run_all(&db, "UPDATE person SET score = 0").await.unwrap();
    assert_eq!(dml.rows_affected, 2);
}

/// CVE-2026-119375: before 3.54.0 a crafted database and `-wal` pair leaks process memory.
#[tokio::test]
async fn bundled_sqlite_has_the_wal_fix() {
    let v = run_all(&memory_db().await, "SELECT sqlite_version()").await.unwrap().rows[0][0].clone().unwrap();
    let minor: u32 = v.split('.').nth(1).unwrap().parse().unwrap();
    assert!(v.starts_with("3.") && minor >= 54, "{v}");
}

#[tokio::test]
async fn surfaces_sql_errors() {
    let db = memory_db().await;
    let e = run_all(&db, "SELECT * FROM missing").await.unwrap_err();
    assert!(e.contains("missing"), "{e}");
    // The connection is usable afterwards.
    assert_eq!(run_all(&db, "SELECT 1").await.unwrap().rows.len(), 1);
}

#[tokio::test]
async fn cancel_stops_an_endless_query() {
    let db = memory_db().await;
    let mut cur = db
        .query("WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n) SELECT x FROM n")
        .await
        .unwrap();
    assert_eq!(cur.fetch(10).await.unwrap().rows.len(), 10);
    cur.canceller().cancel().await.unwrap();
    let drained = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match cur.fetch(10_000).await {
                Ok(p) if !p.done => continue,
                other => return other,
            }
        }
    })
    .await
    .expect("cursor ends after cancel");
    assert_eq!(drained.unwrap_err(), "query cancelled");
    // The single pooled connection came back.
    assert_eq!(run_all(&db, "SELECT 1").await.unwrap().rows.len(), 1);
}

#[tokio::test]
async fn generated_update_round_trips() {
    let db = memory_db().await;
    let key = vec![("id".to_string(), Some("2".to_string()))];
    let sql = update_sql(&db, "main", "person", "name", Some("D'Arcy \"Jr\""), &key).unwrap();
    assert_eq!(sql, r#"UPDATE "main"."person" SET "name" = 'D''Arcy "Jr"' WHERE "id" = '2'"#);
    assert_eq!(run_all(&db, &sql).await.unwrap().rows_affected, 1);
    let page_sql = db.select_page_sql("main", "person", &["id".into()], 1, 1);
    assert_eq!(page_sql, r#"SELECT * FROM "main"."person" ORDER BY "id" LIMIT 1 OFFSET 1"#);
    let page = run_all(&db, &page_sql).await.unwrap();
    assert_eq!(page.rows[0][1].as_deref(), Some("D'Arcy \"Jr\""));

    let null_sql = update_sql(&db, "main", "person", "score", None, &key).unwrap();
    assert!(null_sql.contains("\"score\" = NULL"));
    assert!(update_sql(&db, "main", "log", "msg", Some("x"), &[]).is_err());
    // A NULL key value could match several rows in SQLite, so it is refused.
    let null_key = vec![("id".to_string(), None)];
    assert!(update_sql(&db, "main", "person", "name", Some("x"), &null_key).unwrap_err().contains("NULL"));
}

/// Column names and types; an empty result must show the same ones.
async fn header(db: &dyn Driver, sql: &str) -> Vec<(String, String)> {
    let columns = run_all(db, sql).await.unwrap().columns;
    assert!(!columns.is_empty());
    columns.into_iter().map(|c| (c.name, c.type_name)).collect()
}

/// Runs only with DBCRAFT_PG_URL set, e.g. postgres://postgres:pw@localhost:54329/postgres
#[tokio::test]
async fn postgres_smoke() {
    let Ok(url) = std::env::var("DBCRAFT_PG_URL") else { return };
    let db = postgres::Postgres::connect(url.parse().unwrap()).await.unwrap();
    run_all(
        &db,
        "DROP TABLE IF EXISTS dbcraft_t;
         CREATE TABLE dbcraft_t (id int PRIMARY KEY, amount numeric(10,2), at timestamptz, u uuid, j jsonb, b bytea);
         INSERT INTO dbcraft_t VALUES (1, 12.50, '2026-01-02 03:04:05+00', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '{\"k\":1}', '\\x00ff');",
    )
    .await
    .unwrap();
    assert!(db.schemas().await.unwrap().contains(&"public".to_string()));
    assert!(db.tables("public").await.unwrap().contains(&"dbcraft_t".to_string()));
    assert_eq!(header(&db, "SELECT * FROM dbcraft_t WHERE id < 0").await, header(&db, "SELECT * FROM dbcraft_t").await);
    let cols = db.columns("public", "dbcraft_t").await.unwrap();
    assert!(cols[0].primary_key && !cols[1].primary_key);
    assert_eq!(cols[1].data_type, "numeric(10,2)");

    let page = run_all(&db, "SELECT * FROM dbcraft_t").await.unwrap();
    let row: Vec<_> = page.rows[0].iter().map(|v| v.as_deref().unwrap()).collect();
    assert_eq!(row[..2], ["1", "12.50"]);
    assert!(row[2].starts_with("2026-01-02"));
    assert_eq!(row[3], "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11");
    assert_eq!(row[4], "{\"k\": 1}");
    assert_eq!(row[5], "\\x00ff");

    let key = vec![("id".to_string(), Some("1".to_string()))];
    let sql = update_sql(&db, "public", "dbcraft_t", "amount", Some("7.25"), &key).unwrap();
    assert_eq!(run_all(&db, &sql).await.unwrap().rows_affected, 1);

    let mut cur = db.query("SELECT pg_sleep(30)").await.unwrap();
    let cancel = cur.canceller();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        cancel.cancel().await.unwrap();
    });
    let started = std::time::Instant::now();
    let e = cur.fetch(10).await.unwrap_err();
    assert!(e.contains("cancel"), "{e}");
    assert!(started.elapsed() < Duration::from_secs(5));
    // Cancel must still work when every pooled connection (max 5) is busy.
    let mut cursors = Vec::new();
    for _ in 0..5 {
        cursors.push(db.query("SELECT pg_sleep(30)").await.unwrap());
    }
    let started = std::time::Instant::now();
    for c in &cursors {
        c.canceller().cancel().await.unwrap();
    }
    for c in &mut cursors {
        assert!(c.fetch(1).await.unwrap_err().contains("cancel"));
    }
    assert!(started.elapsed() < Duration::from_secs(5));
    drop(cursors);
    // Results the UI streams use their own connections: more than the pool holds leave it free.
    let streams: Vec<_> = futures_util::future::try_join_all((0..6).map(|_| db.stream("SELECT pg_sleep(30)"))).await.unwrap();
    let started = std::time::Instant::now();
    db.tables("public").await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    for c in &streams {
        c.canceller().cancel().await.unwrap();
    }
    drop(streams);
    // The next run gets a fresh connection: session settings of an earlier run never carry over.
    let mut set = db.stream("SET application_name = 'leaked'; SELECT current_setting('application_name')").await.unwrap();
    assert_eq!(set.fetch(10).await.unwrap().rows[0][0].as_deref(), Some("leaked"));
    let mut show = db.stream("SELECT current_setting('application_name')").await.unwrap();
    assert_ne!(show.fetch(10).await.unwrap().rows[0][0].as_deref(), Some("leaked"));
    run_all(&db, "DROP TABLE dbcraft_t").await.unwrap();
}

async fn count(db: &dyn Driver, sql: &str) -> String {
    run_all(db, sql).await.unwrap().rows[0][0].clone().unwrap()
}

async fn session_rows(s: &dyn Session, sql: &str) -> Result<Page> {
    let mut c = s.query(sql).await?;
    c.fetch(usize::MAX).await
}

#[tokio::test]
async fn sqlite_session_commits_and_rolls_back() {
    let path = std::env::temp_dir().join(format!("dbcraft-tx-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let opts = SqliteConnectOptions::new().filename(&path).create_if_missing(true);
    let db = Sqlite::connect(opts, 2).await.unwrap();
    run_all(&db, "CREATE TABLE t (n INTEGER)").await.unwrap();

    let s = db.session().await.unwrap();
    session_rows(s.as_ref(), "INSERT INTO t VALUES (1)").await.unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM t").await, "0", "uncommitted rows are invisible to the pool");
    s.rollback().await.unwrap();
    assert_eq!(session_rows(s.as_ref(), "SELECT count(*) FROM t").await.unwrap().rows[0][0].as_deref(), Some("0"));

    // A failing statement leaves the transaction usable.
    session_rows(s.as_ref(), "INSERT INTO t VALUES (2)").await.unwrap();
    assert!(session_rows(s.as_ref(), "INSERT INTO nope VALUES (1)").await.is_err());
    s.commit().await.unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM t").await, "1");

    // Aborting a running statement leaves the transaction untrusted: commit refuses, rollback recovers.
    session_rows(s.as_ref(), "INSERT INTO t VALUES (3)").await.unwrap();
    let mut cur = s
        .query("WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n) SELECT x FROM n")
        .await
        .unwrap();
    cur.fetch(10).await.unwrap();
    cur.canceller().cancel().await.unwrap();
    drop(cur);
    assert!(s.commit().await.unwrap_err().contains("roll back"));
    s.rollback().await.unwrap();
    session_rows(s.as_ref(), "INSERT INTO t VALUES (4)").await.unwrap();
    s.commit().await.unwrap();
    assert_eq!(count(&db, "SELECT group_concat(n) FROM t").await, "2,4");

    // An open session must not keep the pool from closing.
    session_rows(s.as_ref(), "INSERT INTO t VALUES (5)").await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), db.close()).await.expect("pool closed despite an open session");
    s.close().await;
    drop(s);
    let db = Sqlite::open_file(path.to_str().unwrap()).await.unwrap();
    assert_eq!(count(&db, "SELECT group_concat(n) FROM t").await, "2,4", "closing a session discards its work");
    db.close().await;
    let _ = std::fs::remove_file(&path);
}

/// Runs only with DBCRAFT_PG_URL set.
#[tokio::test]
async fn postgres_session_survives_errors_and_cancels() {
    let Ok(url) = std::env::var("DBCRAFT_PG_URL") else { return };
    let db = postgres::Postgres::connect(url.parse().unwrap()).await.unwrap();
    run_all(&db, "DROP TABLE IF EXISTS dbcraft_tx; CREATE TABLE dbcraft_tx (n int)").await.unwrap();
    let s = db.session().await.unwrap();

    session_rows(s.as_ref(), "INSERT INTO dbcraft_tx VALUES (1)").await.unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM dbcraft_tx").await, "0");
    // An error would abort the whole transaction on Postgres; the savepoint keeps it alive.
    assert!(session_rows(s.as_ref(), "SELECT 1/0").await.is_err());
    // So does cancelling a half-read result, which is what re-running in the same tab does.
    let mut cur = s.query("SELECT generate_series(1, 5000000)").await.unwrap();
    cur.fetch(100).await.unwrap();
    cur.canceller().cancel().await.unwrap();
    drop(cur);
    session_rows(s.as_ref(), "INSERT INTO dbcraft_tx VALUES (2)").await.unwrap();
    s.commit().await.unwrap();
    assert_eq!(count(&db, "SELECT string_agg(n::text, ',' ORDER BY n) FROM dbcraft_tx").await, "1,2");

    session_rows(s.as_ref(), "DELETE FROM dbcraft_tx").await.unwrap();
    s.rollback().await.unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM dbcraft_tx").await, "2");

    session_rows(s.as_ref(), "INSERT INTO dbcraft_tx VALUES (3)").await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), db.close()).await.expect("pool closed despite an open session");
    s.close().await;
    drop(s);
    let db = postgres::Postgres::connect(url.parse().unwrap()).await.unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM dbcraft_tx").await, "2");
    run_all(&db, "DROP TABLE dbcraft_tx").await.unwrap();
}

/// Runs only with DBCRAFT_MYSQL_URL set (MySQL or MariaDB), e.g. mysql://root:pw@127.0.0.1:3306/shop
async fn mysql_db() -> Option<mysql::MySql> {
    let url = std::env::var("DBCRAFT_MYSQL_URL").ok()?;
    let db = mysql::MySql::connect(url.parse().unwrap()).await.unwrap();
    run_all(&db, "CREATE TABLE IF NOT EXISTS dbcraft_ten (d int PRIMARY KEY);
                  INSERT IGNORE INTO dbcraft_ten VALUES (0),(1),(2),(3),(4),(5),(6),(7),(8),(9)").await.unwrap();
    Some(db)
}

/// Runs for minutes; KILL QUERY makes it fail with "interrupted" (SLEEP/BENCHMARK would just return).
const MYSQL_SLOW: &str = "SELECT sum(a.d + k.d) FROM dbcraft_ten a, dbcraft_ten b, dbcraft_ten c, dbcraft_ten d, dbcraft_ten e,
                          dbcraft_ten f, dbcraft_ten g, dbcraft_ten h, dbcraft_ten i, dbcraft_ten j, dbcraft_ten k";

#[tokio::test]
async fn mysql_smoke() {
    let Some(db) = mysql_db().await else { return };
    run_all(
        &db,
        "DROP TABLE IF EXISTS dbcraft_t;
         CREATE TABLE dbcraft_t (id int PRIMARY KEY, amount decimal(10,2), at datetime, j json, b varbinary(4),
                                 e enum('a','b'), name varchar(50)) CHARACTER SET utf8mb4;
         INSERT INTO dbcraft_t VALUES (1, 12.50, '2026-01-02 03:04:05', '{\"k\": 1}', x'00ff', 'b', 'สมชาย');",
    )
    .await
    .unwrap();
    let schema = count(&db, "SELECT DATABASE()").await;
    assert!(db.schemas().await.unwrap().contains(&schema));
    assert!(!db.schemas().await.unwrap().contains(&"mysql".to_string()), "system schemas are hidden");
    assert!(db.tables(&schema).await.unwrap().contains(&"dbcraft_t".to_string()));
    assert_eq!(header(&db, "SELECT * FROM dbcraft_t WHERE id < 0").await, header(&db, "SELECT * FROM dbcraft_t").await);
    let cols = db.columns(&schema, "dbcraft_t").await.unwrap();
    assert!(cols[0].primary_key && !cols[0].nullable && !cols[1].primary_key && cols[1].nullable);
    assert_eq!(cols[1].data_type, "decimal(10,2)");

    let page = run_all(&db, "SELECT * FROM dbcraft_t").await.unwrap();
    let row = &page.rows[0];
    let text = |i: usize| row[i].as_deref().unwrap();
    assert_eq!([text(0), text(1), text(2), text(5), text(6)], ["1", "12.50", "2026-01-02 03:04:05", "b", "สมชาย"]);
    assert!(text(3).contains("\"k\""));
    assert!(text(4).starts_with('<'), "non-UTF-8 bytes shown as a type marker: {}", text(4));

    // Edits round-trip quotes and backslashes exactly (backslash escapes are on by default).
    let key = vec![("id".to_string(), Some("1".to_string()))];
    let tricky = r"it's a \path\ with \' and \\";
    let sql = update_sql(&db, &schema, "dbcraft_t", "name", Some(tricky), &key).unwrap();
    assert!(sql.starts_with(&format!("UPDATE `{schema}`.`dbcraft_t` SET `name` = ")), "{sql}");
    assert_eq!(run_all(&db, &sql).await.unwrap().rows_affected, 1);
    assert_eq!(count(&db, "SELECT name FROM dbcraft_t").await, tricky);
    let page = run_all(&db, &db.select_page_sql(&schema, "dbcraft_t", &["id".into()], 10, 0)).await.unwrap();
    assert_eq!(page.rows.len(), 1);

    // A script runs every statement and counts the affected rows; an empty SELECT keeps its header.
    let script = run_all(&db, "UPDATE dbcraft_t SET amount = 1; UPDATE dbcraft_t SET amount = 2").await.unwrap();
    assert_eq!(script.rows_affected, 2);
    let empty = run_all(&db, "SELECT id, name FROM dbcraft_t WHERE id < 0").await.unwrap();
    assert_eq!(empty.columns.len(), 2);
    assert!(run_all(&db, "SELECT * FROM no_such_table").await.unwrap_err().contains("no_such_table"));

    // Cancel stops a long statement, also when every pooled connection (max 5) is busy.
    let mut cursors = Vec::new();
    for _ in 0..5 {
        cursors.push(db.query(MYSQL_SLOW).await.unwrap());
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let started = std::time::Instant::now();
    for c in &cursors {
        c.canceller().cancel().await.unwrap();
    }
    for c in &mut cursors {
        assert!(c.fetch(1).await.unwrap_err().contains("interrupted"));
    }
    assert!(started.elapsed() < Duration::from_secs(5));
    drop(cursors);
    assert_eq!(count(&db, "SELECT 1").await, "1", "connections are usable after a cancel");
    run_all(&db, "DROP TABLE dbcraft_t").await.unwrap();
}

#[tokio::test]
async fn mysql_session_survives_errors_and_cancels() {
    let Some(db) = mysql_db().await else { return };
    run_all(&db, "DROP TABLE IF EXISTS dbcraft_tx; CREATE TABLE dbcraft_tx (n int) ENGINE=InnoDB").await.unwrap();
    let s = db.session().await.unwrap();

    session_rows(s.as_ref(), "INSERT INTO dbcraft_tx VALUES (1)").await.unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM dbcraft_tx").await, "0", "uncommitted rows are invisible to the pool");
    assert!(session_rows(s.as_ref(), "INSERT INTO nope VALUES (1)").await.is_err());
    let mut cur = s.query(MYSQL_SLOW).await.unwrap();
    let cancel = cur.canceller();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        cancel.cancel().await.unwrap();
    });
    assert!(cur.fetch(1).await.unwrap_err().contains("interrupted"));
    drop(cur);
    session_rows(s.as_ref(), "INSERT INTO dbcraft_tx VALUES (2)").await.unwrap();
    s.commit().await.unwrap();
    assert_eq!(count(&db, "SELECT CAST(group_concat(n ORDER BY n) AS CHAR) FROM dbcraft_tx").await, "1,2");

    session_rows(s.as_ref(), "DELETE FROM dbcraft_tx").await.unwrap();
    s.rollback().await.unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM dbcraft_tx").await, "2");

    session_rows(s.as_ref(), "INSERT INTO dbcraft_tx VALUES (3)").await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), db.close()).await.expect("pool closed despite an open session");
    s.close().await;
    drop(s);
    let db = mysql_db().await.unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM dbcraft_tx").await, "2", "closing a session discards its work");
    run_all(&db, "DROP TABLE dbcraft_tx").await.unwrap();
}
