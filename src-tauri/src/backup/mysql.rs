//! MySQL / MariaDB dump in the mysql client's dialect, like `mysqldump --hex-blob`: structure
//! from SHOW CREATE, rows as multi-row INSERTs, triggers and routines inside `DELIMITER ;;`.
//! Every database gets `USE`, so names inside it stay unqualified and a single-database dump can
//! be restored under another name. DEFINER clauses are left out: the restoring user owns everything.

use futures_util::TryStreamExt;
use sqlx::mysql::{MySqlConnectOptions, MySqlConnection};
use sqlx::{AssertSqlSafe, Executor, Row};

use super::{Content, Header, Job, Output, Selection, Summary, topo};
use crate::driver::Result;

fn err(e: sqlx::Error) -> String {
    e.to_string()
}

pub fn quote_ident(s: &str) -> String {
    format!("`{}`", s.replace('`', "``"))
}

/// Session settings a restore needs: the dump's timestamps are UTC, keys and foreign keys are
/// checked once the data is in, and an explicit 0 in an AUTO_INCREMENT column stays 0.
const PRELUDE: &str = "SET NAMES utf8mb4;
SET time_zone = '+00:00';
SET foreign_key_checks = 0;
SET unique_checks = 0;
SET sql_mode = 'NO_AUTO_VALUE_ON_ZERO';
";

const INSERT_BATCH_BYTES: usize = 1 << 20;

/// Remove the first `DEFINER=user@host` (also inside `/*!50013 ... */`), so creating the object
/// needs no privilege over another account. Returns None when there is none.
pub fn strip_definer(sql: &str) -> Option<String> {
    let upper = sql.to_ascii_uppercase();
    let start = upper.find("DEFINER")?;
    let rest = &sql[start + 7..];
    let eq = rest.trim_start();
    let eq = eq.strip_prefix('=')?;
    let mut tail = eq.trim_start();
    // user, then @, then host; each part quoted with ` or ' or bare.
    for part in 0..2 {
        tail = match tail.chars().next()? {
            q @ ('`' | '\'' | '"') => {
                let mut end = None;
                let b = tail.as_bytes();
                let mut i = 1;
                while i < b.len() {
                    if b[i] as char == q {
                        if b.get(i + 1).is_some_and(|&n| n as char == q) {
                            i += 2;
                            continue;
                        }
                        end = Some(i);
                        break;
                    }
                    i += 1;
                }
                &tail[end? + 1..]
            }
            _ => tail.trim_start_matches(|c: char| c.is_alphanumeric() || "_.%-$".contains(c)),
        };
        if part == 0 {
            tail = tail.strip_prefix('@')?;
        }
    }
    Some(format!("{}{}", &sql[..start], tail.trim_start()))
}

/// Run a statement over the text protocol (any statement kind) and read every column as text.
async fn rows(c: &mut MySqlConnection, sql: &str) -> Result<Vec<Vec<Option<String>>>> {
    let rs = c.fetch_all(AssertSqlSafe(sql)).await.map_err(err)?;
    rs.iter()
        .map(|r| (0..r.len()).map(|i| r.try_get_unchecked::<Option<String>, _>(i).map_err(err)).collect())
        .collect()
}

/// Column `col` of the single row a SHOW CREATE returns.
async fn show_create(c: &mut MySqlConnection, sql: &str, col: usize) -> Result<Option<String>> {
    Ok(rows(c, sql).await?.into_iter().next().and_then(|mut r| r.get_mut(col).and_then(Option::take)))
}

async fn names(c: &mut MySqlConnection, sql: &'static str, db: &str) -> Result<Vec<(String, String)>> {
    sqlx::query_as(sql).bind(db).fetch_all(&mut *c).await.map_err(err)
}

pub async fn dump(opts: &MySqlConnectOptions, sel: &Selection, out: &mut Output, job: &Job) -> Result<Summary> {
    let mut c = super::mysql_connect(opts, job).await?;
    let r = dump_on(&mut c, sel, out, job).await;
    super::mysql_close(c, job).await;
    job.outcome(r)
}

struct Plan {
    db: String,
    tables: Vec<String>,
    views: Vec<String>,
}

