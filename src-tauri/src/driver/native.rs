//! Cursor shared by the native sqlx drivers: one tokio task owns a pooled connection
//! and the row stream, and hands rows over a bounded channel. The channel bound is the
//! backpressure: the task stops reading from the socket until the UI asks for more rows.

use std::ops::DerefMut;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use futures_util::StreamExt;
use sqlx::{AssertSqlSafe, Column as _, ColumnIndex, Database, Decode, Either, Executor, Row as _, SqlSafeStr, Statement, TypeInfo};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

use super::{Cancel, Column, Cursor, Page, Result, Row, Session};
use crate::backup::split::Splitter;

/// Rows kept of each result set in a script, except the last one if it is read on demand.
/// The rest is skipped, so one large result does not hold up the statements after it.
pub const SCRIPT_ROWS: usize = 10_000;

enum Msg {
    /// A result set starts, or (same `set` again) the header of an empty one is now known.
    Columns { set: usize, columns: Vec<Column>, more: bool },
    Row(Row),
    Truncated,
    /// A statement ended and the script has more.
    Next,
    Done(u64),
    Err(String),
}

/// How to stop a statement that is executing on the server.
#[derive(Clone)]
pub enum ServerCancel {
    /// Postgres: `pg_cancel_backend(pid)` over a fresh connection, so cancelling still works
    /// when every pooled connection is busy running the queries to stop.
    Postgres(sqlx::postgres::PgConnectOptions, i32),
    /// MySQL/MariaDB: `KILL QUERY <connection id>` over a fresh connection, for the same reason.
    MySql(sqlx::mysql::MySqlConnectOptions, u64),
    /// shortcut: SQLite has no out-of-band cancel through sqlx, so we only abort the task;
    /// that stops between rows but not inside one long step. Upgrade via sqlite3_interrupt.
    None,
}

impl ServerCancel {
    /// Ask the server to stop the statement; false if it says nothing was stopped.
    pub async fn send(&self) -> Result<bool> {
        use sqlx::{Connection, Executor};
        let fail = |e: sqlx::Error| format!("cancel failed: {e}");
        match self {
            ServerCancel::Postgres(opts, pid) => {
                let mut conn = sqlx::PgConnection::connect_with(opts).await.map_err(fail)?;
                let sent: bool = sqlx::query_scalar("SELECT pg_cancel_backend($1)").bind(pid).fetch_one(&mut conn).await.map_err(fail)?;
                let _ = conn.close().await;
                Ok(sent)
            }
            ServerCancel::MySql(opts, id) => {
                let mut conn = sqlx::MySqlConnection::connect_with(opts).await.map_err(fail)?;
                conn.execute(AssertSqlSafe(format!("KILL QUERY {id}"))).await.map_err(fail)?;
                let _ = conn.close().await;
                Ok(true)
            }
            ServerCancel::None => Ok(false),
        }
    }
}

/// A fresh connection opened in the background while the last one runs, so a query on a
/// remote server does not wait for TCP, TLS and login each time. Never a reused connection:
/// `USE`, `SET` or an open transaction from an earlier run cannot leak into the next.
pub struct Spare<C: sqlx::Connection> {
    opts: C::Options,
    next: std::sync::Mutex<Option<tokio::task::JoinHandle<std::result::Result<C, sqlx::Error>>>>,
}

const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

