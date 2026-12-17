//! Backup (dump to a .sql file) and restore (run a .sql file), without pg_dump or sqlite3.
//! Postgres dumps use `COPY ... FROM stdin` blocks like pg_dump's plain format, so psql can
//! read them too; restore also accepts pg_dump plain files and sqlite3 `.dump` output.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use sqlx::Connection;
use sqlx::mysql::{MySqlConnectOptions, MySqlConnection};
use sqlx::postgres::{PgConnectOptions, PgConnection};

use serde::{Deserialize, Serialize};

use crate::driver::Result;
use crate::driver::native::ServerCancel;

pub mod mysql;
pub mod pg;
pub mod restore;
pub mod split;
pub mod sqlite;

#[derive(Deserialize, Serialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Content {
    All,
    SchemaOnly,
    DataOnly,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Selection {
    pub schemas: Vec<String>,
    /// `None` = every table and view of `schemas`; otherwise only these (schema, name) pairs.
    pub tables: Option<Vec<(String, String)>>,
    pub content: Content,
}

impl Selection {
    fn wants(&self, schema: &str, name: &str) -> bool {
        match &self.tables {
            None => self.schemas.iter().any(|s| s == schema),
            Some(t) => t.iter().any(|(s, n)| s == schema && n == name),
        }
    }
}

/// First line of every dump; restore reads it to know whether "replace" is safe.
/// Kept as "db-craft-dump" from before the rename so older backups still restore.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Header {
    pub dialect: String,
    pub schemas: Vec<String>,
    /// Every table and view of `schemas` is in the dump (no table picking).
    pub whole: bool,
    pub content: Content,
}

const HEADER_PREFIX: &str = "-- db-craft-dump: ";

impl Header {
    fn line(&self) -> String {
        format!("{HEADER_PREFIX}{}\n", serde_json::to_string(self).unwrap())
    }

    pub fn parse(first_line: &str) -> Option<Self> {
        serde_json::from_str(first_line.trim_end().strip_prefix(HEADER_PREFIX)?).ok()
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
    pub label: String,
}

/// A running backup or restore: progress goes out through `report`, `cancel` stops it.
pub struct Job {
    pub cancelled: AtomicBool,
    report: Box<dyn Fn(Progress) + Send + Sync>,
    last: AtomicU64,
    /// The server connection doing the work, so cancel can interrupt a running statement.
    server: Mutex<Option<ServerCancel>>,
}

impl Job {
    pub fn new(report: impl Fn(Progress) + Send + Sync + 'static) -> Self {
        Self { cancelled: AtomicBool::new(false), report: Box::new(report), last: AtomicU64::new(u64::MAX), server: Mutex::new(None) }
    }

    /// Stop at the next check, and interrupt a running statement (a lock wait, a long COPY,
    /// CREATE INDEX or SELECT) on the server.
    pub async fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
        let server = self.server.lock().unwrap().clone();
        if let Some(s) = server {
            let _ = s.send().await;
        }
    }

    /// An error caused by cancel reads "cancelled", whatever the server said.
    pub fn outcome<T>(&self, r: Result<T>) -> Result<T> {
        r.map_err(|e| if self.cancelled.load(Ordering::Relaxed) { "cancelled".into() } else { e })
    }

    pub fn check(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Relaxed) { Err("cancelled".into()) } else { Ok(()) }
    }

    /// Reports at most about 200 steps, so a restore of a million INSERTs does not flood the UI.
    pub fn progress(&self, done: u64, total: u64, label: impl Into<String>) {
        let last = self.last.load(Ordering::Relaxed);
        if last != u64::MAX && done != total && done.saturating_sub(last) < (total / 200).max(1) {
            return;
        }
        self.last.store(done, Ordering::Relaxed);
        (self.report)(Progress { done, total, label: label.into() });
    }
}

#[derive(Serialize, Debug, Default)]
pub struct Summary {
    pub warnings: Vec<String>,
    pub bytes: u64,
}

