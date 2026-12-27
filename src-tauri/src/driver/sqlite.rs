use std::sync::Arc;

use async_trait::async_trait;
use sqlx::ConnectOptions;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions};

use super::native::{self, ServerCancel};
use super::{ColumnInfo, Cursor, Driver, Result, Session};

pub struct Sqlite {
    pool: SqlitePool,
    opts: SqliteConnectOptions,
}

impl Sqlite {
    /// `max_connections` must be 1 for a private `:memory:` database (each connection
    /// would otherwise get its own empty database).
    pub async fn connect(opts: SqliteConnectOptions, max_connections: u32) -> Result<Self> {
        let pool = SqlitePoolOptions::new()
            .max_connections(max_connections)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(opts.clone())
            .await
            .map_err(|e| e.to_string())?;
        Ok(Self { pool, opts })
    }

    pub async fn open_file(path: &str) -> Result<Self> {
        Self::connect(SqliteConnectOptions::new().filename(path).create_if_missing(false), 4).await
    }
}

fn err(e: sqlx::Error) -> String {
    e.to_string()
}

#[async_trait]
impl Driver for Sqlite {
    async fn schemas(&self) -> Result<Vec<String>> {
        sqlx::query_scalar("SELECT name FROM pragma_database_list ORDER BY seq")
            .fetch_all(&self.pool)
            .await
            .map_err(err)
    }

    async fn tables(&self, schema: &str) -> Result<Vec<String>> {
        let sql = format!(
            "SELECT name FROM {}.sqlite_master
             WHERE type IN ('table','view') AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'
             ORDER BY 1",
            self.quote_ident(schema)
        );
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).fetch_all(&self.pool).await.map_err(err)
    }

    async fn columns(&self, schema: &str, table: &str) -> Result<Vec<ColumnInfo>> {
        let rows: Vec<(String, String, bool, i64)> =
            sqlx::query_as("SELECT name, type, \"notnull\", pk FROM pragma_table_info(?1, ?2) ORDER BY cid")
                .bind(table)
                .bind(schema)
                .fetch_all(&self.pool)
                .await
                .map_err(err)?;
        Ok(rows
            .into_iter()
            .map(|(name, data_type, notnull, pk)| ColumnInfo { name, data_type, nullable: !notnull, primary_key: pk > 0 })
            .collect())
    }

    async fn query(&self, sql: &str) -> Result<Box<dyn Cursor>> {
        let conn = self.pool.acquire().await.map_err(err)?;
        Ok(Box::new(native::spawn::<sqlx::Sqlite, _>(conn, sql.to_owned(), |r| r.rows_affected(), ServerCancel::None, None)))
    }

    /// A private `:memory:` database (pool of 1) has no second connection to the same data.
    async fn stream(&self, sql: &str) -> Result<Box<dyn Cursor>> {
        if self.pool.options().get_max_connections() == 1 {
            return self.query(sql).await;
        }
        let conn = Box::new(self.opts.connect().await.map_err(err)?);
        Ok(Box::new(native::spawn::<sqlx::Sqlite, _>(conn, sql.to_owned(), |r| r.rows_affected(), ServerCancel::None, None)))
    }

    /// A file database only: `:memory:` would give the session its own empty database.
    async fn session(&self) -> Result<Arc<dyn Session>> {
        let conn = self.opts.connect().await.map_err(err)?;
        // SQLite keeps the transaction when a statement fails, so no savepoints are needed.
        Ok(Arc::new(native::NativeSession::<sqlx::Sqlite>::begin(conn, |r| r.rows_affected(), ServerCancel::None, false).await?))
    }

    async fn close(&self) {
        self.pool.close().await;
    }
}
