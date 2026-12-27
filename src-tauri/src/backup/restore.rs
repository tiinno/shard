//! Run a SQL script (Shard dump, pg_dump plain file, sqlite3 `.dump`, mysqldump output).
//! Postgres and SQLite run it inside one transaction, so a failed or cancelled restore changes
//! nothing. MySQL commits every CREATE at once, so it only restores into a new database, which
//! is dropped again on failure, or into an existing one, where a failure leaves what ran.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use sqlx::mysql::{MySqlConnectOptions, MySqlConnection};
use sqlx::postgres::{PgConnectOptions, PgConnection};
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use sqlx::{AssertSqlSafe, ConnectOptions, Connection};

use super::split::{Splitter, Stmt, is_transaction_control};
use super::{Content, Header, Job, Summary, quote_ident};
use crate::driver::Result;

fn err(e: sqlx::Error) -> String {
    e.to_string()
}

#[derive(Deserialize, Clone, Debug)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Mode {
    /// Postgres, MySQL: a database of this name on the same server. SQLite: a new file at this path.
    New { name: String },
    /// Run the script against the connection's own database, keeping what is there.
    Into,
    /// Drop the dump's schemas (Postgres) or start from an empty file (SQLite), then restore.
    Replace,
}

pub fn read_header(file: &Path) -> Result<Option<Header>> {
    let mut line = String::new();
    BufReader::new(std::fs::File::open(file).map_err(|e| e.to_string())?).read_line(&mut line).map_err(|e| e.to_string())?;
    Ok(Header::parse(&line))
}

/// Replace throws away what is there, so only a complete dump with the schema may do it.
fn check_header(file: &Path, dialect: &str, mode: &Mode) -> Result<Option<Header>> {
    let mut magic = [0u8; 5];
    let n = std::io::Read::read(&mut std::fs::File::open(file).map_err(|e| e.to_string())?, &mut magic).map_err(|e| e.to_string())?;
    if &magic[..n] == b"PGDMP" {
        return Err("this is a pg_dump custom-format archive; Shard restores plain SQL. Convert it first: pg_restore -f out.sql <file>".into());
    }
    let header = read_header(file)?;
    if let Some(h) = &header {
        if h.dialect != dialect {
            return Err(format!("this is a {} backup; restore it into a {} connection", h.dialect, h.dialect));
        }
    }
    if matches!(mode, Mode::Replace) {
        match &header {
            Some(h) if h.whole && h.content != Content::DataOnly => {}
            Some(_) => return Err("replace needs a backup of whole schemas with their structure; restore into a new database instead".into()),
            None => return Err("replace needs a backup made by Shard; restore into a new database instead".into()),
        }
    }
    Ok(header)
}

fn open(file: &Path, sqlite: bool) -> Result<(Splitter<BufReader<std::fs::File>>, u64)> {
    let f = std::fs::File::open(file).map_err(|e| e.to_string())?;
    let size = f.metadata().map_err(|e| e.to_string())?.len();
    Ok((Splitter::new(BufReader::with_capacity(1 << 20, f), sqlite), size))
}

/// One statement over the simple-query protocol: no prepare, so any statement kind runs.
/// (`sqlx::raw_sql` would do the same but its future is not `Send` for Tauri commands.)
async fn exec(c: &mut PgConnection, sql: &str) -> std::result::Result<(), sqlx::Error> {
    sqlx::Executor::execute(c, AssertSqlSafe(sql)).await.map(|_| ())
}

fn failed(s: &Stmt, e: impl std::fmt::Display) -> String {
    let mut sql: String = s.sql.chars().take(300).collect();
    if sql.len() < s.sql.len() {
        sql.push_str(" ...");
    }
    format!("line {}: {e}\n\n{sql}", s.line)
}

#[derive(Default)]
struct Skipped {
    transaction: usize,
    ownership: usize,
    schema_props: usize,
    definers: usize,
}