impl<C: sqlx::Connection + 'static> Spare<C> {
    pub fn new(opts: C::Options) -> Self {
        Self { opts, next: Default::default() }
    }

    async fn connect(opts: C::Options) -> std::result::Result<C, sqlx::Error> {
        tokio::time::timeout(CONNECT_TIMEOUT, C::connect_with(&opts)).await.unwrap_or(Err(sqlx::Error::PoolTimedOut))
    }

    /// The waiting connection if it still answers, else a new one; then start the next spare.
    pub async fn take(&self) -> Result<C> {
        let opts = self.opts.clone();
        let waiting = self.next.lock().unwrap().replace(tokio::spawn(Self::connect(opts)));
        // Still connecting: waiting for it is never slower than starting over.
        if let Some(h) = waiting {
            let fresh = !h.is_finished();
            match h.await {
                Ok(Ok(mut c)) => {
                    // The server may have dropped it while idle.
                    if matches!(tokio::time::timeout(std::time::Duration::from_secs(3), c.ping()).await, Ok(Ok(()))) {
                        return Ok(c);
                    }
                }
                // It failed while we waited: trying again at once would only double the wait.
                // An older failure may be stale (the server is back), so that one is retried.
                Ok(Err(e)) if fresh => return Err(e.to_string()),
                _ => {}
            }
        }
        Self::connect(self.opts.clone()).await.map_err(|e| e.to_string())
    }

    pub fn close(&self) {
        if let Some(h) = self.next.lock().unwrap().take() {
            h.abort();
        }
    }
}

pub struct NativeCursor {
    rx: mpsc::Receiver<Msg>,
    columns: Vec<Column>,
    /// Read from `rx` but belongs to the next page.
    held: Option<Msg>,
    set: Option<usize>,
    more: bool,
    done: bool,
    rows_affected: u64,
    cancel: Arc<NativeCancel>,
}

struct NativeCancel {
    task: AbortHandle,
    server: ServerCancel,
    /// Set when aborting may leave a transaction in an unknown state.
    broken: Option<Arc<AtomicBool>>,
}

/// Extra steps when the statement runs inside a user transaction.
pub struct InTx {
    /// Wrap the statement in a savepoint, so an error or cancel (which aborts the whole
    /// transaction on Postgres) only undoes this statement.
    pub savepoint: bool,
    /// Set when the transaction can no longer be trusted; commit then refuses.
    pub broken: Arc<AtomicBool>,
}

fn to_columns<C: sqlx::Column>(cols: &[C]) -> Vec<Column> {
    cols.iter()
        .map(|c| Column { name: c.name().to_owned(), type_name: c.type_info().name().to_owned() })
        .collect()
}

/// Every value is read as text. This relies on the drivers running un-parameterized SQL:
/// Postgres then uses the simple-query protocol, which returns all values in text format,
/// and SQLite converts any non-blob value to text itself. Undecodable values show their type.
fn decode_row<R: sqlx::Row>(row: &R) -> Row
where
    for<'r> &'r str: Decode<'r, R::Database>,
    usize: ColumnIndex<R>,
{
    (0..row.len())
        .map(|i| match row.try_get_unchecked::<Option<&str>, _>(i) {
            Ok(v) => v.map(str::to_owned),
            Err(_) => Some(format!("<{}>", row.column(i).type_info().name())),
        })
        .collect()
}

/// The statements of `sql`. Only a guide to what the server reports: the script is still sent
/// in one piece, which Postgres runs as one transaction.
fn statements<DB: Database>(sql: &str) -> Vec<String> {
    let mut splitter = match DB::NAME {
        "MySQL" => Splitter::mysql(sql.as_bytes()),
        name => Splitter::new(sql.as_bytes(), name == "SQLite"),
    };
    std::iter::from_fn(|| splitter.next().ok().flatten()).map(|s| s.sql).collect()
}

fn first_word(sql: &str) -> String {
    let sql = sql.trim_start_matches(|c: char| c == '(' || c.is_whitespace());
    sql.chars().take_while(|c| c.is_ascii_alphabetic()).collect::<String>().to_ascii_uppercase()
}

/// Statements that always have a result set, so no rows means an empty one.
fn always_returns(sql: &str) -> bool {
    matches!(first_word(sql).as_str(), "SELECT" | "VALUES" | "TABLE" | "SHOW")
}

fn may_return(sql: &str) -> bool {
    always_returns(sql) || first_word(sql) == "WITH" || sql.to_ascii_uppercase().contains("RETURNING")
}

