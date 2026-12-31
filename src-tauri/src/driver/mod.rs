//! The driver layer. Everything here speaks owned, serializable values so that a
//! future out-of-process driver (a JDBC sidecar speaking JSON-RPC over stdio for
//! Oracle/DB2/...) can implement the same traits: `query` maps to an
//! "open statement" call returning a statement id, `Cursor::fetch` to "fetch(id, n)",
//! `Cancel::cancel` to "cancel(id)" and dropping the cursor to "close(id)".

use std::sync::Arc;

use async_trait::async_trait;
use serde::Serialize;

pub mod mysql;
pub mod native;
pub mod postgres;
pub mod sqlite;

pub type Result<T> = std::result::Result<T, String>;

/// The text shown for a database error. sqlx ends a Postgres error with "at line N", a line of
/// PostgreSQL's own source code that reads like a line of the user's SQL, so leave it out.
pub fn err(e: sqlx::Error) -> String {
    match e.as_database_error().and_then(|d| d.try_downcast_ref::<sqlx::postgres::PgDatabaseError>()) {
        Some(pg) => format!("error returned from database: {}", pg.message()),
        None => e.to_string(),
    }
}

/// One result row; every value is rendered as text (`None` = SQL NULL).
pub type Row = Vec<Option<String>>;

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Column {
    pub name: String,
    pub type_name: String,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct ColumnInfo {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub primary_key: bool,
}

/// Rows of one result set; a script's result sets come in separate pages.
#[derive(Serialize, Clone, Debug, Default)]
pub struct Page {
    /// Which result set this is, numbered by statement; `None` while no statement returned one.
    /// A later page may repeat a number to fill in the header of an empty result.
    pub set: Option<usize>,
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
    /// Keep fetching: the script only goes on, and on Postgres is only committed, while pages
    /// are fetched. Otherwise the rest are rows of the last result, to be read on demand.
    pub more: bool,
    /// This result set has rows that were left out (see `native::SCRIPT_ROWS`).
    pub truncated: bool,
    /// No more rows will come from this cursor.
    pub done: bool,
    /// Sum of rows affected by statements without a result set; only final once `done`.
    pub rows_affected: u64,
}

#[async_trait]
pub trait Driver: Send + Sync {
    async fn schemas(&self) -> Result<Vec<String>>;
    async fn tables(&self, schema: &str) -> Result<Vec<String>>;
    async fn columns(&self, schema: &str, table: &str) -> Result<Vec<ColumnInfo>>;
    /// Start running `sql` (one or more statements). Rows are pulled lazily
    /// through the returned cursor so large results never load all at once.
    async fn query(&self, sql: &str) -> Result<Box<dyn Cursor>>;
    /// Like `query`, for results the UI reads page by page: on a connection of its own, so a
    /// result left half-read never holds a pooled connection the schema tree and tables need.
    async fn stream(&self, sql: &str) -> Result<Box<dyn Cursor>> {
        self.query(sql).await
    }
    /// Open a transaction on a connection of its own (outside the pool).
    async fn session(&self) -> Result<Arc<dyn Session>>;
    async fn close(&self);

    fn quote_ident(&self, ident: &str) -> String {
        format!("\"{}\"", ident.replace('"', "\"\""))
    }

    fn quote_literal(&self, value: Option<&str>) -> String {
        match value {
            None => "NULL".into(),
            Some(v) => format!("'{}'", v.replace('\'', "''")),
        }
    }

    /// Pages are ordered by `order_by` (the primary key) so they stay stable across edits.
    fn select_page_sql(&self, schema: &str, table: &str, order_by: &[String], limit: u64, offset: u64) -> String {
        let order = if order_by.is_empty() {
            String::new()
        } else {
            let cols: Vec<_> = order_by.iter().map(|c| self.quote_ident(c)).collect();
            format!(" ORDER BY {}", cols.join(", "))
        };
        format!(
            "SELECT * FROM {}.{}{order} LIMIT {limit} OFFSET {offset}",
            self.quote_ident(schema),
            self.quote_ident(table)
        )
    }
}

#[async_trait]
pub trait Cursor: Send {
    /// Return up to `max` further rows. Once `done` is true later calls return empty pages.
    async fn fetch(&mut self, max: usize) -> Result<Page>;
    /// A handle that can stop the running statement while `fetch` is awaiting.
    fn canceller(&self) -> Arc<dyn Cancel>;
}

/// A manual-commit transaction. Statements run one at a time on the same connection.
#[async_trait]
pub trait Session: Send + Sync {
    async fn query(&self, sql: &str) -> Result<Box<dyn Cursor>>;
    /// Commit and start the next transaction. Refuses when the transaction was interrupted.
    async fn commit(&self) -> Result<()>;
    /// Roll back and start the next transaction.
    async fn rollback(&self) -> Result<()>;
    /// Roll back; the connection closes when the session is dropped.
    async fn close(&self);
}

#[async_trait]
pub trait Cancel: Send + Sync {
    async fn cancel(&self) -> Result<()>;
}

/// Run one statement, or a script without results, to completion and return everything
/// (for small results: table pages, DML).
pub async fn run_all(driver: &dyn Driver, sql: &str) -> Result<Page> {
    // With no row limit, fetch only returns once the statement is done.
    driver.query(sql).await?.fetch(usize::MAX).await
}

/// Build the UPDATE for one edited cell. `key` holds every primary-key column with its
/// current value; the table must have a primary key so exactly one row is targeted.
/// Values are inlined as quoted literals so the SQL shown to the user is exactly what runs.
pub fn update_sql(
    driver: &dyn Driver,
    schema: &str,
    table: &str,
    column: &str,
    value: Option<&str>,
    key: &[(String, Option<String>)],
) -> Result<String> {
    if key.is_empty() {
        return Err("table has no primary key; editing is disabled".into());
    }
    // SQLite allows NULL in non-INTEGER primary keys, so `IS NULL` could match many rows.
    if key.iter().any(|(_, v)| v.is_none()) {
        return Err("row has a NULL primary key value; editing it could change several rows".into());
    }
    let cond = key
        .iter()
        .map(|(col, v)| format!("{} = {}", driver.quote_ident(col), driver.quote_literal(v.as_deref())))
        .collect::<Vec<_>>()
        .join(" AND ");
    Ok(format!(
        "UPDATE {}.{} SET {} = {} WHERE {cond}",
        driver.quote_ident(schema),
        driver.quote_ident(table),
        driver.quote_ident(column),
        driver.quote_literal(value)
    ))
}

#[cfg(test)]
mod tests;