impl Skipped {
    fn into_summary(self, meta: usize) -> Summary {
        let mut warnings = Vec::new();
        if self.ownership > 0 {
            warnings.push(format!("{} owner/GRANT/REVOKE statement(s) skipped; objects belong to the restoring user", self.ownership));
        }
        if self.transaction > 0 {
            warnings.push(format!("{} BEGIN/COMMIT statement(s) skipped; the restore runs in one transaction", self.transaction));
        }
        if self.schema_props > 0 {
            warnings.push(format!("{} schema owner/grant/comment setting(s) could not be restored after the replace", self.schema_props));
        }
        if self.definers > 0 {
            warnings.push(format!("{} DEFINER clause(s) dropped; views, triggers and routines belong to the restoring user", self.definers));
        }
        if meta > 0 {
            warnings.push(format!("{meta} psql command line(s) (\\connect, ...) skipped"));
        }
        Summary { warnings, bytes: 0 }
    }
}

/// Roles and grants rarely exist on the target server, and they are not needed to get the data back.
fn is_ownership(sql: &str) -> bool {
    let upper = sql.to_uppercase();
    upper.starts_with("GRANT ")
        || upper.starts_with("REVOKE ")
        || upper.starts_with("ALTER DEFAULT PRIVILEGES")
        || (upper.starts_with("ALTER ") && upper.contains(" OWNER TO "))
        || upper.starts_with("COMMENT ON EXTENSION ")
}

pub async fn postgres(opts: &PgConnectOptions, file: &Path, mode: &Mode, job: &Job) -> Result<Summary> {
    let header = check_header(file, "postgres", mode)?;
    match mode {
        Mode::New { name } => {
            let name = name.trim();
            if name.is_empty() {
                return Err("enter a name for the new database".into());
            }
            let mut admin = super::pg_connect(opts, job).await?;
            sqlx::query(AssertSqlSafe(format!("CREATE DATABASE {}", quote_ident(name)))).execute(&mut admin).await.map_err(err)?;
            let r = run_pg(&opts.clone().database(name), file, Vec::new(), job).await;
            if let Err(e) = r {
                // Nothing half-restored is left behind. WITH (FORCE) needs Postgres 13.
                let q = quote_ident(name);
                let dropped = sqlx::query(AssertSqlSafe(format!("DROP DATABASE IF EXISTS {q} WITH (FORCE)"))).execute(&mut admin).await.is_ok()
                    || sqlx::query(AssertSqlSafe(format!("DROP DATABASE IF EXISTS {q}"))).execute(&mut admin).await.is_ok();
                let _ = admin.close().await;
                return Err(if dropped { e } else { format!("{e}\nThe new database {q} could not be dropped; drop it by hand.") });
            }
            let _ = admin.close().await;
            r
        }
        Mode::Into => run_pg(opts, file, Vec::new(), job).await,
        Mode::Replace => run_pg(opts, file, header.map(|h| h.schemas).unwrap_or_default(), job).await,
    }
}

async fn run_pg(opts: &PgConnectOptions, file: &Path, drop_schemas: Vec<String>, job: &Job) -> Result<Summary> {
    let mut c = super::pg_connect(opts, job).await?;
    let r = run_pg_on(&mut c, file, drop_schemas, job).await;
    // On error the transaction is still open; closing the connection rolls it back.
    super::pg_close(c, job).await;
    job.outcome(r)
}

