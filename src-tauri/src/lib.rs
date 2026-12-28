pub mod backup;
pub mod driver;
pub mod store;
mod update;
mod vault;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use std::path::{Path, PathBuf};

use serde::Serialize;
use tauri::ipc::Channel;
use tauri::{Manager, State};
use tauri_plugin_dialog::DialogExt;
use tokio::sync::OnceCell;

use backup::restore::{self, Mode};
use backup::{Job, Progress, Selection, Summary};
use driver::{Cancel, Column, ColumnInfo, Cursor, Driver, Page, Result, Session};
use store::{ConnConfig, Store, Target};

struct OpenCursor {
    cursor: Arc<tokio::sync::Mutex<Box<dyn Cursor>>>,
    cancel: Arc<dyn Cancel>,
}

struct App {
    store: Store,
    /// Connected drivers by connection id; connecting is lazy, on first use. Each connection
    /// has its own cell so a slow or unreachable server never blocks the others.
    drivers: Mutex<HashMap<String, Arc<OnceCell<Arc<dyn Driver>>>>>,
    cursors: Mutex<HashMap<u64, OpenCursor>>,
    next_cursor: AtomicU64,
    /// Manual-commit transactions by id, with the connection id they belong to.
    sessions: Mutex<HashMap<u64, (String, Arc<dyn Session>)>>,
    /// Running backups and restores by the id the UI gave them, for cancel.
    jobs: Mutex<HashMap<u64, Arc<Job>>>,
}

impl App {
    async fn driver(&self, id: &str) -> Result<Arc<dyn Driver>> {
        let cell = self.drivers.lock().unwrap().entry(id.to_owned()).or_default().clone();
        // A failed connect leaves the cell empty, so the next call retries.
        let d = cell
            .get_or_try_init(|| async {
                let conf = self.store.get(id)?;
                store::open(&conf.target, self.store.password(id)?).await
            })
            .await?;
        Ok(d.clone())
    }

    fn session(&self, session: u64) -> Result<Arc<dyn Session>> {
        let s = self.sessions.lock().unwrap().get(&session).map(|(_, s)| s.clone());
        s.ok_or_else(|| "transaction is closed".into())
    }

    async fn disconnect(&self, id: &str) {
        // Forget the driver first: closing sessions below can take seconds, and a query started
        // meanwhile must reconnect with the saved settings, not reuse the old address.
        let cell = self.drivers.lock().unwrap().remove(id);
        // Open transactions are rolled back, never committed implicitly.
        let ended: Vec<_> = {
            let mut sessions = self.sessions.lock().unwrap();
            let ids: Vec<u64> = sessions.iter().filter(|(_, (c, _))| c == id).map(|(k, _)| *k).collect();
            ids.into_iter().filter_map(|k| sessions.remove(&k)).collect()
        };
        for (_, s) in ended {
            s.close().await;
        }
        if let Some(d) = cell.and_then(|c| c.get().cloned()) {
            d.close().await;
        }
    }

    fn start_job(&self, id: u64, progress: Channel<Progress>) -> Arc<Job> {
        let job = Arc::new(Job::new(move |p| {
            let _ = progress.send(p);
        }));
        self.jobs.lock().unwrap().insert(id, job.clone());
        job
    }

    async fn fetch(&self, query_id: u64, max: usize) -> Result<Page> {
        let cursor = self.cursors.lock().unwrap().get(&query_id).map(|c| c.cursor.clone());
        let Some(cursor) = cursor else { return Err("query is closed".into()) };
        let page = cursor.lock().await.fetch(max).await;
        if page.as_ref().map_or(true, |p| p.done) {
            self.cursors.lock().unwrap().remove(&query_id);
        }
        page
    }
}

#[tauri::command]
async fn unlock_vault(app: State<'_, App>, master: String, create: bool) -> Result<()> {
    let vault = app.store.vault.clone();
    tauri::async_runtime::spawn_blocking(move || vault.unlock(master, create)).await.map_err(|_| "vault worker failed".to_string())?
}