async fn dump_on(c: &mut MySqlConnection, sel: &Selection, out: &mut Output, job: &Job) -> Result<Summary> {
    // One snapshot for every InnoDB table, without locking anything.
    c.execute("SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ").await.map_err(err)?;
    c.execute("START TRANSACTION WITH CONSISTENT SNAPSHOT").await.map_err(err)?;
    let mut warnings = Vec::new();
    let mut plans = Vec::new();
    for db in &sel.schemas {
        let objects = names(
            c,
            "SELECT CAST(table_name AS CHAR), CAST(table_type AS CHAR) FROM information_schema.tables
             WHERE table_schema = ? ORDER BY table_name",
            db,
        )
        .await?;
        let wanted = |kinds: &[&str]| -> Vec<String> {
            objects.iter().filter(|(n, k)| kinds.contains(&k.as_str()) && sel.wants(db, n)).map(|(n, _)| n.clone()).collect()
        };
        let sequences = wanted(&["SEQUENCE"]).len();
        if sequences > 0 {
            warnings.push(format!("{sequences} sequence(s) in {db} not included"));
        }
        plans.push(Plan { db: db.clone(), tables: wanted(&["BASE TABLE", "SYSTEM VERSIONED"]), views: wanted(&["VIEW"]) });
    }
    let total = plans.iter().map(|p| p.tables.len() as u64).sum::<u64>() + 1;
    let mut done = 0;

    let header = Header { dialect: "mysql".into(), schemas: sel.schemas.clone(), whole: sel.tables.is_none(), content: sel.content };
    out.put(&header.line())?;
    out.put(PRELUDE)?;
    let structure = sel.content != Content::DataOnly;
    for p in &plans {
        let q = quote_ident(&p.db);
        out.put(&format!("\n-- Database {q}\n"))?;
        if structure {
            if let Some(create) = show_create(c, &format!("SHOW CREATE DATABASE {q}"), 1).await? {
                out.put(&format!("{};\n", create.replacen("CREATE DATABASE ", "CREATE DATABASE IF NOT EXISTS ", 1)))?;
            }
        }
        out.put(&format!("USE {q};\n"))?;
        if structure {
            out.put("\n-- Tables\n")?;
            for t in &p.tables {
                let create = show_create(c, &format!("SHOW CREATE TABLE {q}.{}", quote_ident(t)), 1).await?;
                out.put(&format!("{};\n", create.ok_or_else(|| format!("SHOW CREATE TABLE {t} returned nothing"))?))?;
            }
        }
        if sel.content != Content::SchemaOnly {
            out.put("\n-- Data\n")?;
            for t in &p.tables {
                job.check()?;
                job.progress(done, total, format!("{}.{t}", p.db));
                done += 1;
                insert_rows(c, &p.db, t, out, job).await?;
            }
        }
        if structure {
            dump_code(c, p, sel, out, &mut warnings).await?;
        }
    }
    out.put("\nSET foreign_key_checks = 1;\nSET unique_checks = 1;\n")?;
    c.execute("COMMIT").await.map_err(err)?;
    job.progress(total, total, "done");
    Ok(Summary { warnings, bytes: 0 })
}

/// Views (in dependency order), triggers of the dumped tables, and, for a whole database,
/// stored procedures and functions.
async fn dump_code(c: &mut MySqlConnection, p: &Plan, sel: &Selection, out: &mut Output, warnings: &mut Vec<String>) -> Result<()> {
    let q = quote_ident(&p.db);
    // Views name their tables as `db`.`t`; unqualified, they follow the database on restore.
    let own = format!("{q}.");
    let mut views = Vec::new();
    for v in &p.views {
        let create = show_create(c, &format!("SHOW CREATE VIEW {q}.{}", quote_ident(v)), 1).await?;
        let create = create.ok_or_else(|| format!("SHOW CREATE VIEW {v} returned nothing"))?;
        let create = strip_definer(&create).unwrap_or(create).replace(&own, "");
        views.push((v.clone(), create));
    }
    let deps: Vec<(String, String)> = views
        .iter()
        .flat_map(|(v, sql)| p.views.iter().filter(move |w| *w != v && sql.contains(&quote_ident(w))).map(move |w| (v.clone(), w.clone())))
        .collect();
    if !views.is_empty() {
        out.put("\n-- Views\n")?;
        for v in topo(&p.views, &deps) {
            let (_, sql) = views.iter().find(|(n, _)| *n == v).unwrap();
            out.put(&format!("{sql};\n"))?;
        }
    }

    let triggers = names(
        c,
        "SELECT CAST(trigger_name AS CHAR), CAST(event_object_table AS CHAR) FROM information_schema.triggers
         WHERE trigger_schema = ? ORDER BY event_object_table, action_order",
        &p.db,
    )
    .await?;
    let mut code = Vec::new();
    for (name, _) in triggers.iter().filter(|(_, t)| p.tables.contains(t)) {
        code.push(("TRIGGER", name.clone()));
    }
    if sel.tables.is_none() {
        for (name, kind) in names(
            c,
            "SELECT CAST(routine_name AS CHAR), CAST(routine_type AS CHAR) FROM information_schema.routines
             WHERE routine_schema = ? ORDER BY routine_type, routine_name",
            &p.db,
        )
        .await?
        {
            code.push((if kind == "FUNCTION" { "FUNCTION" } else { "PROCEDURE" }, name));
        }
        let events: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM information_schema.events WHERE event_schema = ?")
            .bind(&p.db)
            .fetch_one(&mut *c)
            .await
            .map_err(err)?;
        if events > 0 {
            warnings.push(format!("{events} event(s) in {} not included", p.db));
        }
    }
    if code.is_empty() {
        return Ok(());
    }
    out.put("\n-- Triggers and routines\n")?;
    let mut unreadable = 0;
    for (kind, name) in code {
        // Columns: name, sql_mode, CREATE statement, ...; the statement is NULL without privileges.
        let r = rows(c, &format!("SHOW CREATE {kind} {q}.{}", quote_ident(&name))).await?;
        let (Some(mode), Some(create)) = (r.first().and_then(|r| r[1].clone()), r.first().and_then(|r| r[2].clone())) else {
            unreadable += 1;
            continue;
        };
        let create = strip_definer(&create).unwrap_or(create);
        // The body is parsed under the sql_mode it was created with (quotes, || ...).
        out.put(&format!(
            "SET @shard_sql_mode = @@sql_mode;\nSET sql_mode = '{}';\nDELIMITER ;;\n{create} ;;\nDELIMITER ;\nSET sql_mode = @shard_sql_mode;\n",
            mode.replace('\'', "''")
        ))?;
    }
    if unreadable > 0 {
        warnings.push(format!("{unreadable} trigger(s)/routine(s) in {} not readable with this user's privileges; not included", p.db));
    }
    Ok(())
}