/// What `DROP SCHEMA ... CASCADE` would take that the backup cannot bring back: objects in
/// other schemas built on these, and owners, grants and policies inside them.
const REPLACE_LOSSES: &str = "
    WITH s AS (SELECT oid FROM pg_namespace WHERE nspname = ANY($1)),
    targets AS (
        SELECT 'pg_class'::regclass::oid AS cls, oid FROM pg_class WHERE relnamespace IN (SELECT oid FROM s)
        UNION ALL SELECT 'pg_type'::regclass::oid, oid FROM pg_type WHERE typnamespace IN (SELECT oid FROM s)
        UNION ALL SELECT 'pg_proc'::regclass::oid, oid FROM pg_proc WHERE pronamespace IN (SELECT oid FROM s)
        UNION ALL SELECT 'pg_namespace'::regclass::oid, oid FROM s)
    (SELECT DISTINCT CASE WHEN d.classid = 'pg_rewrite'::regclass  -- a view, not its internal rule
                 THEN pg_describe_object('pg_class'::regclass, (SELECT ev_class FROM pg_rewrite WHERE oid = d.objid), 0)
                 ELSE pg_describe_object(d.classid, d.objid, 0) END || ' (outside the backup)'
     FROM pg_depend d JOIN targets t ON t.cls = d.refclassid AND t.oid = d.refobjid,
          LATERAL (SELECT CASE d.classid
            WHEN 'pg_class'::regclass THEN (SELECT relnamespace FROM pg_class WHERE oid = d.objid)
            WHEN 'pg_type'::regclass THEN (SELECT typnamespace FROM pg_type WHERE oid = d.objid)
            WHEN 'pg_proc'::regclass THEN (SELECT pronamespace FROM pg_proc WHERE oid = d.objid)
            WHEN 'pg_constraint'::regclass THEN (SELECT connamespace FROM pg_constraint WHERE oid = d.objid)
            WHEN 'pg_attrdef'::regclass THEN (SELECT c.relnamespace FROM pg_attrdef a JOIN pg_class c ON c.oid = a.adrelid WHERE a.oid = d.objid)
            WHEN 'pg_rewrite'::regclass THEN (SELECT c.relnamespace FROM pg_rewrite r JOIN pg_class c ON c.oid = r.ev_class WHERE r.oid = d.objid)
            WHEN 'pg_trigger'::regclass THEN (SELECT c.relnamespace FROM pg_trigger g JOIN pg_class c ON c.oid = g.tgrelid WHERE g.oid = d.objid)
            WHEN 'pg_policy'::regclass THEN (SELECT c.relnamespace FROM pg_policy p JOIN pg_class c ON c.oid = p.polrelid WHERE p.oid = d.objid)
            WHEN 'pg_statistic_ext'::regclass THEN (SELECT stxnamespace FROM pg_statistic_ext WHERE oid = d.objid)
            WHEN 'pg_operator'::regclass THEN (SELECT oprnamespace FROM pg_operator WHERE oid = d.objid)
            WHEN 'pg_collation'::regclass THEN (SELECT collnamespace FROM pg_collation WHERE oid = d.objid)
          END AS nsp) o
     -- An unknown kind (NULL schema) counts as outside: better to refuse than to lose it.
     WHERE d.deptype IN ('n','a') AND d.classid <> 'pg_extension'::regclass
       AND (o.nsp IS NULL OR o.nsp NOT IN (SELECT oid FROM s))
     LIMIT 5)
    UNION ALL
    (SELECT format('%I.%I is owned by %s', c.relnamespace::regnamespace, c.relname, pg_get_userbyid(c.relowner))
     FROM pg_class c WHERE c.relnamespace IN (SELECT oid FROM s) AND c.relkind IN ('r','p','v','m','S','f')
       AND pg_get_userbyid(c.relowner) <> current_user LIMIT 5)
    UNION ALL
    (SELECT format('grants on %I.%I', c.relnamespace::regnamespace, c.relname) FROM pg_class c
     WHERE c.relnamespace IN (SELECT oid FROM s)
       AND (EXISTS (SELECT 1 FROM aclexplode(c.relacl) a WHERE a.grantee <> c.relowner)
            OR EXISTS (SELECT 1 FROM pg_attribute a WHERE a.attrelid = c.oid AND a.attacl IS NOT NULL)) LIMIT 5)
    UNION ALL
    (SELECT format('policy %I on %I.%I', p.polname, c.relnamespace::regnamespace, c.relname) FROM pg_policy p
     JOIN pg_class c ON c.oid = p.polrelid WHERE c.relnamespace IN (SELECT oid FROM s) LIMIT 5)";