#[tauri::command]
fn reset_vault(app: State<'_, App>) -> Result<()> {
    app.store.vault.reset()
}

#[tauri::command]
fn list_connections(app: State<'_, App>) -> Result<Vec<ConnConfig>> {
    app.store.list()
}

#[tauri::command]
fn save_connection(
    app: State<'_, App>,
    name: String,
    env: Option<String>,
    target: Target,
    password: Option<String>,
) -> Result<ConnConfig> {
    app.store.add(name, env, target, password)
}

#[tauri::command]
fn update_connection(
    app: State<'_, App>,
    id: String,
    name: String,
    env: Option<String>,
    target: Target,
    password: Option<String>,
) -> Result<ConnConfig> {
    app.store.update(&id, name, env, target, password)
}

#[tauri::command]
async fn delete_connection(app: State<'_, App>, id: String) -> Result<()> {
    app.store.delete(&id)?;
    app.disconnect(&id).await;
    Ok(())
}

#[tauri::command]
async fn disconnect(app: State<'_, App>, id: String) -> Result<()> {
    app.disconnect(&id).await;
    Ok(())
}

#[tauri::command]
async fn test_connection(app: State<'_, App>, target: Target, password: Option<String>, id: Option<String>) -> Result<String> {
    let (target, password) = store::split_password(target, password)?;
    // Editing a saved connection: an empty password field means "use the stored one".
    let password = match (password, id) {
        (None, Some(id)) => app.store.password(&id)?,
        (p, _) => p,
    };
    let d = store::open(&target, password).await?;
    let schemas = d.schemas().await;
    d.close().await;
    Ok(format!("Connected: {} schema(s)", schemas?.len()))
}

#[tauri::command]
async fn schemas(app: State<'_, App>, id: String) -> Result<Vec<String>> {
    app.driver(&id).await?.schemas().await
}

#[tauri::command]
async fn tables(app: State<'_, App>, id: String, schema: String) -> Result<Vec<String>> {
    app.driver(&id).await?.tables(&schema).await
}

#[tauri::command]
async fn columns(app: State<'_, App>, id: String, schema: String, table: String) -> Result<Vec<ColumnInfo>> {
    app.driver(&id).await?.columns(&schema, &table).await
}

/// Start a query and return its id at once, so the UI can cancel while the first page is pending.
#[tauri::command]
async fn run_query(app: State<'_, App>, id: String, sql: String, session: Option<u64>) -> Result<u64> {
    let cursor = match session {
        Some(s) => app.session(s)?.query(&sql).await?,
        None => app.driver(&id).await?.stream(&sql).await?,
    };
    let query_id = app.next_cursor.fetch_add(1, Ordering::Relaxed);
    let cancel = cursor.canceller();
    let cursor = Arc::new(tokio::sync::Mutex::new(cursor));
    app.cursors.lock().unwrap().insert(query_id, OpenCursor { cursor, cancel });
    Ok(query_id)
}

/// Start manual-commit mode for a SQL tab: a transaction on a connection of its own.
#[tauri::command]
async fn begin_session(app: State<'_, App>, id: String) -> Result<u64> {
    let s = app.driver(&id).await?.session().await?;
    let session = app.next_cursor.fetch_add(1, Ordering::Relaxed);
    app.sessions.lock().unwrap().insert(session, (id, s));
    Ok(session)
}

#[tauri::command]
async fn commit_session(app: State<'_, App>, session: u64) -> Result<()> {
    app.session(session)?.commit().await
}

#[tauri::command]
async fn rollback_session(app: State<'_, App>, session: u64) -> Result<()> {
    app.session(session)?.rollback().await
}

/// Roll back and close the session's connection.
#[tauri::command]
async fn end_session(app: State<'_, App>, session: u64) -> Result<()> {
    let s = app.sessions.lock().unwrap().remove(&session);
    if let Some((_, s)) = s {
        s.close().await;
    }
    Ok(())
}

#[tauri::command]
async fn fetch_more(app: State<'_, App>, query_id: u64, page_size: usize) -> Result<Page> {
    app.fetch(query_id, page_size).await
}