const BINARY: &[&str] = &[
    "binary", "varbinary", "tinyblob", "blob", "mediumblob", "longblob", "bit", "geometry", "point", "linestring", "polygon",
    "multipoint", "multilinestring", "multipolygon", "geometrycollection", "geomcollection",
];
const NUMERIC: &[&str] =
    &["tinyint", "smallint", "mediumint", "int", "integer", "bigint", "decimal", "numeric", "float", "double", "real", "year"];

/// SQL that renders column `col` as a literal: hex for bytes, plain digits for numbers,
/// QUOTE() (backslash escapes) for everything else.
fn literal(col: &str, data_type: &str) -> String {
    let c = quote_ident(col);
    let t = data_type.to_ascii_lowercase();
    let e = if BINARY.contains(&t.as_str()) {
        format!("IF({c} IS NULL, 'NULL', IF(LENGTH({c}) = 0, '''''', CONCAT('0x', HEX({c}))))")
    } else if NUMERIC.contains(&t.as_str()) {
        format!("IFNULL(CAST({c} AS CHAR), 'NULL')")
    } else {
        format!("QUOTE({c})")
    };
    format!("CONVERT({e} USING utf8mb4)")
}

async fn insert_rows(c: &mut MySqlConnection, db: &str, table: &str, out: &mut Output, job: &Job) -> Result<()> {
    // Generated columns are computed again on insert, so they are left out.
    let cols: Vec<(String, String)> = sqlx::query_as(
        "SELECT CAST(column_name AS CHAR), CAST(data_type AS CHAR) FROM information_schema.columns
         WHERE table_schema = ? AND table_name = ? AND COALESCE(generation_expression, '') = '' ORDER BY ordinal_position",
    )
    .bind(db)
    .bind(table)
    .fetch_all(&mut *c)
    .await
    .map_err(err)?;
    if cols.is_empty() {
        return Ok(());
    }
    let list = cols.iter().map(|(n, _)| quote_ident(n)).collect::<Vec<_>>().join(", ");
    let values = cols.iter().map(|(n, t)| literal(n, t)).collect::<Vec<_>>().join(", ");
    let prefix = format!("INSERT INTO {} ({list}) VALUES\n", quote_ident(table));
    let sql = format!("SELECT CONCAT_WS(', ', {values}) FROM {}.{}", quote_ident(db), quote_ident(table));
    let mut stream = c.fetch(AssertSqlSafe(sql));
    let mut batch = String::new();
    let mut n = 0u32;
    while let Some(row) = stream.try_next().await.map_err(err)? {
        n = n.wrapping_add(1);
        if n % 1024 == 0 {
            job.check()?;
        }
        let v: &str = row.try_get_unchecked(0).map_err(err)?;
        batch.push_str(if batch.is_empty() { &prefix } else { ",\n" });
        batch.push('(');
        batch.push_str(v);
        batch.push(')');
        if batch.len() >= INSERT_BATCH_BYTES {
            out.put(&batch)?;
            out.put(";\n")?;
            batch.clear();
        }
    }
    if !batch.is_empty() {
        out.put(&batch)?;
        out.put(";\n")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_definers() {
        assert_eq!(
            strip_definer("CREATE DEFINER=`root`@`%` TRIGGER t BEFORE INSERT ON x FOR EACH ROW SET NEW.a = 1").as_deref(),
            Some("CREATE TRIGGER t BEFORE INSERT ON x FOR EACH ROW SET NEW.a = 1")
        );
        assert_eq!(
            strip_definer("CREATE ALGORITHM=UNDEFINED DEFINER=`a``b`@`10.0.%` SQL SECURITY DEFINER VIEW `v` AS select 1").as_deref(),
            Some("CREATE ALGORITHM=UNDEFINED SQL SECURITY DEFINER VIEW `v` AS select 1")
        );
        assert_eq!(
            strip_definer("/*!50013 DEFINER=root@localhost SQL SECURITY DEFINER */").as_deref(),
            Some("/*!50013 SQL SECURITY DEFINER */")
        );
        assert_eq!(strip_definer("CREATE VIEW v AS SELECT 'SQL SECURITY DEFINER'"), None);
    }
}
