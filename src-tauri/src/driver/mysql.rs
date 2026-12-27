//! MySQL and MariaDB (same wire protocol). A "schema" here is a MySQL database.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use sqlx::Connection;
use sqlx::mysql::{MySqlConnectOptions, MySqlConnection, MySqlPool, MySqlPoolOptions};

use super::native::{self, ServerCancel};
use super::{ColumnInfo, Cursor, Driver, Result, Session};

pub struct MySql {
    pool: MySqlPool,
    opts: MySqlConnectOptions,
    spare: native::Spare<MySqlConnection>,
    /// Without the NO_BACKSLASH_ESCAPES sql_mode a backslash escapes in string literals.
    backslash_escapes: bool,
}

const SYSTEM_SCHEMAS: &str = "('mysql','information_schema','performance_schema','sys')";

/// Leave the session as the server configures it, like the mysql CLI does: sqlx would
/// otherwise force time_zone '+00:00' (TIMESTAMPs shown in UTC) and add PIPES_AS_CONCAT.
pub fn options(opts: MySqlConnectOptions) -> MySqlConnectOptions {
    opts.timezone(None).pipes_as_concat(false).no_engine_substitution(false)
}

impl MySql {
    pub async fn connect(opts: MySqlConnectOptions) -> Result<Self> {
        let opts = options(opts);
        let pool = MySqlPoolOptions::new()
            .max_connections(5)
            .acquire_timeout(Duration::from_secs(10))
            .connect_with(opts.clone())
            .await
            .map_err(err)?;
        let mode: String = sqlx::query_scalar("SELECT CAST(@@sql_mode AS CHAR)").fetch_one(&pool).await.map_err(err)?;
        Ok(Self { pool, spare: native::Spare::new(opts.clone()), opts, backslash_escapes: !mode.contains("NO_BACKSLASH_ESCAPES") })
    }
}

fn err(e: sqlx::Error) -> String {
    e.to_string()
}

async fn connection_id(conn: &mut MySqlConnection) -> Result<u64> {
    sqlx::query_scalar("SELECT CONNECTION_ID()").fetch_one(conn).await.map_err(err)
}

#[async_trait]
impl Driver for MySql {
    async fn schemas(&self) -> Result<Vec<String>> {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(schema_name AS CHAR) FROM information_schema.schemata
             WHERE schema_name NOT IN {SYSTEM_SCHEMAS} ORDER BY 1"
        )))
        .fetch_all(&self.pool)
        .await
        .map_err(err)
    }

    async fn tables(&self, schema: &str) -> Result<Vec<String>> {
        sqlx::query_scalar("SELECT CAST(table_name AS CHAR) FROM information_schema.tables WHERE table_schema = ? ORDER BY 1")
            .bind(schema)
            .fetch_all(&self.pool)
            .await
            .map_err(err)
    }

    async fn columns(&self, schema: &str, table: &str) -> Result<Vec<ColumnInfo>> {
        let rows: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT CAST(column_name AS CHAR), CAST(column_type AS CHAR), CAST(is_nullable AS CHAR), CAST(column_key AS CHAR)
             FROM information_schema.columns WHERE table_schema = ? AND table_name = ? ORDER BY ordinal_position",
        )
        .bind(schema)
        .bind(table)
        .fetch_all(&self.pool)
        .await
        .map_err(err)?;
        Ok(rows
            .into_iter()
            .map(|(name, data_type, nullable, key)| ColumnInfo { name, data_type, nullable: nullable == "YES", primary_key: key == "PRI" })
            .collect())
    }

    async fn query(&self, sql: &str) -> Result<Box<dyn Cursor>> {
        let mut conn = self.pool.acquire().await.map_err(err)?;
        let id = connection_id(&mut conn).await?;
        Ok(Box::new(native::spawn::<sqlx::MySql, _>(
            conn,
            sql.to_owned(),
            |r| r.rows_affected(),
            ServerCancel::MySql(self.opts.clone(), id),
            None,
        )))
    }

    async fn stream(&self, sql: &str) -> Result<Box<dyn Cursor>> {
        let mut conn = Box::new(self.spare.take().await?);
        let id = connection_id(&mut conn).await?;
        let cancel = ServerCancel::MySql(self.opts.clone(), id);
        Ok(Box::new(native::spawn::<sqlx::MySql, _>(conn, sql.to_owned(), |r| r.rows_affected(), cancel, None)))
    }

    async fn session(&self) -> Result<Arc<dyn Session>> {
        let mut conn = MySqlConnection::connect_with(&self.opts).await.map_err(err)?;
        let id = connection_id(&mut conn).await?;
        let cancel = ServerCancel::MySql(self.opts.clone(), id);
        // A failed or killed statement is rolled back on its own and the transaction goes on,
        // so no savepoints are needed.
        Ok(Arc::new(native::NativeSession::<sqlx::MySql>::begin(conn, |r| r.rows_affected(), cancel, false).await?))
    }

    async fn close(&self) {
        self.spare.close();
        self.pool.close().await;
    }

    fn quote_ident(&self, ident: &str) -> String {
        format!("`{}`", ident.replace('`', "``"))
    }

    fn quote_literal(&self, value: Option<&str>) -> String {
        match value {
            None => "NULL".into(),
            Some(v) if self.backslash_escapes => format!("'{}'", v.replace('\\', "\\\\").replace('\'', "''")),
            Some(v) => format!("'{}'", v.replace('\'', "''")),
        }
    }
}
