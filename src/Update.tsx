import { check, Update } from "@tauri-apps/plugin-updater";
import { useEffect, useRef, useState } from "react";
import { Modal } from "./Modal";
import { installUpdate } from "./updateDownload";

type Phase = { state: "ask" } | { state: "downloading"; done: number; total?: number } | { state: "installing" } | { state: "error"; message: string };

/** Looks for a newer release once, at launch. Shows nothing when there is none or GitHub cannot be reached. */
export function UpdateButton({ uncommitted }: { uncommitted: number }) {
  const [update, setUpdate] = useState<Update | null>(null);
  const [open, setOpen] = useState(false);
  useEffect(() => {
    check().then(setUpdate, () => {});
  }, []);
  if (!update) return null;
  return (
    <>
      <button className="update" onClick={() => setOpen(true)}>
        Update to {update.version}
      </button>
      {open && <UpdateDialog update={update} uncommitted={uncommitted} onClose={() => setOpen(false)} />}
    </>
  );
}

function UpdateDialog({ update, uncommitted, onClose }: { update: Update; uncommitted: number; onClose: () => void }) {
  const [phase, setPhase] = useState<Phase>({ state: "ask" });
  const download = useRef<AbortController | null>(null);
  const close = () => {
    download.current?.abort();
    onClose();
  };

  const install = async () => {
    const controller = new AbortController();
    download.current = controller;
    setPhase({ state: "downloading", done: 0 });
    try {
      await installUpdate(
        update.rid,
        controller.signal,
        (done, total) => setPhase({ state: "downloading", done, total }),
        () => setPhase({ state: "installing" }),
      );
    } catch (e) {
      setPhase({ state: "error", message: String(e) });
    }
  };

  const installing = phase.state === "installing";
  const busy = installing || phase.state === "downloading";
  return (
    <Modal title={`Update to Shard ${update.version}`} onClose={installing ? () => {} : close}>
      {update.body && <pre className="release-notes">{update.body}</pre>}
      <p className="modal-copy">
        You have {update.currentVersion}. Shard restarts to finish, which closes every tab: copy any SQL you want to keep.
      </p>
      {uncommitted > 0 && <p className="modal-copy prod-text">{uncommitted} uncommitted statement(s) will be rolled back.</p>}
      {busy && (
        <div className="job" role="status">
          <progress max={(phase.state === "downloading" && phase.total) || 1} value={phase.state === "downloading" ? (phase.total ? phase.done : 0) : 1} />
          <span className="muted small">{installing ? "Installing…" : "Downloading…"}</span>
        </div>
      )}
      {phase.state === "error" && (
        <pre className="error">
          ✗ {phase.message}
          {"\n"}You can also download it from https://github.com/tiinno/shard/releases
        </pre>
      )}
      <div className="actions">
        <button disabled={installing} onClick={close}>
          {phase.state === "downloading" ? "Cancel" : "Later"}
        </button>
        <button className="primary" disabled={busy} onClick={install}>
          {phase.state === "error" ? "Try again" : "Install and restart"}
        </button>
      </div>
    </Modal>
  );
}