/// A connection of the job's own, with server-side timeouts off (managed Postgres often
/// sets them per role, and they would kill a long COPY), registered for cancel.
pub async fn pg_connect(opts: &PgConnectOptions, job: &Job) -> Result<PgConnection> {
    let mut c = PgConnection::connect_with(opts).await.map_err(|e| e.to_string())?;
    let pid: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM (SELECT set_config('statement_timeout', '0', false),
                set_config('idle_in_transaction_session_timeout', '0', false), set_config('lock_timeout', '0', false)) s",
    )
    .fetch_one(&mut c)
    .await
    .map_err(|e| e.to_string())?;
    *job.server.lock().unwrap() = Some(ServerCancel::Postgres(opts.clone(), pid));
    Ok(c)
}

/// A MySQL connection of the job's own, registered for cancel. The session keeps the server's
/// settings except those a dump depends on: UTC timestamps and utf8mb4.
pub async fn mysql_connect(opts: &MySqlConnectOptions, job: &Job) -> Result<MySqlConnection> {
    let opts = crate::driver::mysql::options(opts.clone());
    let mut c = MySqlConnection::connect_with(&opts).await.map_err(|e| e.to_string())?;
    sqlx::Executor::execute(&mut c, "SET time_zone = '+00:00'").await.map_err(|e| e.to_string())?;
    let id: u64 = sqlx::query_scalar("SELECT CONNECTION_ID()").fetch_one(&mut c).await.map_err(|e| e.to_string())?;
    *job.server.lock().unwrap() = Some(ServerCancel::MySql(opts, id));
    Ok(c)
}

pub async fn mysql_close(c: MySqlConnection, job: &Job) {
    job.server.lock().unwrap().take();
    let _ = c.close().await;
}

/// Close a connection from `pg_connect`; its pid may serve someone else afterwards.
pub async fn pg_close(c: PgConnection, job: &Job) {
    job.server.lock().unwrap().take();
    let _ = c.close().await;
}

pub fn quote_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

fn io(e: std::io::Error) -> String {
    e.to_string()
}

/// Writes to `<path>.part` and renames on success, so a failed or cancelled backup
/// never leaves a truncated file under the chosen name.
pub struct Output {
    tmp: PathBuf,
    path: PathBuf,
    w: std::io::BufWriter<std::fs::File>,
}

impl Output {
    pub fn create(path: &Path) -> Result<Self> {
        let tmp = path.with_extension("sql.part");
        let f = std::fs::File::create(&tmp).map_err(io)?;
        Ok(Self { tmp, path: path.to_owned(), w: std::io::BufWriter::with_capacity(1 << 20, f) })
    }

    pub fn put(&mut self, s: &str) -> Result<()> {
        self.w.write_all(s.as_bytes()).map_err(io)
    }

    pub fn finish(mut self) -> Result<u64> {
        self.w.flush().map_err(io)?;
        std::fs::rename(&self.tmp, &self.path).map_err(io)?;
        Ok(std::fs::metadata(&self.path).map_err(io)?.len())
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        // After a successful finish the .part file is gone and this does nothing.
        let _ = std::fs::remove_file(&self.tmp);
    }
}

/// Order `nodes` so each comes after the nodes it depends on (`(node, depends_on)` edges).
/// A cycle is cut where it is found, keeping the input order there.
pub fn topo<T: PartialEq + Clone>(nodes: &[T], deps: &[(T, T)]) -> Vec<T> {
    fn visit<T: PartialEq + Clone>(i: usize, nodes: &[T], deps: &[(T, T)], seen: &mut [bool], out: &mut Vec<T>) {
        if seen[i] {
            return;
        }
        seen[i] = true;
        for (_, d) in deps.iter().filter(|(a, b)| *a == nodes[i] && *b != nodes[i]) {
            if let Some(j) = nodes.iter().position(|n| n == d) {
                visit(j, nodes, deps, seen, out);
            }
        }
        out.push(nodes[i].clone());
    }
    let mut seen = vec![false; nodes.len()];
    let mut out = Vec::with_capacity(nodes.len());
    for i in 0..nodes.len() {
        visit(i, nodes, deps, &mut seen, &mut out);
    }
    out
}

#[cfg(test)]
mod tests;
