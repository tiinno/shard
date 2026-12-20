use std::time::Duration;

use std::sync::Arc;

use async_trait::async_trait;
use sqlx::Connection;
use sqlx::postgres::{PgConnectOptions, PgConnection, PgPool, PgPoolOptions};

use super::native::{self, ServerCancel};
use super::{ColumnInfo, Cursor, Driver, Result, Session};

pub struct Postgres {
    pool: PgPool,
    /// Already carries `application_name`, so session connections are labelled too.
    opts: PgConnectOptions,
    spare: native::Spare<PgConnection>,
}

impl Postgres {
    pub async fn connect(opts: PgConnectOptions) -> Result<Self> {
        let pool = PgPoolOptions::new()
            .max_connections(5)
            .acquire_timeout(Duration::from_secs(10))
            .connect_with(opts.clone())
            .await
            .map_err(|e| e.to_string())?;
        Ok(Self { pool, spare: native::Spare::new(opts.clone()), opts })
    }
}

fn err(e: sqlx::Error) -> String {
    e.to_string()
}

#[async_trait]
impl Driver for Postgres {
    async fn schemas(&self) -> Result<Vec<String>> {
        sqlx::query_scalar(
            "SELECT nspname::text FROM pg_namespace
             WHERE nspname NOT LIKE 'pg\\_%' AND nspname <> 'information_schema'
             ORDER BY 1",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(err)
    }

    async fn tables(&self, schema: &str) -> Result<Vec<String>> {
        sqlx::query_scalar(
            "SELECT c.relname::text FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = $1 AND c.relkind IN ('r','p','v','m','f') AND NOT c.relispartition
             ORDER BY 1",
        )
        .bind(schema)
        .fetch_all(&self.pool)
        .await
        .map_err(err)
    }

    async fn columns(&self, schema: &str, table: &str) -> Result<Vec<ColumnInfo>> {
        let rows: Vec<(String, String, bool, bool)> = sqlx::query_as(
            "SELECT a.attname::text, format_type(a.atttypid, a.atttypmod), NOT a.attnotnull,
                    COALESCE(a.attnum = ANY(i.indkey::int2[]), false)
             FROM pg_attribute a
             JOIN pg_class c ON c.oid = a.attrelid
             JOIN pg_namespace n ON n.oid = c.relnamespace
             LEFT JOIN pg_index i ON i.indrelid = c.oid AND i.indisprimary
             WHERE n.nspname = $1 AND c.relname = $2 AND a.attnum > 0 AND NOT a.attisdropped
             ORDER BY a.attnum",
        )
        .bind(schema)
        .bind(table)
        .fetch_all(&self.pool)
        .await
        .map_err(err)?;
        Ok(rows
            .into_iter()
            .map(|(name, data_type, nullable, primary_key)| ColumnInfo { name, data_type, nullable, primary_key })
            .collect())
    }

    async fn query(&self, sql: &str) -> Result<Box<dyn Cursor>> {
        let mut conn = self.pool.acquire().await.map_err(err)?;
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *conn).await.map_err(err)?;
        Ok(Box::new(native::spawn::<sqlx::Postgres, _>(
            conn,
            sql.to_owned(),
            |r| r.rows_affected(),
            ServerCancel::Postgres(self.opts.clone(), pid),
            None,
        )))
    }

    async fn stream(&self, sql: &str) -> Result<Box<dyn Cursor>> {
        let mut conn = Box::new(self.spare.take().await?);
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *conn).await.map_err(err)?;
        let cancel = ServerCancel::Postgres(self.opts.clone(), pid);
        Ok(Box::new(native::spawn::<sqlx::Postgres, _>(conn, sql.to_owned(), |r| r.rows_affected(), cancel, None)))
    }

    async fn session(&self) -> Result<Arc<dyn Session>> {
        let mut conn = PgConnection::connect_with(&self.opts).await.map_err(err)?;
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut conn).await.map_err(err)?;
        let cancel = ServerCancel::Postgres(self.opts.clone(), pid);
        Ok(Arc::new(native::NativeSession::<sqlx::Postgres>::begin(conn, |r| r.rows_affected(), cancel, true).await?))
    }

    async fn close(&self) {
        self.spare.close();
        self.pool.close().await;
    }
}
