import { Channel, invoke, Resource } from "@tauri-apps/api/core";

export async function installUpdate(
  update: number,
  signal: AbortSignal,
  onProgress: (done: number, total?: number) => void,
  onInstalling: () => void,
) {
  const attempt = new Resource(await invoke<number>("begin_update"));
  const cancel = () => attempt.close().catch(() => {});
  if (signal.aborted) return cancel();
  signal.addEventListener("abort", cancel, { once: true });
  const progress = new Channel<[number, number | null]>();
  progress.onmessage = ([done, total]) => onProgress(done, total ?? undefined);
  const args = { rid: attempt.rid, update };
  try {
    await invoke("download_update", { ...args, progress });
  } catch (error) {
    if (signal.aborted) return;
    await cancel();
    throw error;
  } finally {
    signal.removeEventListener("abort", cancel);
    progress.onmessage = () => {};
  }
  if (signal.aborted) return;
  onInstalling();
  await invoke("install_update", args);
  await invoke("restart");
}