#[tauri::command]
async fn cancel_query(app: State<'_, App>, query_id: u64) -> Result<()> {
    let cancel = app.cursors.lock().unwrap().get(&query_id).map(|c| c.cancel.clone());
    match cancel {
        Some(c) => c.cancel().await,
        None => Ok(()),
    }
}

/// Stop and forget a cursor the UI no longer shows (new query run, tab closed).
#[tauri::command]
async fn close_query(app: State<'_, App>, query_id: u64) -> Result<()> {
    let open = app.cursors.lock().unwrap().remove(&query_id);
    match open {
        Some(open) => open.cancel.cancel().await,
        None => Ok(()),
    }
}

#[derive(Serialize)]
struct TablePage {
    columns: Vec<Column>,
    rows: Vec<driver::Row>,
}

#[tauri::command]
async fn table_page(app: State<'_, App>, id: String, schema: String, table: String, limit: u64, offset: u64) -> Result<TablePage> {
    let d = app.driver(&id).await?;
    let pk: Vec<String> = d.columns(&schema, &table).await?.into_iter().filter(|c| c.primary_key).map(|c| c.name).collect();
    let page = driver::run_all(d.as_ref(), &d.select_page_sql(&schema, &table, &pk, limit, offset)).await?;
    Ok(TablePage { columns: page.columns, rows: page.rows })
}

#[tauri::command]
async fn update_sql(
    app: State<'_, App>,
    id: String,
    schema: String,
    table: String,
    column: String,
    value: Option<String>,
    key: Vec<(String, Option<String>)>,
) -> Result<String> {
    let d = app.driver(&id).await?;
    driver::update_sql(d.as_ref(), &schema, &table, &column, value.as_deref(), &key)
}

/// Run statements to completion and report rows affected (used to apply reviewed edits).
#[tauri::command]
async fn execute(app: State<'_, App>, id: String, sql: String) -> Result<u64> {
    let d = app.driver(&id).await?;
    Ok(driver::run_all(d.as_ref(), &sql).await?.rows_affected)
}

/// Native open/save panel; `None` when the user cancels.
#[tauri::command]
async fn pick_file(app: tauri::AppHandle, save: bool, name: Option<String>, filter: String, ext: Vec<String>) -> Option<String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let exts: Vec<&str> = ext.iter().map(String::as_str).collect();
    let d = app.dialog().file().add_filter(filter, &exts);
    let done = move |p: Option<tauri_plugin_dialog::FilePath>| {
        let _ = tx.send(p.and_then(|p| p.into_path().ok()));
    };
    if save {
        d.set_file_name(name.unwrap_or_default()).save_file(done);
    } else {
        d.pick_file(done);
    }
    rx.await.ok().flatten().map(|p| p.display().to_string())
}

/// What a backup file says about itself (None for SQL files not made by Shard).
#[tauri::command]
fn backup_info(path: String) -> Result<Option<backup::Header>> {
    restore::read_header(Path::new(&path))
}

#[tauri::command]
async fn backup(app: State<'_, App>, id: String, path: String, selection: Selection, job: u64, progress: Channel<Progress>) -> Result<Summary> {
    let conf = app.store.get(&id)?;
    let password = app.store.password(&id)?;
    let j = app.start_job(job, progress);
    let r = async {
        let mut out = backup::Output::create(Path::new(&path))?;
        let mut summary = match &conf.target {
            Target::Postgres { url } => backup::pg::dump(&store::pg_options(url, password)?, &selection, &mut out, &j).await?,
            Target::Sqlite { path } => backup::sqlite::dump(path, &selection, &mut out, &j).await?,
            Target::Mysql { url } => backup::mysql::dump(&store::mysql_options(url, password)?, &selection, &mut out, &j).await?,
        };
        summary.bytes = out.finish()?;
        Ok(summary)
    }
    .await;
    app.jobs.lock().unwrap().remove(&job);
    r
}

#[derive(Serialize)]
struct Restored {
    summary: Summary,
    /// The saved connection added for a new database.
    added: Option<ConnConfig>,
}

