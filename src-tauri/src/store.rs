//! Saved connections: settings in a JSON file, passwords only in the OS keychain.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sqlx::mysql::MySqlConnectOptions;
use sqlx::postgres::PgConnectOptions;

use crate::driver::{Driver, Result, mysql::MySql, postgres::Postgres, sqlite::Sqlite};

const KEYCHAIN_SERVICE: &str = "dev.dbcraft.app";

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Target {
    /// URL without a password, e.g. postgres://user@host:5432/db?sslmode=prefer
    Postgres { url: String },
    /// MySQL or MariaDB; URL without a password, e.g. mysql://user@host:3306/db
    Mysql { url: String },
    Sqlite { path: String },
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ConnConfig {
    pub id: String,
    pub name: String,
    /// "dev" | "staging" | "prod"; drives the colour tag and write warnings in the UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    // Older files lack this flag and may have a password in the keychain.
    #[serde(default)]
    passwordless: bool,
    #[serde(flatten)]
    pub target: Target,
}

impl ConnConfig {
    fn needs_keychain(&self) -> bool {
        !self.passwordless && !matches!(self.target, Target::Sqlite { .. })
    }
}

pub struct Store {
    path: PathBuf,
}

impl Store {
    pub fn new(dir: &Path) -> Self {
        Self { path: dir.join("connections.json") }
    }

    pub fn list(&self) -> Result<Vec<ConnConfig>> {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Connections saved before `?password=` was handled may still carry one on disk:
    /// move it to the Keychain (unless one is stored already) and rewrite the file.
    pub fn migrate(&self) -> Result<()> {
        let mut all = self.list()?;
        let mut changed = false;
        for c in &mut all {
            let (target, pw) = split_password(c.target.clone(), None)?;
            let (Target::Postgres { url: old }, Target::Postgres { url: new }) = (&c.target, &target) else { continue };
            if old == new {
                continue;
            }
            if let Some(pw) = pw {
                if self.password(&c.id)?.is_none() {
                    keychain(&c.id)?.set_password(&pw).map_err(|e| e.to_string())?;
                }
                c.passwordless = false;
            }
            c.target = target;
            changed = true;
        }
        if changed { self.write(&all) } else { Ok(()) }
    }

    fn write(&self, all: &[ConnConfig]) -> Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let json = serde_json::to_vec_pretty(all).map_err(|e| e.to_string())?;
        // Write aside and rename, so a crash mid-write never leaves a truncated file.
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &self.path).map_err(|e| e.to_string())
    }

    pub fn get(&self, id: &str) -> Result<ConnConfig> {
        self.list()?.into_iter().find(|c| c.id == id).ok_or_else(|| format!("unknown connection {id}"))
    }

    pub fn add(&self, name: String, env: Option<String>, target: Target, password: Option<String>) -> Result<ConnConfig> {
        let (target, password) = split_password(target, password)?;
        let name = name_or_default(&name, &target);
        let id = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
        if let Some(pw) = &password {
            keychain(&id)?.set_password(pw).map_err(|e| e.to_string())?;
        }
        let conn = ConnConfig { id, name, env: env.filter(|e| !e.is_empty()), passwordless: password.is_none(), target };
        let mut all = self.list()?;
        all.push(conn.clone());
        self.write(&all)?;
        Ok(conn)
    }

    /// Same id, so history and the Keychain entry stay attached. No password keeps the stored one.
    pub fn update(&self, id: &str, name: String, env: Option<String>, target: Target, password: Option<String>) -> Result<ConnConfig> {
        let (target, password) = split_password(target, password)?;
        let mut all = self.list()?;
        let conn = all.iter_mut().find(|c| c.id == id).ok_or_else(|| format!("unknown connection {id}"))?;
        if let Some(pw) = &password {
            keychain(id)?.set_password(pw).map_err(|e| e.to_string())?;
            conn.passwordless = false;
        }
        conn.name = name_or_default(&name, &target);
        conn.env = env.filter(|e| !e.is_empty());
        conn.target = target;
        let conn = conn.clone();
        self.write(&all)?;
        Ok(conn)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        let mut all = self.list()?;
        let needs_keychain = all.iter().any(|c| c.id == id && c.needs_keychain());
        all.retain(|c| c.id != id);
        self.write(&all)?;
        if !needs_keychain {
            return Ok(());
        }
        match keychain(id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn password(&self, id: &str) -> Result<Option<String>> {
        if !self.get(id)?.needs_keychain() {
            return Ok(None);
        }
        match keychain(id)?.get_password() {
            Ok(pw) => Ok(Some(pw)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }
}

// Never derive the name from user input that may still hold a password (e.g. a pasted URL).
fn name_or_default(name: &str, target: &Target) -> String {
    match name.trim() {
        "" => default_name(target),
        n => n.to_owned(),
    }
}

/// "user@host/db" for Postgres and MySQL, the file name for SQLite; built from the sanitized target.
pub fn default_name(target: &Target) -> String {
    match target {
        Target::Postgres { url } | Target::Mysql { url } => match url::Url::parse(url) {
            Ok(u) => format!("{}@{}{}", u.username(), u.host_str().unwrap_or("?"), u.path()),
            Err(_) => "server".into(),
        },
        Target::Sqlite { path } => std::path::Path::new(path)
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone()),
    }
}

fn keychain(id: &str) -> Result<keyring::Entry> {
    keyring::Entry::new(KEYCHAIN_SERVICE, id).map_err(|e| e.to_string())
}

/// Move any password embedded in a Postgres or MySQL URL (`user:pass@` or `?password=`) out of it,
/// so it never reaches disk. An explicit `password` wins, then userinfo, then the query.
pub fn split_password(target: Target, password: Option<String>) -> Result<(Target, Option<String>)> {
    let password = password.filter(|p| !p.is_empty());
    let rebuild: fn(String) -> Target = match &target {
        Target::Postgres { .. } => |url| Target::Postgres { url },
        Target::Mysql { .. } => |url| Target::Mysql { url },
        Target::Sqlite { .. } => return Ok((target, password)),
    };
    match target {
        Target::Postgres { url } | Target::Mysql { url } => {
            let mut parsed = url::Url::parse(url.trim()).map_err(|e| format!("invalid URL: {e}"))?;
            let in_userinfo = parsed
                .password()
                .map(|p| percent_encoding::percent_decode_str(p).decode_utf8_lossy().into_owned());
            parsed.set_password(None).map_err(|_| "URL cannot hold credentials".to_string())?;
            let (in_query, rest): (Vec<_>, Vec<_>) =
                parsed.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).partition(|(k, _)| k == "password");
            if !in_query.is_empty() {
                parsed.set_query(None);
                if !rest.is_empty() {
                    parsed.query_pairs_mut().extend_pairs(&rest);
                }
            }
            let in_query = in_query.into_iter().map(|(_, v)| v).find(|v| !v.is_empty());
            Ok((rebuild(parsed.into()), password.or(in_userinfo).or(in_query)))
        }
        t => Ok((t, password)),
    }
}

pub fn pg_options(url: &str, password: Option<String>) -> Result<PgConnectOptions> {
    let mut opts: PgConnectOptions = url.parse().map_err(|e: sqlx::Error| e.to_string())?;
    if let Some(pw) = password {
        opts = opts.password(&pw);
    }
    Ok(opts.application_name("Shard"))
}

pub fn mysql_options(url: &str, password: Option<String>) -> Result<MySqlConnectOptions> {
    let mut opts: MySqlConnectOptions = url.parse().map_err(|e: sqlx::Error| e.to_string())?;
    if let Some(pw) = password {
        opts = opts.password(&pw);
    }
    Ok(opts)
}

pub async fn open(target: &Target, password: Option<String>) -> Result<Arc<dyn Driver>> {
    Ok(match target {
        Target::Postgres { url } => Arc::new(Postgres::connect(pg_options(url, password)?).await?),
        Target::Mysql { url } => Arc::new(MySql::connect(mysql_options(url, password)?).await?),
        Target::Sqlite { path } => Arc::new(Sqlite::open_file(path).await?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_password_from_mysql_url() {
        let (t, pw) = split_password(Target::Mysql { url: "mysql://root:p%40ss@db:3306/shop?ssl-mode=required".into() }, None).unwrap();
        assert!(matches!(t, Target::Mysql { ref url } if url == "mysql://root@db:3306/shop?ssl-mode=required"));
        assert_eq!(pw.as_deref(), Some("p@ss"));
        assert_eq!(default_name(&t), "root@db/shop");
    }

    #[test]
    fn strips_password_from_postgres_url() {
        let (t, pw) = split_password(Target::Postgres { url: "postgres://bob:p%40ss@db:5432/app".into() }, None).unwrap();
        assert!(matches!(t, Target::Postgres { ref url } if url == "postgres://bob@db:5432/app"));
        assert_eq!(pw.as_deref(), Some("p@ss"));

        let (_, pw) = split_password(Target::Postgres { url: "postgres://bob:x@db/app".into() }, Some("typed".into())).unwrap();
        assert_eq!(pw.as_deref(), Some("typed"));
    }

    #[test]
    fn strips_password_query_parameter() {
        let (t, pw) =
            split_password(Target::Postgres { url: "postgres://bob@db/app?sslmode=require&password=s%26cret".into() }, None).unwrap();
        assert!(matches!(t, Target::Postgres { ref url } if url == "postgres://bob@db/app?sslmode=require"));
        assert_eq!(pw.as_deref(), Some("s&cret"));

        let (t, pw) = split_password(Target::Postgres { url: "postgres://bob@db/app?password=q".into() }, None).unwrap();
        assert!(matches!(t, Target::Postgres { ref url } if url == "postgres://bob@db/app"));
        assert_eq!(pw.as_deref(), Some("q"));

        // Userinfo wins over the query; both are removed.
        let (t, pw) = split_password(Target::Postgres { url: "postgres://bob:u@db/app?password=q".into() }, None).unwrap();
        assert!(matches!(t, Target::Postgres { ref url } if url == "postgres://bob@db/app"));
        assert_eq!(pw.as_deref(), Some("u"));

        // URLs without a password are left exactly as they were.
        let (t, _) = split_password(Target::Postgres { url: "postgres://bob@db/app?sslmode=disable".into() }, None).unwrap();
        assert!(matches!(t, Target::Postgres { ref url } if url == "postgres://bob@db/app?sslmode=disable"));
    }

    #[test]
    fn update_keeps_the_id_and_sanitizes() {
        let dir = std::env::temp_dir().join(format!("dbcraft-store-{}", std::process::id()));
        let store = Store::new(&dir);
        let c = ConnConfig { id: "abc".into(), name: "old".into(), env: None, passwordless: true, target: Target::Sqlite { path: "/tmp/a.db".into() } };
        store.write(&[c]).unwrap();

        let u = store.update("abc", " ".into(), Some("prod".into()), Target::Postgres { url: "postgres://bob@db/app?sslmode=require".into() }, None).unwrap();
        assert_eq!((u.id.as_str(), u.name.as_str(), u.env.as_deref()), ("abc", "bob@db/app", Some("prod")));
        let saved = store.list().unwrap();
        assert_eq!(saved.len(), 1);
        assert!(matches!(saved[0].target, Target::Postgres { ref url } if url == "postgres://bob@db/app?sslmode=require"));
        assert!(store.update("nope", "x".into(), None, Target::Sqlite { path: "/x".into() }, None).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn passwordless_connections_never_touch_the_keychain() {
        // A mock that fails every call stands in for a system without a keychain.
        #[derive(Debug)]
        struct NoKeychain;
        impl keyring::credential::CredentialBuilderApi for NoKeychain {
            fn build(&self, _: Option<&str>, _: &str, _: &str) -> keyring::Result<Box<keyring::credential::Credential>> {
                Err(keyring::Error::NoEntry)
            }
            fn as_any(&self) -> &dyn std::any::Any {
                self
            }
        }
        keyring::set_default_credential_builder(Box::new(NoKeychain));

        let dir = std::env::temp_dir().join(format!("dbcraft-nokeychain-{}", std::process::id()));
        let store = Store::new(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&store.path, br#"[
            {"id":"file","name":"file","kind":"sqlite","path":"/tmp/a.db"},
            {"id":"server","name":"server","kind":"postgres","url":"postgres://bob@db/app"}
        ]"#).unwrap();
        assert!(store.password("server").is_err());
        assert_eq!(store.password("file").unwrap(), None);
        store.delete("file").unwrap();
        for target in [
            Target::Postgres { url: "postgres://bob@db/app".into() },
            Target::Mysql { url: "mysql://bob@db/app".into() },
        ] {
            let c = store.add("new".into(), None, target.clone(), None).unwrap();
            store.update(&c.id, "edited".into(), None, target.clone(), None).unwrap();
            assert!(store.update(&c.id, "edited".into(), None, target, Some("typed".into())).is_err());
            assert_eq!(store.password(&c.id).unwrap(), None);
            store.delete(&c.id).unwrap();
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn default_name_never_contains_the_password() {
        let (t, _) = split_password(Target::Postgres { url: "postgres://bob:secret@db:5432/app".into() }, None).unwrap();
        assert_eq!(default_name(&t), "bob@db/app");
        assert_eq!(default_name(&Target::Sqlite { path: "/tmp/x/sample.db".into() }), "sample.db");
    }
}
