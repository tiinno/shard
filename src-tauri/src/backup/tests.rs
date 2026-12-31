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
        sqlx::query(sqlx::AssertSqlSafe(format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"))).execute(&mut admin).await.unwrap();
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
    assert!(e.starts_with("line 2:") && !e.contains(" at line "), "{e}");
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
        sqlx::query(sqlx::AssertSqlSafe(format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"))).execute(&mut admin).await.unwrap();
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
        sqlx::query(sqlx::AssertSqlSafe(format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"))).execute(&mut admin).await.unwrap();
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

/// Needs a throwaway MySQL or MariaDB server: DBCRAFT_MYSQL_URL=mysql://root:pw@127.0.0.1:3306/shop
#[tokio::test]
async fn mysql_round_trip() {
    let Ok(url) = std::env::var("DBCRAFT_MYSQL_URL") else { return };
    use sqlx::{Connection, Executor};
    let base: sqlx::mysql::MySqlConnectOptions = url.parse().unwrap();
    let mut admin = sqlx::mysql::MySqlConnection::connect_with(&base).await.unwrap();
    for db in ["dbcraft_my_src", "dbcraft_my_dst", "dbcraft_my_bad"] {
        admin.execute(sqlx::AssertSqlSafe(format!("DROP DATABASE IF EXISTS {db}"))).await.unwrap();
    }
    admin.execute("CREATE DATABASE dbcraft_my_src CHARACTER SET utf8mb4").await.unwrap();
    let src = base.clone().database("dbcraft_my_src");
    let mut c = sqlx::mysql::MySqlConnection::connect_with(&src).await.unwrap();
    for stmt in [
        "CREATE TABLE parent (id int AUTO_INCREMENT PRIMARY KEY, name varchar(50) NOT NULL) AUTO_INCREMENT = 1",
        r"CREATE TABLE `odd``name` (
            id int AUTO_INCREMENT PRIMARY KEY,
            parent_id int, s text, b varbinary(10), empty_b varbinary(10), f double, d decimal(12,4),
            at datetime(3), ts timestamp NULL, j json, e enum('x','y'), st set('a','b'), bits bit(4), p point,
            doubled int GENERATED ALWAYS AS (parent_id * 2) VIRTUAL,
            FOREIGN KEY (parent_id) REFERENCES parent(id)
         )",
        "CREATE TABLE counter (n int) ",
        "SET SESSION sql_mode = CONCAT(@@sql_mode, ',NO_AUTO_VALUE_ON_ZERO')",
        "INSERT INTO parent (id, name) VALUES (0, 'zero id'), (1, 'one'), (2, 'two')",
        r#"INSERT INTO `odd``name` (parent_id, s, b, empty_b, f, d, at, ts, j, e, st, bits, p) VALUES
            (1, 'quote '' backslash \\ newline \n tab \t nul \0 ctrl-z \Z ไทย 😀', x'00ff27', x'', 0.1, 12345678.1234,
             '2026-01-02 03:04:05.678', '2026-06-01 12:00:00', '{"k": [1, "two"]}', 'y', 'a,b', b'1010', POINT(1.5, 2)),
            (NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)"#,
        "CREATE VIEW v1 AS SELECT id, name FROM parent WHERE id > 0",
        "CREATE VIEW v0 AS SELECT count(*) AS n FROM v1",
        "CREATE TRIGGER parent_bi BEFORE INSERT ON parent FOR EACH ROW BEGIN
           IF NEW.name = '' THEN SET NEW.name = 'unnamed'; END IF;
           INSERT INTO counter VALUES (1);
         END",
        "CREATE FUNCTION twice(x int) RETURNS int DETERMINISTIC RETURN x * 2",
        "CREATE PROCEDURE bump() BEGIN DECLARE i int DEFAULT 0; WHILE i < 2 DO SET i = i + 1; END WHILE; SELECT i; END",
    ] {
        c.execute(stmt).await.unwrap_or_else(|e| panic!("{e}\n{stmt}"));
    }

    // Back up, restore under a new name, back up again: the two dumps must match.
    let dump1 = temp("my1.sql");
    let mut out = Output::create(&dump1).unwrap();
    let summary = mysql::dump(&src, &all(&["dbcraft_my_src"]), &mut out, &job()).await.unwrap();
    out.finish().unwrap();
    assert!(summary.warnings.is_empty(), "{:?}", summary.warnings);
    let text = std::fs::read_to_string(&dump1).unwrap();
    assert!(!text.contains("DEFINER="), "definers are left out");
    assert!(!text.contains("`dbcraft_my_src`.`"), "views use unqualified names");
    let r = restore::mysql(&base, &dump1, &Mode::New { name: "dbcraft_my_dst".into() }, &job()).await.unwrap();
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    let dst = base.clone().database("dbcraft_my_dst");
    let dump2 = temp("my2.sql");
    let mut out = Output::create(&dump2).unwrap();
    mysql::dump(&dst, &all(&["dbcraft_my_dst"]), &mut out, &job()).await.unwrap();
    out.finish().unwrap();
    let strip = |p: &Path| {
        std::fs::read_to_string(p)
            .unwrap()
            .lines()
            .filter(|l| !l.starts_with("-- db-craft-dump") && !l.starts_with("-- Database ") && !l.starts_with("USE ") && !l.starts_with("CREATE DATABASE "))
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(strip(&dump1), strip(&dump2));

    // The restored copy behaves: trigger, function, procedure, generated column, zero id, counter.
    let mut d = sqlx::mysql::MySqlConnection::connect_with(&dst).await.unwrap();
    let one = |sql: &'static str| sqlx::query_scalar::<_, String>(sql);
    assert_eq!(one("SELECT CAST(twice(21) AS CHAR)").fetch_one(&mut d).await.unwrap(), "42");
    d.execute("INSERT INTO parent (name) VALUES ('')").await.unwrap();
    assert_eq!(one("SELECT CAST(group_concat(id, ':', name ORDER BY id) AS CHAR) FROM parent").fetch_one(&mut d).await.unwrap(), "0:zero id,1:one,2:two,3:unnamed");
    assert_eq!(one("SELECT CAST(n AS CHAR) FROM v0").fetch_one(&mut d).await.unwrap(), "3");
    assert_eq!(
        one(r"SELECT CAST(CONCAT_WS('|', HEX(s), HEX(b), HEX(empty_b), doubled, bits + 0, ST_AsText(p)) AS CHAR) FROM `odd``name` WHERE id = 1")
            .fetch_one(&mut d)
            .await
            .unwrap(),
        one(r"SELECT CAST(CONCAT_WS('|', HEX(s), HEX(b), HEX(empty_b), doubled, bits + 0, ST_AsText(p)) AS CHAR) FROM dbcraft_my_src.`odd``name` WHERE id = 1")
            .fetch_one(&mut c)
            .await
            .unwrap()
    );
    sqlx::Executor::execute(&mut d, "CALL bump()").await.unwrap();

    // Replace is refused; a failing restore into a new database leaves no database behind.
    assert!(restore::mysql(&dst, &dump1, &Mode::Replace, &job()).await.unwrap_err().contains("not available"));
    let bad = temp("bad-my.sql");
    std::fs::write(&bad, "CREATE TABLE t (a int);\nINSERT INTO t VALUES (1);\nINSERT INTO nope VALUES (1);\n").unwrap();
    let e = restore::mysql(&base, &bad, &Mode::New { name: "dbcraft_my_bad".into() }, &job()).await.unwrap_err();
    assert!(e.starts_with("line 3:"), "{e}");
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM information_schema.schemata WHERE schema_name = 'dbcraft_my_bad'")
        .fetch_one(&mut admin)
        .await
        .unwrap();
    assert_eq!(left, 0);

    // A mysqldump-style file restores too: executable comments, DEFINER, DELIMITER.
    let md = temp("mysqldump.sql");
    std::fs::write(
        &md,
        "/*!40101 SET NAMES utf8mb4 */;\n/*!40103 SET TIME_ZONE='+00:00' */;\nCREATE TABLE m (a int);\n\
         /*!50001 CREATE ALGORITHM=UNDEFINED */\n/*!50013 DEFINER=`nobody`@`%` SQL SECURITY DEFINER */\n/*!50001 VIEW `mv` AS select `a` from `m` */;\n\
         DELIMITER ;;\n/*!50003 CREATE*/ /*!50017 DEFINER=`nobody`@`%`*/ /*!50003 TRIGGER m_bi BEFORE INSERT ON m FOR EACH ROW BEGIN SET NEW.a = NEW.a + 1; END */;;\nDELIMITER ;\n\
         INSERT INTO m VALUES (1);\n",
    )
    .unwrap();
    restore::mysql(&dst, &md, &Mode::Into, &job()).await.unwrap();
    assert_eq!(one("SELECT CAST(a AS CHAR) FROM mv").fetch_one(&mut d).await.unwrap(), "2");

    // A mysqldump --databases file into a new database: its view names the old database, which
    // does not exist here, and a table default that mentions DEFINER stays as it is.
    let mdb = temp("mysqldump-db.sql");
    std::fs::write(
        &mdb,
        "CREATE DATABASE /*!32312 IF NOT EXISTS*/ `dbcraft_my_gone`;\nUSE `dbcraft_my_gone`;\n\
         CREATE TABLE m (a int, note varchar(20) DEFAULT 'DEFINER=a@b');\nINSERT INTO m (a) VALUES (7);\n\
         /*!50001 CREATE ALGORITHM=UNDEFINED */\n/*!50013 DEFINER=`nobody`@`%` SQL SECURITY DEFINER */\n\
         /*!50001 VIEW `mv` AS select `dbcraft_my_gone`.`m`.`a` AS `a`,`dbcraft_my_gone`.`m`.`note` AS `note` from `dbcraft_my_gone`.`m` */;\n",
    )
    .unwrap();
    restore::mysql(&base, &mdb, &Mode::New { name: "dbcraft_my_md".into() }, &job()).await.unwrap();
    assert_eq!(
        one("SELECT CAST(CONCAT(a, ' ', note) AS CHAR) FROM dbcraft_my_md.mv").fetch_one(&mut admin).await.unwrap(),
        "7 DEFINER=a@b"
    );

    let _ = d.close().await;
    let _ = c.close().await;
    for db in ["dbcraft_my_src", "dbcraft_my_dst", "dbcraft_my_md"] {
        admin.execute(sqlx::AssertSqlSafe(format!("DROP DATABASE {db}"))).await.unwrap();
    }
}