#[tauri::command]
async fn restore(app: State<'_, App>, id: String, path: String, mode: Mode, add: bool, job: u64, progress: Channel<Progress>) -> Result<Restored> {
    let conf = app.store.get(&id)?;
    let password = app.store.password(&id)?;
    if matches!(mode, Mode::Replace) {
        // Our own pool must not hold the file (SQLite) or locks (Postgres) while it is replaced.
        app.disconnect(&id).await;
    }
    let j = app.start_job(job, progress);
    let file = Path::new(&path);
    let r = match &conf.target {
        Target::Postgres { url } => restore::postgres(&store::pg_options(url, password.clone())?, file, &mode, &j).await,
        Target::Sqlite { path } => {
            let target = match &mode {
                Mode::New { name } => PathBuf::from(name),
                _ => PathBuf::from(path),
            };
            restore::sqlite(&target, file, &mode, &j).await
        }
        Target::Mysql { url } => restore::mysql(&store::mysql_options(url, password.clone())?, file, &mode, &j).await,
    };
    app.jobs.lock().unwrap().remove(&job);
    let summary = r?;
    let added = match (&mode, add) {
        (Mode::New { name }, true) => {
            let renamed = |url: &str| -> Result<String> {
                let mut u = url::Url::parse(url).map_err(|e| e.to_string())?;
                u.set_path(&format!("/{}", name.trim()));
                Ok(u.into())
            };
            let (target, label) = match &conf.target {
                Target::Postgres { url } => (Target::Postgres { url: renamed(url)? }, name.trim().to_owned()),
                Target::Mysql { url } => (Target::Mysql { url: renamed(url)? }, name.trim().to_owned()),
                Target::Sqlite { .. } => (Target::Sqlite { path: name.clone() }, store::default_name(&Target::Sqlite { path: name.clone() })),
            };
            Some(app.store.add(format!("{} · {label}", conf.name), conf.env.clone(), target, password)?)
        }
        _ => None,
    };
    Ok(Restored { summary, added })
}

#[tauri::command]
async fn cancel_job(app: State<'_, App>, job: u64) -> Result<()> {
    let j = app.jobs.lock().unwrap().get(&job).cloned();
    if let Some(j) = j {
        j.cancel().await;
    }
    Ok(())
}

/// Start the version an update just put in place.
#[tauri::command]
fn restart(app: tauri::AppHandle) {
    app.restart()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            // Before the window opens: that creates the folder the query history lives in.
            let store = Store::new(&store::adopt_old(app.path().app_config_dir()?));
            #[cfg(target_os = "macos")]
            let history = app.path().home_dir()?.join("Library/WebKit").join(&app.config().identifier);
            #[cfg(not(target_os = "macos"))]
            let history = app.path().app_local_data_dir()?;
            let history_dir = store::adopt_old(history.clone());
            // WebKit on macOS always uses the bundle ID and cannot use a fallback path.
            #[cfg(target_os = "macos")]
            if history_dir != history {
                let handle = app.handle().clone();
                app.dialog().message("Could not move query history. Close other copies of Shard and try again.")
                    .show(move |_| handle.exit(1));
                return Ok(());
            }
            app.manage(App {
                store,
                drivers: Default::default(),
                cursors: Default::default(),
                next_cursor: AtomicU64::new(1),
                sessions: Default::default(),
                jobs: Default::default(),
            });
            let window = tauri::WebviewWindowBuilder::from_config(app.handle(), &app.config().app.windows[0])?;
            #[cfg(not(target_os = "macos"))]
            let window = window.data_directory(history_dir);
            window.build()?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            unlock_vault,
            reset_vault,
            list_connections,
            save_connection,
            update_connection,
            delete_connection,
            disconnect,
            test_connection,
            schemas,
            tables,
            columns,
            run_query,
            begin_session,
            commit_session,
            rollback_session,
            end_session,
            fetch_more,
            cancel_query,
            close_query,
            table_page,
            update_sql,
            execute,
            pick_file,
            backup_info,
            backup,
            restore,
            cancel_job,
            update::begin_update,
            update::download_update,
            update::install_update,
            restart,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
