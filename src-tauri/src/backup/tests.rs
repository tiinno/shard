use std::path::{Path, PathBuf};

use super::restore::{self, Mode};
use super::*;

/// Tests run in parallel and share this folder, so none of them deletes it.
fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dbcraft-backup-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn job() -> Job {
    Job::new(|_| {})
}

fn all(schemas: &[&str]) -> Selection {
    Selection { schemas: schemas.iter().map(|s| s.to_string()).collect(), tables: None, content: Content::All }
}

/// The dump without its header lines, which name the database.
fn body(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap().lines().filter(|l| !l.starts_with("-- db-craft-dump") && !l.starts_with("-- Database ")).collect::<Vec<_>>().join("\n")
}

#[test]
fn ui_json_shapes_deserialize() {
    let m: Vec<Mode> = serde_json::from_str(r#"[{"mode":"new","name":"x"},{"mode":"into"},{"mode":"replace"}]"#).unwrap();
    assert!(matches!(&m[..], [Mode::New { name }, Mode::Into, Mode::Replace] if name == "x"));
    let s: Selection = serde_json::from_str(r#"{"schemas":["public"],"tables":null,"content":"schema_only"}"#).unwrap();
    assert!(s.tables.is_none() && s.content == Content::SchemaOnly);
    let s: Selection = serde_json::from_str(r#"{"schemas":["public"],"tables":[["public","t"]],"content":"data_only"}"#).unwrap();
    assert_eq!(s.tables.unwrap(), [("public".to_string(), "t".to_string())]);
}

#[test]
fn refuses_pg_dump_archives() {
    let f = temp("archive.backup");
    std::fs::write(&f, b"PGDMP\x01\x0e\x00binary").unwrap();
    let e = futures_util::FutureExt::now_or_never(restore::sqlite(Path::new("/nonexistent"), &f, &Mode::Into, &job())).unwrap().unwrap_err();
    assert!(e.contains("pg_restore -f out.sql"), "{e}");
}

#[test]
fn topo_orders_dependencies_first_and_survives_cycles() {
    assert_eq!(topo(&[1, 2, 3], &[(1, 2), (2, 3)]), [3, 2, 1]);
    let mut cyc = topo(&[1, 2], &[(1, 2), (2, 1)]);
    cyc.sort();
    assert_eq!(cyc, [1, 2]);
}

#[tokio::test]
async fn sqlite_round_trip() {
    let src = temp("src.db");
    let _ = std::fs::remove_file(&src);
    {
        use sqlx::{ConnectOptions, Connection};
        let mut c = sqlx::sqlite::SqliteConnectOptions::new().filename(&src).create_if_missing(true).connect().await.unwrap();
        sqlx::raw_sql(
            "PRAGMA user_version = 7;
             CREATE TABLE parent (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, r REAL, b BLOB);
             CREATE TABLE child (id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES parent(id), full TEXT GENERATED ALWAYS AS (id || '-' || parent_id) STORED);
             CREATE TABLE \"odd \"\"name\" ([x;y] TEXT);
             CREATE INDEX child_parent ON child (parent_id);
             CREATE VIEW v AS SELECT p.name, c.id FROM parent p JOIN child c ON c.parent_id = p.id;
             CREATE TRIGGER t AFTER DELETE ON parent BEGIN DELETE FROM child WHERE parent_id = old.id; UPDATE parent SET name = CASE WHEN 1 THEN name END WHERE 0; END;
             INSERT INTO parent (name, r, b) VALUES ('a', 0.1 + 0.2, X'00FF'), ('it''s; tricky', 1e308, NULL), ('ไทย', -0.0, X'');
             DELETE FROM parent WHERE id = 3;
             INSERT INTO child (id, parent_id) VALUES (1, 1), (2, 2);
             INSERT INTO \"odd \"\"name\" VALUES ('x');",
        )
        .execute(&mut c)
        .await
        .unwrap();
        c.close().await.unwrap();
    }
    let dump1 = temp("one.sql");
    let mut out = Output::create(&dump1).unwrap();
    let s = sqlite::dump(src.to_str().unwrap(), &all(&["main"]), &mut out, &job()).await.unwrap();
    out.finish().unwrap();
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);

    let dst = temp("dst.db");
    let _ = std::fs::remove_file(&dst);
    restore::sqlite(&dst, &dump1, &Mode::New { name: String::new() }, &job()).await.unwrap();
    let dump2 = temp("two.sql");
    let mut out = Output::create(&dump2).unwrap();
    sqlite::dump(dst.to_str().unwrap(), &all(&["main"]), &mut out, &job()).await.unwrap();
    out.finish().unwrap();
    assert_eq!(body(&dump1), body(&dump2));

    use sqlx::{ConnectOptions, Connection};
    let mut c = sqlx::sqlite::SqliteConnectOptions::new().filename(&dst).connect().await.unwrap();
    let r: f64 = sqlx::query_scalar("SELECT r FROM parent WHERE id = 1").fetch_one(&mut c).await.unwrap();
    assert_eq!(r, 0.1 + 0.2);
    let seq: i64 = sqlx::query_scalar("SELECT seq FROM sqlite_sequence WHERE name = 'parent'").fetch_one(&mut c).await.unwrap();
    assert_eq!(seq, 3, "AUTOINCREMENT counter survives");
    let v: i64 = sqlx::query_scalar("PRAGMA user_version").fetch_one(&mut c).await.unwrap();
    assert_eq!(v, 7, "user_version survives");
    c.close().await.unwrap();

    // Replace: a broken script changes nothing; a good one swaps the file.
    let bad = temp("bad.sql");
    std::fs::write(&bad, format!("{}CREATE TABLE z (a);\nNOT SQL;\n", std::fs::read_to_string(&dump1).unwrap().lines().next().unwrap().to_owned() + "\n")).unwrap();
    let e = restore::sqlite(&dst, &bad, &Mode::Replace, &job()).await.unwrap_err();
    assert!(e.starts_with("line 3:"), "{e}");
    assert!(!PathBuf::from(format!("{}.dbcraft-restore", dst.display())).exists());
    restore::sqlite(&dst, &dump1, &Mode::Replace, &job()).await.unwrap();

    // Into: a failing statement rolls the whole file back.
    std::fs::write(&bad, "INSERT INTO parent (name) VALUES ('new');\nINSERT INTO nope VALUES (1);\n").unwrap();
    assert!(restore::sqlite(&dst, &bad, &Mode::Into, &job()).await.is_err());
    let mut c = sqlx::sqlite::SqliteConnectOptions::new().filename(&dst).connect().await.unwrap();
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM parent").fetch_one(&mut c).await.unwrap();
    assert_eq!(n, 2);
    c.close().await.unwrap();

    // A data-only, table-picked dump cannot replace.
    let part = temp("part.sql");
    let mut out = Output::create(&part).unwrap();
    let sel = Selection { schemas: vec!["main".into()], tables: Some(vec![("main".into(), "child".into())]), content: Content::DataOnly };
    sqlite::dump(dst.to_str().unwrap(), &sel, &mut out, &job()).await.unwrap();
    out.finish().unwrap();
    assert!(restore::sqlite(&dst, &part, &Mode::Replace, &job()).await.is_err());
    assert!(std::fs::read_to_string(&part).unwrap().contains("INSERT INTO \"child\" (\"id\", \"parent_id\") VALUES (1, 1);"));
}

/// Needs a throwaway server: DBCRAFT_PG_URL=postgres://postgres:pw@localhost:54329/postgres
#[tokio::test]
async fn postgres_round_trip() {
    let Ok(url) = std::env::var("DBCRAFT_PG_URL") else { return };
    use sqlx::Connection;
    let base: sqlx::postgres::PgConnectOptions = url.parse().unwrap();
    let mut admin = sqlx::postgres::PgConnection::connect_with(&base).await.unwrap();
    for db in ["dbcraft_bk_src", "dbcraft_bk_dst", "dbcraft_bk_bad"] {
        sqlx::query(&format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)")).execute(&mut admin).await.unwrap();
    }
    sqlx::query("DROP ROLE IF EXISTS dbcraft_app").execute(&mut admin).await.unwrap();
    let fixture = temp("fixture.sql");
    std::fs::write(&fixture, include_str!("fixture_pg.sql")).unwrap();
    // The fixture itself goes in through restore, which exercises the splitter on hand-written SQL.
    restore::postgres(&base, &fixture, &Mode::New { name: "dbcraft_bk_src".into() }, &job()).await.unwrap();

    // Managed servers often set timeouts per role or database; backup and restore must not die of them.
    sqlx::raw_sql("ALTER DATABASE dbcraft_bk_src SET statement_timeout = '1ms'; ALTER DATABASE dbcraft_bk_src SET idle_in_transaction_session_timeout = '1ms';")
        .execute(&mut admin)
        .await
        .unwrap();
    let src = base.clone().database("dbcraft_bk_src");
    let dump1 = temp("pg1.sql");
    let mut out = Output::create(&dump1).unwrap();
    let s = pg::dump(&src, &all(&["public", "Sales Dept"]), &mut out, &job()).await.unwrap();
    out.finish().unwrap();
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);

    restore::postgres(&src, &dump1, &Mode::New { name: "dbcraft_bk_dst".into() }, &job()).await.unwrap();
    let dst = base.clone().database("dbcraft_bk_dst");
    let dump2 = temp("pg2.sql");
    let mut out = Output::create(&dump2).unwrap();
    pg::dump(&dst, &all(&["public", "Sales Dept"]), &mut out, &job()).await.unwrap();
    out.finish().unwrap();
    assert_eq!(body(&dump1), body(&dump2));

    // Replace on top of itself, then a failing new-database restore leaves no database behind.
    restore::postgres(&dst, &dump1, &Mode::Replace, &job()).await.unwrap();
    let bad = temp("pgbad.sql");
    std::fs::write(&bad, "CREATE TABLE a (x int);\nCOPY a (x) FROM stdin;\n1\nnot a number\n\\.\n").unwrap();
    let e = restore::postgres(&src, &bad, &Mode::New { name: "dbcraft_bk_bad".into() }, &job()).await.unwrap_err();
    assert!(e.starts_with("line 2:"), "{e}");
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = 'dbcraft_bk_bad')").fetch_one(&mut admin).await.unwrap();
    assert!(!exists);

    // Cancel mid-way: the Into restore is rolled back.
    let j = job();
    j.cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(restore::postgres(&dst, &bad, &Mode::Into, &j).await.unwrap_err(), "cancelled");

    // Picking one table leaves out the FK to a table outside the pick, with a warning.
    let sel = Selection { schemas: vec!["Sales Dept".into()], tables: Some(vec![("Sales Dept".into(), "Customer".into())]), content: Content::All };
    let part = temp("pgpart.sql");
    let mut out = Output::create(&part).unwrap();
    let s = pg::dump(&src, &sel, &mut out, &job()).await.unwrap();
    out.finish().unwrap();
    assert_eq!(s.warnings, ["1 foreign key(s) left out: they point at tables not in this backup"]);

    // Replace refuses when the drop would take things the backup lacks, and changes nothing.
    let mut d = sqlx::postgres::PgConnection::connect_with(&dst).await.unwrap();
    sqlx::raw_sql("CREATE SCHEMA other; CREATE VIEW other.v AS SELECT * FROM public.orders; CREATE ROLE dbcraft_app; GRANT SELECT ON public.orders TO dbcraft_app;")
        .execute(&mut d)
        .await
        .unwrap();
    let e = restore::postgres(&dst, &dump1, &Mode::Replace, &job()).await.unwrap_err();
    assert!(e.contains("view other.v (outside the backup)") && e.contains("grants on public.orders"), "{e}");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM other.v").fetch_one(&mut d).await.unwrap();
    assert_eq!(n, 3);
    sqlx::raw_sql("DROP SCHEMA other CASCADE; REVOKE ALL ON public.orders FROM dbcraft_app; DROP ROLE dbcraft_app;").execute(&mut d).await.unwrap();

    // Cancel interrupts a Replace stuck behind another session's lock.
    sqlx::raw_sql("BEGIN; LOCK TABLE public.orders IN ACCESS SHARE MODE;").execute(&mut d).await.unwrap();
    let j = std::sync::Arc::new(job());
    let (j2, dst2, dump) = (j.clone(), dst.clone(), dump1.clone());
    let task = tokio::spawn(async move { restore::postgres(&dst2, &dump, &Mode::Replace, &j2).await });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let t = std::time::Instant::now();
    j.cancel().await;
    assert_eq!(task.await.unwrap().unwrap_err(), "cancelled");
    assert!(t.elapsed().as_secs() < 3, "cancel took {:?}", t.elapsed());
    sqlx::raw_sql("ROLLBACK").execute(&mut d).await.unwrap();
    d.close().await.unwrap();
    admin.close().await.unwrap();
}

