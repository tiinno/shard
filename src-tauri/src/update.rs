use std::sync::{Arc, Mutex};

use tauri::{Manager, Resource, ResourceId, Webview, ipc::Channel};
use tauri_plugin_updater::Update;
use tokio::sync::Notify;

use crate::driver::Result;

#[derive(Default)]
struct Download {
    cancelled: Notify,
    bytes: Mutex<Option<Vec<u8>>>,
}

impl Resource for Download {
    fn close(self: Arc<Self>) {
        self.cancelled.notify_one();
    }
}

impl Download {
    async fn receive(&self, transfer: impl Future<Output = tauri_plugin_updater::Result<Vec<u8>>>) -> Result<()> {
        tokio::select! {
            biased;
            _ = self.cancelled.notified() => Err("Update cancelled".into()),
            result = transfer => {
                *self.bytes.lock().unwrap() = Some(result.map_err(|e| e.to_string())?);
                Ok(())
            }
        }
    }
}

// Each attempt owns its cancellation signal and verified bytes, including across retries.
#[tauri::command]
pub fn begin_update(webview: Webview) -> ResourceId {
    webview.resources_table().add(Download::default())
}

#[tauri::command]
pub async fn download_update(
    webview: Webview,
    rid: ResourceId,
    update: ResourceId,
    progress: Channel<(usize, Option<u64>)>,
) -> Result<()> {
    let attempt = webview
        .resources_table()
        .get::<Download>(rid)
        .map_err(|e| e.to_string())?;
    let update = webview
        .resources_table()
        .get::<Update>(update)
        .map_err(|e| e.to_string())?;
    let mut done = 0;
    attempt
        .receive(update.download(
            |chunk, total| {
                done += chunk;
                let _ = progress.send((done, total));
            },
            || {},
        ))
        .await
}

#[tauri::command]
pub async fn install_update(webview: Webview, rid: ResourceId, update: ResourceId) -> Result<()> {
    let attempt = webview
        .resources_table()
        .take::<Download>(rid)
        .map_err(|e| e.to_string())?;
    let update = webview
        .resources_table()
        .get::<Update>(update)
        .map_err(|e| e.to_string())?;
    let bytes = attempt
        .bytes
        .lock()
        .unwrap()
        .take()
        .ok_or("Update has not finished downloading")?;
    update.install(bytes).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::ResourceTable;

    #[tokio::test]
    async fn cancelling_drops_the_transfer_and_leaves_retry_independent() {
        let mut table = ResourceTable::default();
        let rid = table.add(Download::default());
        let attempt = table.get::<Download>(rid).unwrap();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let mut transfer = Box::pin(attempt.receive(async { Ok(receiver.await.unwrap()) }));
        assert!(futures_util::poll!(&mut transfer).is_pending());
        table.close(rid).unwrap();
        assert!(matches!(
            futures_util::poll!(&mut transfer),
            std::task::Poll::Ready(Err(_))
        ));
        assert!(sender.is_closed());
        assert!(table.take::<Download>(rid).is_err());

        let retry = table.add(Download::default());
        let next = table.get::<Download>(retry).unwrap();
        next.receive(async { Ok(vec![42]) }).await.unwrap();
        assert_eq!(next.bytes.lock().unwrap().take(), Some(vec![42]));
    }

    #[tokio::test]
    async fn closing_after_download_releases_bytes_before_install() {
        let mut table = ResourceTable::default();
        let rid = table.add(Download::default());
        let attempt = table.get::<Download>(rid).unwrap();
        let weak = Arc::downgrade(&attempt);
        attempt.receive(async { Ok(vec![42]) }).await.unwrap();
        drop(attempt);
        table.close(rid).unwrap();
        assert!(weak.upgrade().is_none());
    }
}