#[allow(deprecated)] // fetch_many is the only API that interleaves rows with per-statement results
pub fn spawn<DB, C>(
    mut conn: C,
    sql: String,
    rows_affected: fn(&DB::QueryResult) -> u64,
    server: ServerCancel,
    tx_state: Option<InTx>,
) -> NativeCursor
where
    DB: Database,
    C: DerefMut<Target = DB::Connection> + Send + 'static,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    for<'r> &'r str: Decode<'r, DB>,
    usize: ColumnIndex<DB::Row>,
{
    let (tx, rx) = mpsc::channel(512);
    let savepoint = tx_state.as_ref().is_some_and(|t| t.savepoint);
    let broken = tx_state.map(|t| t.broken);
    let mark_broken = {
        let broken = broken.clone();
        move || {
            if let Some(b) = &broken {
                b.store(true, Ordering::SeqCst);
            }
        }
    };
    let task = tokio::spawn(async move {
        if savepoint {
            if let Err(e) = (&mut *conn).execute("SAVEPOINT dbcraft_stmt").await {
                mark_broken();
                let _ = tx.send(Msg::Err(e.to_string())).await;
                return;
            }
        }
        let stmts = statements::<DB>(&sql);
        // Postgres commits a script when all of it has run. Read it to the end, or its changes
        // would wait, and hold their locks, until somebody has scrolled through the last result.
        let to_end = DB::NAME == "PostgreSQL"
            && stmts.split_last().is_some_and(|(_, before)| before.iter().any(|s| !matches!(first_word(s).as_str(), "SET" | "SHOW")));
        // A MySQL procedure reports each of its result sets like a statement, and the splitter
        // cuts up its body, so then results cannot be matched to the statements of the script.
        let procedure = |s: &String| match first_word(s).as_str() {
            "CALL" => true,
            "CREATE" => s.to_ascii_uppercase().contains("BEGIN"),
            _ => false,
        };
        let matched = DB::NAME != "MySQL" || !stmts.iter().any(procedure);
        let mut affected = 0;
        // Statements finished so far, rows of the current one, and those that returned none.
        let mut set = 0;
        let mut seen = 0;
        let mut empty = Vec::new();
        let mut any_set = false;
        let mut failed = None;
        let mut gone = false;
        {
            let mut stream = (&mut *conn).fetch_many(AssertSqlSafe(sql.as_str()));
            while let Some(item) = stream.next().await {
                match item {
                    Err(e) => {
                        failed = Some(e.to_string());
                        break;
                    }
                    Ok(Either::Left(result)) => {
                        let more = to_end || set + 1 < stmts.len();
                        if seen == 0 {
                            let n = rows_affected(&result);
                            affected += n;
                            empty.push(set);
                            if n == 0 && matched && stmts.len() > 1 && stmts.get(set).is_some_and(|s| always_returns(s)) {
                                any_set = true;
                                gone = gone || tx.send(Msg::Columns { set, columns: Vec::new(), more }).await.is_err();
                            }
                        }
                        if more {
                            gone = gone || tx.send(Msg::Next).await.is_err();
                        }
                        set += 1;
                        seen = 0;
                    }
                    Ok(Either::Right(row)) => {
                        let more = to_end || set + 1 < stmts.len();
                        if seen == 0 {
                            any_set = true;
                            gone = gone || tx.send(Msg::Columns { set, columns: to_columns(row.columns()), more }).await.is_err();
                        }
                        gone = gone
                            || if !more || seen < SCRIPT_ROWS {
                                tx.send(Msg::Row(decode_row(&row))).await.is_err()
                            } else if seen == SCRIPT_ROWS {
                                tx.send(Msg::Truncated).await.is_err()
                            } else {
                                tx.is_closed()
                            };
                        seen += 1;
                    }
                }
                // Cursor dropped. Outside a savepoint just stop; inside one, finish the
                // statement (it is being cancelled) so the savepoint can be closed.
                if gone && !savepoint {
                    return;
                }
            }
        }
        if savepoint {
            let undo = if failed.is_some() || gone {
                "ROLLBACK TO SAVEPOINT dbcraft_stmt; RELEASE SAVEPOINT dbcraft_stmt"
            } else {
                "RELEASE SAVEPOINT dbcraft_stmt"
            };
            if let Err(e) = (&mut *conn).execute(undo).await {
                mark_broken();
                failed.get_or_insert(e.to_string());
            }
        }
        if let Some(e) = failed {
            let _ = tx.send(Msg::Err(e)).await;
            return;
        }
        // An empty result still has a header, which only prepare tells.
        let mut headers = Vec::new();
        if stmts.len() <= 1 {
            if !any_set {
                headers.push((0, sql));
            }
        } else if matched && set == stmts.len() {
            headers.extend(empty.into_iter().map(|i| (i, stmts[i].clone())).filter(|(_, s)| may_return(s)));
        }
        if !headers.is_empty() {
            // Failing is harmless (say, the script dropped the table), except inside a transaction,
            // which Postgres would then abort.
            let guarded = !savepoint || (&mut *conn).execute("SAVEPOINT dbcraft_stmt").await.is_ok();
            for (set, sql) in headers {
                if !guarded {
                    break;
                }
                match (&mut *conn).prepare(AssertSqlSafe(sql).into_sql_str()).await {
                    Ok(s) if !s.columns().is_empty() => {
                        let _ = tx.send(Msg::Columns { set, columns: to_columns(s.columns()), more: false }).await;
                    }
                    Err(_) if savepoint => {
                        let _ = (&mut *conn).execute("ROLLBACK TO SAVEPOINT dbcraft_stmt").await;
                    }
                    _ => {}
                }
            }
            if savepoint && (&mut *conn).execute("RELEASE SAVEPOINT dbcraft_stmt").await.is_err() {
                mark_broken();
            }
        }
        let _ = tx.send(Msg::Done(affected)).await;
    });
    NativeCursor {
        rx,
        columns: Vec::new(),
        held: None,
        set: None,
        more: false,
        done: false,
        rows_affected: 0,
        cancel: Arc::new(NativeCancel { task: task.abort_handle(), server, broken }),
    }
}

