//! SQLite dump: schema SQL verbatim from sqlite_schema, rows as INSERTs built with quote(),
//! which writes REALs with enough digits to read back exactly and BLOBs as X'..'.

use futures_util::TryStreamExt;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use sqlx::{ConnectOptions, Connection};

use super::{Content, Header, Job, Output, Selection, Summary, quote_ident, topo};
use crate::driver::Result;

fn err(e: sqlx::Error) -> String {
    e.to_string()
}

pub async fn dump(path: &str, sel: &Selection, out: &mut Output, job: &Job) -> Result<Summary> {
    let mut c = SqliteConnectOptions::new().filename(path).read_only(true).connect().await.map_err(err)?;
    let r = dump_on(&mut c, sel, out, job).await;
    let _ = c.close().await;
    r
}

async fn dump_on(c: &mut SqliteConnection, sel: &Selection, out: &mut Output, job: &Job) -> Result<Summary> {
    // A read transaction keeps every table on the same snapshot.
    sqlx::query("BEGIN").execute(&mut *c).await.map_err(err)?;
    let mut warnings = Vec::new();
    let kinds: Vec<(String, String)> =
        sqlx::query_as("SELECT name, type FROM pragma_table_list WHERE schema = 'main' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'")
            .fetch_all(&mut *c)
            .await
            .map_err(err)?;
    let skipped = |name: &str| kinds.iter().any(|(n, k)| n == name && matches!(k.as_str(), "virtual" | "shadow"));
    let virtuals = kinds.iter().filter(|(_, k)| k == "virtual").count();
    if virtuals > 0 {
        warnings.push(format!("{virtuals} virtual table(s) (FTS, R*Tree, ...) not included"));
    }
    let objects: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT type, name, tbl_name, sql FROM sqlite_schema
         WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY rowid",
    )
    .fetch_all(&mut *c)
    .await
    .map_err(err)?;
    let objects: Vec<_> = objects
        .into_iter()
        .filter(|(kind, name, table, _)| {
            let owner = if matches!(kind.as_str(), "index" | "trigger") { table } else { name };
            sel.wants("main", owner) && !skipped(owner)
        })
        .collect();
    let tables: Vec<String> = objects.iter().filter(|(k, ..)| k == "table").map(|(_, n, ..)| n.clone()).collect();

    let header = Header { dialect: "sqlite".into(), schemas: vec!["main".into()], whole: sel.tables.is_none(), content: sel.content };
    out.put(&header.line())?;
    let total = tables.len() as u64 + 1;
    if sel.content != Content::DataOnly {
        out.put("\n-- Tables\n")?;
        for (_, _, _, sql) in objects.iter().filter(|(k, ..)| k == "table") {
            out.put(&format!("{sql};\n"))?;
        }
        // Apps keep their migration version here; without it they would migrate again.
        let (user_version, app_id): (i64, i64) =
            sqlx::query_as("SELECT (SELECT user_version FROM pragma_user_version), (SELECT application_id FROM pragma_application_id)")
                .fetch_one(&mut *c)
                .await
                .map_err(err)?;
        out.put(&format!("PRAGMA user_version = {user_version};\n"))?;
        if app_id != 0 {
            out.put(&format!("PRAGMA application_id = {app_id};\n"))?;
        }
    }
    if sel.content != Content::SchemaOnly {
        out.put("\n-- Data\n")?;
        let mut fks = Vec::new();
        for t in &tables {
            let refs: Vec<String> = sqlx::query_scalar("SELECT DISTINCT \"table\" FROM pragma_foreign_key_list(?1)")
                .bind(t)
                .fetch_all(&mut *c)
                .await
                .map_err(err)?;
            fks.extend(refs.into_iter().map(|r| (t.clone(), r)));
        }
        for (done, t) in topo(&tables, &fks).iter().enumerate() {
            job.check()?;
            job.progress(done as u64, total, t.clone());
            insert_rows(c, t, out, job).await?;
        }
        let has_seq: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'sqlite_sequence')")
            .fetch_one(&mut *c)
            .await
            .map_err(err)?;
        if has_seq {
            // AUTOINCREMENT counters, so restored tables never reuse an id.
            let rows: Vec<(String, String, String)> = sqlx::query_as("SELECT name, quote(name), quote(seq) FROM sqlite_sequence")
                .fetch_all(&mut *c)
                .await
                .map_err(err)?;
            for (_, name, seq) in rows.iter().filter(|(n, ..)| tables.contains(n)) {
                out.put(&format!("DELETE FROM sqlite_sequence WHERE name = {name};\n"))?;
                out.put(&format!("INSERT INTO sqlite_sequence (name, seq) VALUES ({name}, {seq});\n"))?;
            }
        }
    }
    if sel.content != Content::DataOnly {
        out.put("\n-- Indexes, views and triggers\n")?;
        for (_, _, _, sql) in objects.iter().filter(|(k, ..)| k != "table") {
            out.put(&format!("{sql};\n"))?;
        }
    }
    sqlx::query("COMMIT").execute(&mut *c).await.map_err(err)?;
    job.progress(total, total, "done");
    Ok(Summary { warnings, bytes: 0 })
}

async fn insert_rows(c: &mut SqliteConnection, table: &str, out: &mut Output, job: &Job) -> Result<()> {
    // hidden: 0 = normal column, 2 and 3 = generated (computed again on insert).
    let cols: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_xinfo(?1) WHERE hidden = 0 ORDER BY cid")
        .bind(table)
        .fetch_all(&mut *c)
        .await
        .map_err(err)?;
    if cols.is_empty() {
        return Ok(());
    }
    let list = cols.iter().map(|c| quote_ident(c)).collect::<Vec<_>>().join(", ");
    let values = cols.iter().map(|c| format!("quote({})", quote_ident(c))).collect::<Vec<_>>().join(" || ', ' || ");
    let prefix = format!("INSERT INTO {} ({list}) VALUES (", quote_ident(table));
    let sql = format!("SELECT {values} FROM {}", quote_ident(table));
    let mut rows = sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(sql)).fetch(&mut *c);
    let mut n = 0u32;
    while let Some(row) = rows.try_next().await.map_err(err)? {
        n = n.wrapping_add(1);
        if n % 1024 == 0 {
            job.check()?;
        }
        out.put(&prefix)?;
        out.put(&row)?;
        out.put(");\n")?;
    }
    Ok(())
}