async fn run_pg_on(c: &mut PgConnection, file: &Path, drop_schemas: Vec<String>, job: &Job) -> Result<Summary> {
    let (mut split, size) = open(file, false)?;
    let mut skipped = Skipped::default();
    sqlx::query("BEGIN").execute(&mut *c).await.map_err(err)?;
    if !drop_schemas.is_empty() {
        let losses: Vec<String> = sqlx::query_scalar(REPLACE_LOSSES).bind(&drop_schemas).fetch_all(&mut *c).await.map_err(err)?;
        if !losses.is_empty() {
            return Err(format!(
                "Replace would lose things this backup does not contain:\n  {}\nRestore into a new database instead. Nothing was changed.",
                losses.join("\n  ")
            ));
        }
        // Another session holding these tables would otherwise make the drop wait forever.
        exec(c, "SET LOCAL lock_timeout = '10s'").await.map_err(err)?;
    }
    for s in &drop_schemas {
        // The schema's owner, grants and comment are not in the dump; put them back after the drop.
        let props: Vec<String> = sqlx::query_scalar(
            "SELECT format('ALTER SCHEMA %I OWNER TO %I', n.nspname, pg_get_userbyid(n.nspowner)) FROM pg_namespace n WHERE n.nspname = $1
             UNION ALL
             SELECT format('GRANT %s ON SCHEMA %I TO %s', a.privilege_type, n.nspname,
                           CASE a.grantee WHEN 0 THEN 'PUBLIC' ELSE quote_ident(pg_get_userbyid(a.grantee)) END)
             FROM pg_namespace n, aclexplode(n.nspacl) a WHERE n.nspname = $1 AND a.grantee <> n.nspowner
             UNION ALL
             SELECT format('COMMENT ON SCHEMA %I IS %L', n.nspname, d.description)
             FROM pg_namespace n JOIN pg_description d ON d.objoid = n.oid AND d.classoid = 'pg_namespace'::regclass WHERE n.nspname = $1",
        )
        .bind(s)
        .fetch_all(&mut *c)
        .await
        .map_err(err)?;
        let q = quote_ident(s);
        exec(c, &format!("DROP SCHEMA IF EXISTS {q} CASCADE")).await.map_err(|e| match e.as_database_error().and_then(|d| d.code()) {
            Some(code) if code == "55P03" => format!("schema {s} is in use by another session (it holds a lock); close it and try again"),
            _ => e.to_string(),
        })?;
        exec(c, &format!("CREATE SCHEMA {q}")).await.map_err(err)?;
        for p in props {
            // Best effort: changing the owner needs membership in the owning role.
            sqlx::query("SAVEPOINT dbcraft_prop").execute(&mut *c).await.map_err(err)?;
            if exec(c, &p).await.is_err() {
                skipped.schema_props += 1;
                exec(c, "ROLLBACK TO SAVEPOINT dbcraft_prop").await.map_err(err)?;
            }
            exec(c, "RELEASE dbcraft_prop").await.map_err(err)?;
        }
    }
    if !drop_schemas.is_empty() {
        exec(c, "SET LOCAL lock_timeout = 0").await.map_err(err)?;
    }
    while let Some(stmt) = split.next()? {
        job.check()?;
        job.progress(split.bytes, size, format!("line {}", stmt.line));
        if is_transaction_control(&stmt.sql) {
            skipped.transaction += 1;
            continue;
        }
        if is_ownership(&stmt.sql) {
            skipped.ownership += 1;
            continue;
        }
        if !stmt.copy {
            exec(c, &stmt.sql).await.map_err(|e| failed(&stmt, e))?;
            continue;
        }
        copy_in(c, &stmt, &mut split, size, job).await?;
    }
    job.check()?;
    sqlx::query("COMMIT").execute(&mut *c).await.map_err(err)?;
    job.progress(size, size, "done");
    Ok(skipped.into_summary(split.meta_skipped))
}

/// Feed one COPY block's rows to the server in 1 MiB pieces.
async fn copy_in(c: &mut PgConnection, stmt: &Stmt, split: &mut Splitter<BufReader<std::fs::File>>, size: u64, job: &Job) -> Result<()> {
    let mut copy = c.copy_in_raw(&stmt.sql).await.map_err(|e| failed(stmt, e))?;
    let mut buf = Vec::with_capacity(1 << 20);
    loop {
        let line = match split.copy_line().and_then(|l| job.check().map(|_| l)) {
            Ok(l) => l,
            Err(e) => {
                let _ = copy.abort(e.clone()).await;
                return Err(e);
            }
        };
        let last = line.is_none();
        if let Some(l) = line {
            buf.extend_from_slice(l.as_bytes());
        }
        if (last && !buf.is_empty()) || buf.len() >= 1 << 20 {
            job.progress(split.bytes, size, format!("line {}", stmt.line));
            copy.send(std::mem::take(&mut buf)).await.map_err(|e| failed(stmt, e))?;
        }
        if last {
            copy.finish().await.map_err(|e| failed(stmt, e))?;
            return Ok(());
        }
    }
}