/// Cancel while data is streaming: backup leaves no file, restore leaves no trace.
#[tokio::test]
async fn postgres_cancel_mid_stream() {
    let Ok(url) = std::env::var("DBCRAFT_PG_URL") else { return };
    use sqlx::Connection;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    let base: sqlx::postgres::PgConnectOptions = url.parse().unwrap();
    let mut admin = sqlx::postgres::PgConnection::connect_with(&base).await.unwrap();
    for db in ["dbcraft_bk_big", "dbcraft_bk_big2", "dbcraft_bk_big3"] {
        sqlx::query(&format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)")).execute(&mut admin).await.unwrap();
    }
    sqlx::query("CREATE DATABASE dbcraft_bk_big").execute(&mut admin).await.unwrap();
    sqlx::query("CREATE DATABASE dbcraft_bk_big2").execute(&mut admin).await.unwrap();
    let big = base.clone().database("dbcraft_bk_big");
    let mut c = sqlx::postgres::PgConnection::connect_with(&big).await.unwrap();
    sqlx::query("CREATE TABLE big AS SELECT g, md5(g::text) AS m FROM generate_series(1, 1000000) g").execute(&mut c).await.unwrap();
    c.close().await.unwrap();

    // A job that cancels itself once progress shows the data is streaming.
    let cancelling = |when: fn(&Progress) -> bool| {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let j = Arc::new(Job::new(move |p| {
            if when(&p) {
                let _ = tx.send(());
            }
        }));
        let j2 = j.clone();
        let canceller = async move {
            rx.recv().await;
            j2.cancel().await;
            Instant::now()
        };
        (j, canceller)
    };

    // Backup, cancelled while the table is being copied out.
    let file = temp("big.sql");
    let (j, canceller) = cancelling(|p| p.label == "public.big");
    let mut out = Output::create(&file).unwrap();
    let sel = all(&["public"]);
    let (r, at) = tokio::join!(pg::dump(&big, &sel, &mut out, &j), canceller);
    drop(out);
    assert_eq!(r.unwrap_err(), "cancelled");
    assert!(at.elapsed() < Duration::from_secs(2));
    assert!(!file.exists() && !file.with_extension("sql.part").exists());

    // A full dump to restore from.
    let mut out = Output::create(&file).unwrap();
    pg::dump(&big, &all(&["public"]), &mut out, &job()).await.unwrap();
    out.finish().unwrap();

    // Into, cancelled a tenth of the way into the COPY data: rolled back.
    let big2 = base.clone().database("dbcraft_bk_big2");
    let (j, canceller) = cancelling(|p| p.done * 10 > p.total);
    let (r, _) = tokio::join!(restore::postgres(&big2, &file, &Mode::Into, &j), canceller);
    assert_eq!(r.unwrap_err(), "cancelled");
    let mut c = sqlx::postgres::PgConnection::connect_with(&big2).await.unwrap();
    let t: Option<String> = sqlx::query_scalar("SELECT to_regclass('public.big')::text").fetch_one(&mut c).await.unwrap();
    assert_eq!(t, None);
    c.close().await.unwrap();

    // New: the half-made database is dropped.
    let (j, canceller) = cancelling(|p| p.done * 10 > p.total);
    let new = Mode::New { name: "dbcraft_bk_big3".into() };
    let (r, _) = tokio::join!(restore::postgres(&big, &file, &new, &j), canceller);
    assert_eq!(r.unwrap_err(), "cancelled");
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = 'dbcraft_bk_big3')").fetch_one(&mut admin).await.unwrap();
    assert!(!exists);
    for db in ["dbcraft_bk_big", "dbcraft_bk_big2"] {
        sqlx::query(&format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)")).execute(&mut admin).await.unwrap();
    }
    admin.close().await.unwrap();
}

/// A pg_dump plain file (with its `\restrict` lines and COPY blocks) restores too.
/// DBCRAFT_PGDUMP_FILE=<pg_dump output> plus DBCRAFT_PG_URL.
#[tokio::test]
async fn postgres_restores_pg_dump_plain_file() {
    let (Ok(url), Ok(file)) = (std::env::var("DBCRAFT_PG_URL"), std::env::var("DBCRAFT_PGDUMP_FILE")) else { return };
    use sqlx::Connection;
    let base: sqlx::postgres::PgConnectOptions = url.parse().unwrap();
    let mut admin = sqlx::postgres::PgConnection::connect_with(&base).await.unwrap();
    sqlx::query("DROP DATABASE IF EXISTS dbcraft_bk_plain WITH (FORCE)").execute(&mut admin).await.unwrap();
    let s = restore::postgres(&base, Path::new(&file), &Mode::New { name: "dbcraft_bk_plain".into() }, &job()).await.unwrap();
    assert!(s.warnings.iter().any(|w| w.contains("psql command")), "{:?}", s.warnings);
    admin.close().await.unwrap();
}