/// A transaction on its own connection (never a pooled one, so closing the pool never waits
/// on it). It starts with BEGIN; commit and rollback start the next transaction at once.
pub struct NativeSession<DB: Database> {
    conn: Arc<tokio::sync::Mutex<DB::Connection>>,
    rows_affected: fn(&DB::QueryResult) -> u64,
    server: ServerCancel,
    savepoints: bool,
    broken: Arc<AtomicBool>,
}

impl<DB> NativeSession<DB>
where
    DB: Database,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    for<'r> &'r str: Decode<'r, DB>,
    usize: ColumnIndex<DB::Row>,
{
    pub async fn begin(
        mut conn: DB::Connection,
        rows_affected: fn(&DB::QueryResult) -> u64,
        server: ServerCancel,
        savepoints: bool,
    ) -> Result<Self> {
        conn.execute("BEGIN").await.map_err(|e| e.to_string())?;
        Ok(Self { conn: Arc::new(tokio::sync::Mutex::new(conn)), rows_affected, server, savepoints, broken: Default::default() })
    }

    /// Run `sql` (COMMIT or ROLLBACK) and open the next transaction.
    async fn finish(&self, sql: &'static str) -> Result<()> {
        let mut conn = self.conn.lock().await;
        let c = &mut *conn;
        if sql == "COMMIT" {
            // On Postgres COMMIT of an aborted transaction "succeeds" by rolling back; refuse instead.
            if self.broken.load(Ordering::SeqCst) || c.execute("SELECT 1").await.is_err() {
                self.broken.store(true, Ordering::SeqCst);
                return Err("the transaction was interrupted and cannot be committed; roll back".into());
            }
        }
        c.execute(sql).await.map_err(|e| e.to_string())?;
        self.broken.store(false, Ordering::SeqCst);
        c.execute("BEGIN").await.map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[async_trait]
impl<DB> Session for NativeSession<DB>
where
    DB: Database,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    for<'r> &'r str: Decode<'r, DB>,
    usize: ColumnIndex<DB::Row>,
{
    async fn query(&self, sql: &str) -> Result<Box<dyn Cursor>> {
        // Waits for the previous statement of this session to finish (or be cancelled).
        let conn = self.conn.clone().lock_owned().await;
        let tx_state = InTx { savepoint: self.savepoints, broken: self.broken.clone() };
        Ok(Box::new(spawn::<DB, _>(conn, sql.to_owned(), self.rows_affected, self.server.clone(), Some(tx_state))))
    }

    async fn commit(&self) -> Result<()> {
        self.finish("COMMIT").await
    }

    async fn rollback(&self) -> Result<()> {
        self.finish("ROLLBACK").await
    }

    async fn close(&self) {
        // Closing the connection discards the transaction; ROLLBACK first is only politeness.
        // If a statement still holds the connection, dropping it later closes the socket.
        if let Ok(mut c) = tokio::time::timeout(std::time::Duration::from_secs(2), self.conn.lock()).await {
            let _ = c.execute("ROLLBACK").await;
        }
    }
}

#[async_trait]
impl Cursor for NativeCursor {
    async fn fetch(&mut self, max: usize) -> Result<Page> {
        let mut rows = Vec::new();
        let mut truncated = false;
        // This page already holds something of `self.set`.
        let mut started = false;
        while rows.len() < max && !self.done {
            let msg = match self.held.take() {
                Some(m) => Some(m),
                None => self.rx.recv().await,
            };
            match msg {
                Some(m @ Msg::Columns { .. }) if started => {
                    self.held = Some(m);
                    self.more = true;
                    break;
                }
                Some(Msg::Columns { set, columns, more }) => {
                    (self.set, self.columns, self.more) = (Some(set), columns, more);
                    started = true;
                }
                Some(Msg::Row(r)) => {
                    rows.push(r);
                    started = true;
                }
                Some(Msg::Truncated) => {
                    truncated = true;
                    started = true;
                }
                // Hand this result over now: the next statement may run long, or fail.
                Some(Msg::Next) if started => break,
                Some(Msg::Next) => {}
                Some(Msg::Done(n)) => {
                    self.done = true;
                    self.rows_affected = n;
                }
                Some(Msg::Err(e)) => {
                    self.done = true;
                    return Err(e);
                }
                None => {
                    self.done = true;
                    return Err("query cancelled".into());
                }
            }
        }
        Ok(Page {
            set: self.set,
            columns: self.columns.clone(),
            rows,
            more: self.more && !self.done,
            truncated,
            done: self.done,
            rows_affected: self.rows_affected,
        })
    }

    fn canceller(&self) -> Arc<dyn Cancel> {
        self.cancel.clone()
    }
}

#[async_trait]
impl Cancel for NativeCancel {
    async fn cancel(&self) -> Result<()> {
        // Once the task has finished, the connection (and its pid) may serve someone else.
        if self.task.is_finished() {
            return Ok(());
        }
        match &self.server {
            // The statement then fails ("canceling statement due to user request" on Postgres,
            // "Query execution was interrupted" on MySQL) and the task ends cleanly, leaving the
            // connection and any open transaction usable.
            server @ (ServerCancel::Postgres(..) | ServerCancel::MySql(..)) => {
                if !server.send().await? && !self.task.is_finished() {
                    return Err("cancel failed: server did not accept the request".into());
                }
            }
            ServerCancel::None => {
                self.task.abort();
                if let Some(b) = &self.broken {
                    b.store(true, Ordering::SeqCst);
                }
            }
        }
        Ok(())
    }
}