pub async fn mysql(opts: &MySqlConnectOptions, file: &Path, mode: &Mode, job: &Job) -> Result<Summary> {
    let header = check_header(file, "mysql", mode)?;
    match mode {
        Mode::Replace => Err("replace is not available for MySQL: it cannot roll back a failed restore, so the original \
                              would be lost. Restore into a new database instead."
            .into()),
        Mode::Into => run_mysql(opts, file, false, job).await,
        Mode::New { name } => {
            let name = name.trim();
            if name.is_empty() {
                return Err("enter a name for the new database".into());
            }
            if let Some(h) = header.as_ref().filter(|h| h.schemas.len() > 1) {
                return Err(format!(
                    "this backup holds {} databases ({}); restore it into the server with \"Into\" instead",
                    h.schemas.len(),
                    h.schemas.join(", ")
                ));
            }
            let q = super::mysql::quote_ident(name);
            let mut admin = super::mysql_connect(opts, job).await?;
            let created = sqlx::Executor::execute(&mut admin, AssertSqlSafe(format!("CREATE DATABASE {q}"))).await.map_err(err);
            super::mysql_close(admin, job).await;
            created?;
            let r = run_mysql(&opts.clone().database(name), file, true, job).await;
            if let Err(e) = r {
                // Nothing half-restored is left behind. A fresh connection: the server may close
                // an idle one during a long restore.
                let dropped = match super::mysql_connect(opts, job).await {
                    Ok(mut c) => {
                        let ok = sqlx::Executor::execute(&mut c, AssertSqlSafe(format!("DROP DATABASE IF EXISTS {q}"))).await.is_ok();
                        super::mysql_close(c, job).await;
                        ok
                    }
                    Err(_) => false,
                };
                return Err(if dropped { e } else { format!("{e}\nThe half-restored database {q} could not be dropped; drop it by hand.") });
            }
            r
        }
    }
}

/// `retarget`: the connection's database is the new one, so the script's own
/// `CREATE DATABASE` / `USE` lines are skipped.
async fn run_mysql(opts: &MySqlConnectOptions, file: &Path, retarget: bool, job: &Job) -> Result<Summary> {
    let mut c = super::mysql_connect(opts, job).await?;
    let r = run_mysql_on(&mut c, file, retarget, job).await;
    super::mysql_close(c, job).await;
    job.outcome(r)
}

async fn run_mysql_on(c: &mut MySqlConnection, file: &Path, retarget: bool, job: &Job) -> Result<Summary> {
    let f = std::fs::File::open(file).map_err(|e| e.to_string())?;
    let size = f.metadata().map_err(|e| e.to_string())?.len();
    let mut split = Splitter::mysql(BufReader::with_capacity(1 << 20, f));
    let mut skipped = Skipped::default();
    // `old`. prefix of the database a skipped USE named; views (mysqldump keeps `db`.`t`) drop it.
    // shortcut: a file without USE keeps its qualified views, upgrade if single-database mysqldump files matter.
    let mut old: Option<String> = None;
    while let Some(stmt) = split.next()? {
        job.check()?;
        job.progress(split.bytes, size, format!("line {}", stmt.line));
        if stmt.copy {
            return Err(failed(&stmt, "COPY is Postgres-only; this file is not a MySQL backup"));
        }
        let upper = stmt.sql.to_ascii_uppercase();
        let mut words = upper.split_whitespace();
        let first = words.next().unwrap_or("");
        let second = words.next().unwrap_or("");
        if retarget && first == "USE" {
            let db = stmt.sql[3..].trim();
            let db = db.strip_prefix('`').and_then(|d| d.strip_suffix('`')).map_or(db.to_owned(), |d| d.replace("``", "`"));
            old = Some(format!("{}.", super::mysql::quote_ident(&db)));
            continue;
        }
        if retarget && first == "CREATE" && matches!(second, "DATABASE" | "SCHEMA") {
            continue;
        }
        // Only views, triggers and routines carry DEFINER; a table's text may just mention it.
        let mut sql = match super::mysql::strip_definer(&stmt.sql) {
            Some(s) if (first == "CREATE" && second != "TABLE") || first.starts_with("/*!") => {
                skipped.definers += 1;
                s
            }
            _ => stmt.sql.clone(),
        };
        if let Some(old) = old.as_deref().filter(|_| upper.contains(" VIEW ")) {
            sql = sql.replace(old, "");
        }
        sqlx::Executor::execute(&mut *c, AssertSqlSafe(sql)).await.map_err(|e| failed(&stmt, e))?;
    }
    job.progress(size, size, "done");
    Ok(skipped.into_summary(split.meta_skipped))
}

