//! Saved connections: settings in a JSON file, passwords in the encrypted vault.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sqlx::mysql::MySqlConnectOptions;
use sqlx::postgres::PgConnectOptions;

use crate::driver::{Driver, Result, mysql::MySql, postgres::Postgres, sqlite::Sqlite};

const REENTER_PASSWORD: &str = "edit connection and re-enter password";
const NO_PASSWORD: &str =
    "No password is saved for this connection. If the server needs one, edit the connection and enter it.";

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Target {
    /// URL without a password, e.g. postgres://user@host:5432/db?sslmode=prefer
    Postgres {
        url: String,
    },
    /// MySQL or MariaDB; URL without a password, e.g. mysql://user@host:3306/db
    Mysql {
        url: String,
    },
    Sqlite {
        path: String,
    },
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ConnConfig {
    pub id: String,
    pub name: String,
    /// "dev" | "staging" | "prod"; drives the colour tag and write warnings in the UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    #[serde(default = "legacy_passwordless")]
    passwordless: bool,
    #[serde(flatten)]
    pub target: Target,
}
// Old profiles without this field may rely on the OS keychain. Never read it;
// allow passwordless access until the user saves a replacement password.
fn legacy_passwordless() -> bool {
    true
}
impl ConnConfig {
    fn needs_vault(&self) -> bool {
        !self.passwordless && !matches!(self.target, Target::Sqlite { .. })
    }
}

pub struct Store {
    path: PathBuf,
    pub(crate) vault: Arc<crate::vault::Vault>,
}

/// The app id up to 0.1.8, which named the folders holding connections, vault and history.
const OLD_ID: &str = "dev.dbcraft.app";

/// `dir`, after moving the old id's folder next to it there. Never replace a populated folder.
/// If the move fails, the old folder: an empty list would invite people to start a second vault.
pub fn adopt_old(dir: PathBuf) -> PathBuf {
    let old = dir.with_file_name(OLD_ID);
    // On Windows the version just replaced can hold its files for a moment.
    for _ in 0..10 {
        if !old.is_dir() {
            return dir;
        }
        if dir.exists() {
            if dir.is_symlink() || !dir.read_dir().is_ok_and(|mut entries| entries.next().is_none()) {
                return dir;
            }
            // Windows cannot rename a directory over an empty directory.
            #[cfg(windows)]
            let _ = std::fs::remove_dir(&dir);
        }
        if std::fs::rename(&old, &dir).is_ok() {
            return dir;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    old
}

impl Store {
    pub fn new(dir: &Path) -> Self {
        Self {
            path: dir.join("connections.json"),
            vault: Arc::new(crate::vault::Vault::new(dir)),
        }
    }

    /// Return saved connections without ever exposing a password embedded in an older URL.
    ///
    /// Password-bearing URLs are migrated only after their password is encrypted in the vault.
    /// A locked or unconfigured vault therefore leaves the configuration file untouched and
    /// returns its prompt-triggering vault error instead of returning plaintext.
    pub fn list(&self) -> Result<Vec<ConnConfig>> {
        let _lock = self.lock_connections()?;
        self.list_locked()
    }

    fn lock_connections(&self) -> Result<File> {
        let path = self.path.with_file_name(".connections.lock");
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        // Lock a separate file so replacing connections.json never replaces the lock.
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|e| format!("could not open connection lock: {e}"))?;
        fs2::FileExt::lock_exclusive(&file)
            .map_err(|e| format!("could not lock connections: {e}"))?;
        Ok(file)
    }

    fn list_locked(&self) -> Result<Vec<ConnConfig>> {
        let mut all = self.read()?;
        let mut changed = false;
        for conn in &mut all {
            let (target, password) = split_password(conn.target.clone(), None)?;
            let Some(password) = password else { continue };

            self.vault.set(&conn.id, &password)?;
            conn.target = target;
            conn.passwordless = false;
            changed = true;
        }
        if changed {
            self.write(&all)?;
        }
        Ok(all)
    }

    fn read(&self) -> Result<Vec<ConnConfig>> {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn write(&self, all: &[ConnConfig]) -> Result<()> {
        let json = serde_json::to_vec_pretty(all).map_err(|e| e.to_string())?;
        // Write aside and rename, so a crash mid-write never leaves a truncated file.
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &self.path).map_err(|e| e.to_string())
    }

    pub fn get(&self, id: &str) -> Result<ConnConfig> {
        let _lock = self.lock_connections()?;
        self.get_locked(id)
    }

    fn get_locked(&self, id: &str) -> Result<ConnConfig> {
        self.list_locked()?
            .into_iter()
            .find(|conn| conn.id == id)
            .ok_or_else(|| format!("unknown connection {id}"))
    }

    pub fn add(
        &self,
        name: String,
        env: Option<String>,
        target: Target,
        password: Option<String>,
    ) -> Result<ConnConfig> {
        let (target, password) = split_password(target, password)?;
        let name = name_or_default(&name, &target);
        let _lock = self.lock_connections()?;
        let mut all = self.list_locked()?;
        let id = format!(
            "{:x}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        if let Some(password) = &password {
            self.vault.set(&id, password)?;
        }
        let conn = ConnConfig {
            id,
            name,
            env: env.filter(|env| !env.is_empty()),
            passwordless: password.is_none(),
            target,
        };
        all.push(conn.clone());
        self.write(&all)?;
        Ok(conn)
    }

    /// Same id, so history and a vault password remain attached. No password keeps the stored one.
    pub fn update(
        &self,
        id: &str,
        name: String,
        env: Option<String>,
        target: Target,
        password: Option<String>,
    ) -> Result<ConnConfig> {
        let (target, password) = split_password(target, password)?;
        let _lock = self.lock_connections()?;
        let mut all = self.list_locked()?;
        let conn = all
            .iter_mut()
            .find(|conn| conn.id == id)
            .ok_or_else(|| format!("unknown connection {id}"))?;
        if matches!(target, Target::Sqlite { .. }) && conn.needs_vault() {
            self.vault.remove(id)?;
            conn.passwordless = true;
        }
        if let Some(password) = &password {
            self.vault.set(id, password)?;
            conn.passwordless = false;
        }
        conn.name = name_or_default(&name, &target);
        conn.env = env.filter(|env| !env.is_empty());
        conn.target = target;
        let conn = conn.clone();
        self.write(&all)?;
        Ok(conn)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        let _lock = self.lock_connections()?;
        let mut all = self.list_locked()?;
        let needs_vault = all
            .iter()
            .find(|conn| conn.id == id)
            .is_some_and(ConnConfig::needs_vault);
        // Remove the password before making the connection impossible to find. A locked vault
        // leaves both files unchanged, so retrying after unlock cannot orphan a password.
        if needs_vault {
            self.vault.remove(id)?;
        }
        all.retain(|conn| conn.id != id);
        self.write(&all)
    }

    pub fn password(&self, id: &str) -> Result<Option<String>> {
        let _lock = self.lock_connections()?;
        let conn = self.get_locked(id)?;
        if !conn.needs_vault() {
            return Ok(None);
        }
        self.vault
            .get(id)?
            .ok_or_else(|| REENTER_PASSWORD.to_owned())
            .map(Some)
    }
}

// Never derive the name from user input that may still hold a password (e.g. a pasted URL).
fn name_or_default(name: &str, target: &Target) -> String {
    match name.trim() {
        "" => default_name(target),
        name => name.to_owned(),
    }
}

/// "user@host/db" for Postgres and MySQL, the file name for SQLite; built from the sanitized target.
pub fn default_name(target: &Target) -> String {
    match target {
        Target::Postgres { url } | Target::Mysql { url } => match url::Url::parse(url) {
            Ok(url) => format!(
                "{}@{}{}",
                url.username(),
                url.host_str().unwrap_or("?"),
                url.path()
            ),
            Err(_) => "server".into(),
        },
        Target::Sqlite { path } => std::path::Path::new(path)
            .file_name()
            .map(|file| file.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone()),
    }
}

/// Move any password embedded in a Postgres or MySQL URL (`user:pass@` or `?password=`) out of it,
/// so it never reaches disk. An explicit `password` wins, then userinfo, then the query.
pub fn split_password(
    target: Target,
    password: Option<String>,
) -> Result<(Target, Option<String>)> {
    let password = password.filter(|password| !password.is_empty());
    let rebuild: fn(String) -> Target = match &target {
        Target::Postgres { .. } => |url| Target::Postgres { url },
        Target::Mysql { .. } => |url| Target::Mysql { url },
        Target::Sqlite { .. } => return Ok((target, None)),
    };
    match target {
        Target::Postgres { url } | Target::Mysql { url } => {
            let mut parsed =
                url::Url::parse(url.trim()).map_err(|error| format!("invalid URL: {error}"))?;
            let in_userinfo = parsed.password().map(|password| {
                percent_encoding::percent_decode_str(password)
                    .decode_utf8_lossy()
                    .into_owned()
            });
            parsed
                .set_password(None)
                .map_err(|_| "URL cannot hold credentials".to_string())?;
            let (in_query, rest): (Vec<_>, Vec<_>) = parsed
                .query_pairs()
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .partition(|(key, _)| key == "password");
            if !in_query.is_empty() {
                parsed.set_query(None);
                if !rest.is_empty() {
                    parsed.query_pairs_mut().extend_pairs(&rest);
                }
            }
            let in_query = in_query
                .into_iter()
                .map(|(_, value)| value)
                .find(|value| !value.is_empty());
            Ok((
                rebuild(parsed.into()),
                password.or(in_userinfo).or(in_query),
            ))
        }
        target => Ok((target, password)),
    }
}

pub fn pg_options(url: &str, password: Option<String>) -> Result<PgConnectOptions> {
    let mut options: PgConnectOptions = url
        .parse()
        .map_err(|error: sqlx::Error| error.to_string())?;
    if let Some(password) = password {
        options = options.password(&password);
    }
    Ok(options.application_name("Shard"))
}

pub fn mysql_options(url: &str, password: Option<String>) -> Result<MySqlConnectOptions> {
    let mut options: MySqlConnectOptions = url
        .parse()
        .map_err(|error: sqlx::Error| error.to_string())?;
    if let Some(password) = password {
        options = options.password(&password);
    }
    Ok(options)
}

pub async fn open(target: &Target, password: Option<String>) -> Result<Arc<dyn Driver>> {
    let hint = password.is_none();
    let opened: Result<Arc<dyn Driver>> = match target {
        Target::Postgres { url } => Postgres::connect(pg_options(url, password)?).await.map(|d| Arc::new(d) as _),
        Target::Mysql { url } => MySql::connect(mysql_options(url, password)?).await.map(|d| Arc::new(d) as _),
        Target::Sqlite { path } => return Ok(Arc::new(Sqlite::open_file(path).await?)),
    };
    // Connections from before the vault may have had a keychain password, which is never read.
    opened.map_err(|e| if hint { format!("{e}. {NO_PASSWORD}") } else { e })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MASTER: &str = "correct horse battery staple";

    fn unlock(store: &Store, create: bool) {
        store.vault.unlock(MASTER.into(), create).unwrap();
    }

    #[test]
    fn strips_password_from_mysql_url() {
        let (target, password) = split_password(
            Target::Mysql {
                url: "mysql://root:p%40ss@db:3306/shop?ssl-mode=required".into(),
            },
            None,
        )
        .unwrap();
        assert!(
            matches!(target, Target::Mysql { ref url } if url == "mysql://root@db:3306/shop?ssl-mode=required")
        );
        assert_eq!(password.as_deref(), Some("p@ss"));
        assert_eq!(default_name(&target), "root@db/shop");
    }

    #[test]
    fn strips_password_from_postgres_url() {
        let (target, password) = split_password(
            Target::Postgres {
                url: "postgres://bob:p%40ss@db:5432/app".into(),
            },
            None,
        )
        .unwrap();
        assert!(
            matches!(target, Target::Postgres { ref url } if url == "postgres://bob@db:5432/app")
        );
        assert_eq!(password.as_deref(), Some("p@ss"));

        let (_, password) = split_password(
            Target::Postgres {
                url: "postgres://bob:x@db/app".into(),
            },
            Some("typed".into()),
        )
        .unwrap();
        assert_eq!(password.as_deref(), Some("typed"));
    }

    #[test]
    fn strips_password_query_parameter() {
        let (target, password) = split_password(
            Target::Postgres {
                url: "postgres://bob@db/app?sslmode=require&password=s%26cret".into(),
            },
            None,
        )
        .unwrap();
        assert!(
            matches!(target, Target::Postgres { ref url } if url == "postgres://bob@db/app?sslmode=require")
        );
        assert_eq!(password.as_deref(), Some("s&cret"));

        let (target, password) = split_password(
            Target::Postgres {
                url: "postgres://bob@db/app?password=q".into(),
            },
            None,
        )
        .unwrap();
        assert!(matches!(target, Target::Postgres { ref url } if url == "postgres://bob@db/app"));
        assert_eq!(password.as_deref(), Some("q"));

        // Userinfo wins over the query; both are removed.
        let (target, password) = split_password(
            Target::Postgres {
                url: "postgres://bob:u@db/app?password=q".into(),
            },
            None,
        )
        .unwrap();
        assert!(matches!(target, Target::Postgres { ref url } if url == "postgres://bob@db/app"));
        assert_eq!(password.as_deref(), Some("u"));

        // URLs without a password are left exactly as they were.
        let (target, _) = split_password(
            Target::Postgres {
                url: "postgres://bob@db/app?sslmode=disable".into(),
            },
            None,
        )
        .unwrap();
        assert!(
            matches!(target, Target::Postgres { ref url } if url == "postgres://bob@db/app?sslmode=disable")
        );
    }

    #[test]
    fn the_old_ids_folder_moves_once_and_still_unlocks() {
        let base = tempfile::tempdir().unwrap();
        let new = base.path().join("new.id");
        assert_eq!(adopt_old(new.clone()), new, "fresh install");
        assert!(!new.exists());

        let old = Store::new(&base.path().join(OLD_ID));
        unlock(&old, true);
        let target = Target::Postgres { url: "postgres://bob:one@db/app".into() };
        let id = old.add("a".into(), None, target.clone(), None).unwrap().id;

        let moved = Store::new(&adopt_old(new.clone()));
        unlock(&moved, false);
        assert_eq!(moved.password(&id).unwrap().as_deref(), Some("one"));
        assert!(!base.path().join(OLD_ID).exists());

        // An older version run afterwards makes its own folder again; it must not replace this one.
        Store::new(&base.path().join(OLD_ID)).add("b".into(), None, Target::Sqlite { path: "/x".into() }, None).unwrap();
        assert_eq!(Store::new(&adopt_old(new)).list().unwrap()[0].id, id);
    }

    #[test]
    fn empty_destination_does_not_hide_old_data() {
        let base = tempfile::tempdir().unwrap();
        let old = base.path().join(OLD_ID);
        let new = base.path().join("new.id");
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("history"), "saved").unwrap();
        std::fs::create_dir(&new).unwrap();

        assert_eq!(adopt_old(new.clone()), new);
        assert_eq!(std::fs::read_to_string(new.join("history")).unwrap(), "saved");
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_move_keeps_using_the_old_folder() {
        use std::os::unix::fs::PermissionsExt;
        let base = tempfile::tempdir().unwrap();
        let old = base.path().join(OLD_ID);
        std::fs::create_dir(&old).unwrap();
        let mode = |m| std::fs::set_permissions(base.path(), std::fs::Permissions::from_mode(m)).unwrap();
        mode(0o500);
        let dir = adopt_old(base.path().join("new.id"));
        mode(0o700);
        assert_eq!(dir, old);
    }

    #[test]
    fn vault_backed_connections_survive_add_update_read_delete_and_restart() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        unlock(&store, true);

        let added = store
            .add(
                " ".into(),
                Some("prod".into()),
                Target::Postgres {
                    url: "postgres://bob:one@db/app?sslmode=require".into(),
                },
                None,
            )
            .unwrap();
        assert_eq!(added.name, "bob@db/app");
        assert_eq!(store.password(&added.id).unwrap().as_deref(), Some("one"));
        assert!(
            !String::from_utf8(std::fs::read(&store.path).unwrap())
                .unwrap()
                .contains(":one@")
        );

        let updated = store
            .update(
                &added.id,
                "primary".into(),
                None,
                Target::Postgres {
                    url: "postgres://bob@db/app".into(),
                },
                Some("two".into()),
            )
            .unwrap();
        assert_eq!(updated.id, added.id);
        assert_eq!(store.password(&added.id).unwrap().as_deref(), Some("two"));
        drop(store);

        let restarted = Store::new(dir.path());
        unlock(&restarted, false);
        assert_eq!(restarted.get(&added.id).unwrap().name, "primary");
        assert_eq!(
            restarted.password(&added.id).unwrap().as_deref(),
            Some("two")
        );
        restarted.delete(&added.id).unwrap();
        assert!(restarted.list().unwrap().is_empty());
        assert_eq!(restarted.vault.get(&added.id).unwrap(), None);
    }

    #[test]
    fn legacy_embedded_password_is_preserved_before_its_config_is_sanitized() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        std::fs::write(
            &store.path,
            br#"[{"id":"legacy","name":"legacy","kind":"postgres","url":"postgres://bob:legacy-secret@db/app"}]"#,
        )
        .unwrap();
        let original = std::fs::read(&store.path).unwrap();

        assert_eq!(store.list().unwrap_err(), "VAULT_SETUP_REQUIRED");
        assert_eq!(std::fs::read(&store.path).unwrap(), original);

        unlock(&store, true);
        let listed = store.list().unwrap();
        assert!(
            matches!(listed[0].target, Target::Postgres { ref url } if url == "postgres://bob@db/app")
        );
        assert_eq!(
            store.password("legacy").unwrap().as_deref(),
            Some("legacy-secret")
        );
        let saved = String::from_utf8(std::fs::read(&store.path).unwrap()).unwrap();
        assert!(!saved.contains("legacy-secret"));
    }

    #[test]
    fn legacy_passwordless_connections_remain_usable_without_a_vault_or_keychain() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        std::fs::write(
            &store.path,
            br#"[{"id":"legacy","name":"legacy","kind":"postgres","url":"postgres://bob@db/app"}]"#,
        )
        .unwrap();

        assert_eq!(store.password("legacy").unwrap(), None);
        let updated = store
            .update(
                "legacy",
                "renamed".into(),
                None,
                Target::Postgres {
                    url: "postgres://bob@db/app".into(),
                },
                None,
            )
            .unwrap();
        assert_eq!(updated.name, "renamed");
        assert_eq!(store.password("legacy").unwrap(), None);
        assert!(
            String::from_utf8(std::fs::read(&store.path).unwrap())
                .unwrap()
                .contains("\"passwordless\": true")
        );
        store.delete("legacy").unwrap();
        assert!(store.list().unwrap().is_empty());
        assert!(!dir.path().join("vault.json").exists());
    }

    #[test]
    fn locked_operations_leave_config_and_vault_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        unlock(&store, true);
        let conn = store
            .add(
                "primary".into(),
                None,
                Target::Mysql {
                    url: "mysql://root@db/shop".into(),
                },
                Some("secret".into()),
            )
            .unwrap();
        let config_before = std::fs::read(&store.path).unwrap();
        let vault_before = std::fs::read(dir.path().join("vault.json")).unwrap();
        drop(store);

        let locked = Store::new(dir.path());
        assert_eq!(locked.password(&conn.id).unwrap_err(), "VAULT_LOCKED");
        assert_eq!(
            locked
                .update(
                    &conn.id,
                    "changed".into(),
                    None,
                    Target::Mysql {
                        url: "mysql://root@db/shop".into()
                    },
                    Some("replacement".into()),
                )
                .unwrap_err(),
            "VAULT_LOCKED"
        );
        assert_eq!(locked.delete(&conn.id).unwrap_err(), "VAULT_LOCKED");
        assert_eq!(std::fs::read(&locked.path).unwrap(), config_before);
        assert_eq!(
            std::fs::read(dir.path().join("vault.json")).unwrap(),
            vault_before
        );

        assert!(
            locked
                .vault
                .unlock("definitely wrong master password".into(), false)
                .is_err()
        );
        assert_eq!(std::fs::read(&locked.path).unwrap(), config_before);
        assert_eq!(
            std::fs::read(dir.path().join("vault.json")).unwrap(),
            vault_before
        );
    }

    #[test]
    fn missing_modern_vault_credential_explains_how_to_recover() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        unlock(&store, true);
        store
            .write(&[ConnConfig {
                id: "missing".into(),
                name: "missing".into(),
                env: None,
                passwordless: false,
                target: Target::Postgres {
                    url: "postgres://bob@db/app".into(),
                },
            }])
            .unwrap();
        assert_eq!(store.password("missing").unwrap_err(), REENTER_PASSWORD);
    }

    #[test]
    fn a_lost_or_missing_vault_never_blocks_deleting_a_connection() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let target = Target::Postgres {
            url: "postgres://bob@db/app".into(),
        };
        let conn = |id: &str| ConnConfig {
            id: id.into(),
            name: id.into(),
            env: None,
            passwordless: false,
            target: target.clone(),
        };
        // Saved by 0.1.3 with its password in the keychain: there is no vault yet.
        store.write(&[conn("old"), conn("kept")]).unwrap();
        assert_eq!(store.password("old").unwrap_err(), REENTER_PASSWORD);
        store.delete("old").unwrap();
        assert!(!dir.path().join("vault.json").exists());

        unlock(&store, true);
        store.vault.set("kept", "secret").unwrap();
        let forgotten = Store::new(dir.path());
        assert_eq!(forgotten.delete("kept").unwrap_err(), "VAULT_LOCKED");
        forgotten.vault.reset().unwrap();
        assert_eq!(forgotten.password("kept").unwrap_err(), REENTER_PASSWORD);
        forgotten.delete("kept").unwrap();
        assert!(forgotten.list().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_failed_connection_without_a_password_says_so() {
        // Port 1 refuses at once; no server is needed.
        let target = Target::Mysql {
            url: "mysql://bob@127.0.0.1:1/app".into(),
        };
        let error = |password| async { open(&target, password).await.err().unwrap() };
        assert!(error(None).await.ends_with(NO_PASSWORD));
        assert!(!error(Some("pw".into())).await.contains(NO_PASSWORD));
    }

    #[test]
    fn concurrent_connection_changes_survive_across_processes() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        unlock(&store, true);

        let executable = std::env::current_exe().unwrap();
        let mut children: Vec<_> = (0..2)
            .map(|worker| {
                std::process::Command::new(&executable)
                    .args(["--exact", "store::tests::connection_store_worker"])
                    .env("DB_CRAFT_STORE_TEST_DIR", dir.path())
                    .env("DB_CRAFT_STORE_TEST_WORKER", worker.to_string())
                    .spawn()
                    .unwrap()
            })
            .collect();
        let statuses: Vec<_> = children
            .iter_mut()
            .map(|child| child.wait().unwrap())
            .collect();
        assert!(
            statuses.iter().all(|status| status.success()),
            "{statuses:?}"
        );

        let reopened = Store::new(dir.path());
        unlock(&reopened, false);
        let connections = reopened.list().unwrap();
        assert_eq!(connections.len(), 32);
        for worker in 0..2 {
            for index in (0..32).step_by(2) {
                let name = format!("{worker}-{index}");
                let conn = connections.iter().find(|conn| conn.name == name).unwrap();
                assert_eq!(
                    reopened.password(&conn.id).unwrap(),
                    Some(format!("updated-{name}"))
                );
            }
        }
    }

    #[test]
    fn connection_store_worker() {
        let Some(path) = std::env::var_os("DB_CRAFT_STORE_TEST_DIR") else {
            return;
        };
        let worker = std::env::var("DB_CRAFT_STORE_TEST_WORKER").unwrap();
        let store = Store::new(Path::new(&path));
        unlock(&store, false);
        let target = Target::Postgres {
            url: "postgres://test@db.invalid/test".into(),
        };
        for index in 0..32 {
            let name = format!("{worker}-{index}");
            let conn = store
                .add(
                    name.clone(),
                    None,
                    target.clone(),
                    Some(format!("initial-{name}")),
                )
                .unwrap();
            if index % 2 == 0 {
                store
                    .update(
                        &conn.id,
                        name.clone(),
                        None,
                        target.clone(),
                        Some(format!("updated-{name}")),
                    )
                    .unwrap();
            } else {
                store.delete(&conn.id).unwrap();
            }
        }
    }

    #[test]
    fn default_name_never_contains_the_password() {
        let (target, _) = split_password(
            Target::Postgres {
                url: "postgres://bob:secret@db:5432/app".into(),
            },
            None,
        )
        .unwrap();
        assert_eq!(default_name(&target), "bob@db/app");
        assert_eq!(
            default_name(&Target::Sqlite {
                path: "/tmp/x/sample.db".into()
            }),
            "sample.db"
        );
    }
}