/// `target` is the connection's file (Into, Replace) or the chosen new file (New).
pub async fn sqlite(target: &Path, file: &Path, mode: &Mode, job: &Job) -> Result<Summary> {
    check_header(file, "sqlite", mode)?;
    if let Mode::Into = mode {
        let mut c = SqliteConnectOptions::new().filename(target).connect().await.map_err(err)?;
        let r = run_sqlite_on(&mut c, file, job).await;
        let _ = c.close().await;
        return r;
    }
    // Build the database in a side file and move it into place only once it is complete.
    let tmp = PathBuf::from(format!("{}.dbcraft-restore", target.display()));
    let _ = std::fs::remove_file(&tmp);
    let r = async {
        let mut c = SqliteConnectOptions::new().filename(&tmp).create_if_missing(true).connect().await.map_err(err)?;
        let r = run_sqlite_on(&mut c, file, job).await;
        let _ = c.close().await;
        let summary = r?;
        replace_file(&tmp, target)?;
        Ok(summary)
    }
    .await;
    let _ = std::fs::remove_file(&tmp);
    r
}

fn replace_file(from: &Path, to: &Path) -> Result<()> {
    let side = |ext: &str| PathBuf::from(format!("{}{ext}", to.display()));
    // A leftover WAL would be replayed into the new file and corrupt it.
    if std::fs::metadata(side("-wal")).is_ok_and(|m| m.len() > 0) {
        return Err(format!("{} is still open in another program (it has a -wal file); close it and try again", to.display()));
    }
    let _ = std::fs::remove_file(side("-wal"));
    let _ = std::fs::remove_file(side("-shm"));
    std::fs::rename(from, to).map_err(|e| e.to_string())
}

async fn run_sqlite_on(c: &mut SqliteConnection, file: &Path, job: &Job) -> Result<Summary> {
    let (mut split, size) = open(file, true)?;
    let mut skipped = Skipped::default();
    sqlx::query("BEGIN").execute(&mut *c).await.map_err(err)?;
    // Rows may arrive before the rows they reference; keys are checked at COMMIT instead.
    sqlx::query("PRAGMA defer_foreign_keys = ON").execute(&mut *c).await.map_err(err)?;
    while let Some(stmt) = split.next()? {
        job.check()?;
        job.progress(split.bytes, size, format!("line {}", stmt.line));
        if is_transaction_control(&stmt.sql) {
            skipped.transaction += 1;
            continue;
        }
        if stmt.copy {
            return Err(failed(&stmt, "COPY is Postgres-only; this file is not a SQLite backup"));
        }
        sqlx::Executor::execute(&mut *c, AssertSqlSafe(stmt.sql.as_str())).await.map_err(|e| failed(&stmt, e))?;
    }
    job.check()?;
    sqlx::query("COMMIT").execute(&mut *c).await.map_err(|e| format!("COMMIT: {e}"))?;
    job.progress(size, size, "done");
    Ok(skipped.into_summary(split.meta_skipped))
}
