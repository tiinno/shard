import { confirm } from "@tauri-apps/plugin-dialog";
import { FormEvent, useEffect, useState, useSyncExternalStore } from "react";
import { Modal } from "./Modal";
import { MIN_MASTER_CHARACTERS, resetVault, unlockVault, validateVaultSetup, vaultGate, vaultUnlockError } from "./vault";

export function VaultDialog() {
  const mode = useSyncExternalStore(vaultGate.subscribe, vaultGate.getSnapshot);
  const [master, setMaster] = useState("");
  const [confirmation, setConfirmation] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    setMaster("");
    setConfirmation("");
    setError("");
    setBusy(false);
  }, [mode]);

  if (!mode) return null;

  const setup = mode === "setup";
  const close = () => {
    if (!busy) vaultGate.cancel();
  };
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (setup) {
      const validationError = validateVaultSetup(master, confirmation);
      if (validationError) {
        setError(validationError);
        return;
      }
    }

    setBusy(true);
    setError("");
    try {
      await unlockVault(mode, master);
      setMaster("");
      setConfirmation("");
      vaultGate.complete();
    } catch (cause) {
      setMaster("");
      setConfirmation("");
      setError(vaultUnlockError(cause));
    } finally {
      setBusy(false);
    }
  };

  const reset = async () => {
    setError("");
    try {
      const ok = await confirm("Reset the password vault? You will have to enter every saved database password again. Your connections stay.", {
        title: "Reset password vault",
        kind: "warning",
      });
      if (!ok) return;
      setBusy(true);
      await resetVault();
      vaultGate.complete();
    } catch (cause) {
      setError(vaultUnlockError(cause));
    } finally {
      setBusy(false);
    }
  };

  const helpId = "vault-master-help";
  const errorId = error ? "vault-error" : undefined;
  return (
    <Modal title={setup ? "Set up password vault" : "Unlock password vault"} onClose={close}>
      <form className="vault-form" onSubmit={submit}>
        <p className="modal-copy">
          {setup
            ? "Create a master password to encrypt saved database passwords on this device. It cannot be recovered if you forget it."
            : "Enter the master password to access saved database passwords for this session."}
        </p>
        <label htmlFor="vault-master">
          Master password
          <input
            id="vault-master"
            type="password"
            autoFocus
            autoComplete={setup ? "new-password" : "current-password"}
            value={master}
            aria-describedby={[helpId, errorId].filter(Boolean).join(" ")}
            aria-invalid={!!error}
            onChange={(event) => {
              setMaster(event.target.value);
              setError("");
            }}
          />
          <span id={helpId} className="muted small">
            {setup ? `Use at least ${MIN_MASTER_CHARACTERS} characters.` : "The password is kept only for this app session."}
          </span>
        </label>
        {setup && (
          <label htmlFor="vault-confirm">
            Confirm master password
            <input
              id="vault-confirm"
              type="password"
              autoComplete="new-password"
              value={confirmation}
              aria-describedby={errorId}
              aria-invalid={!!error}
              onChange={(event) => {
                setConfirmation(event.target.value);
                setError("");
              }}
            />
          </label>
        )}
        {error && (
          <div id="vault-error" className="error" role="alert">
            {error}
          </div>
        )}
        <div className="actions">
          {!setup && (
            <button type="button" className="link reset" disabled={busy} onClick={reset}>
              Forgot it? Reset vault…
            </button>
          )}
          <button type="button" disabled={busy} onClick={close}>
            Cancel
          </button>
          <button className="primary" type="submit" disabled={busy || !master || (setup && !confirmation)}>
            {busy ? (setup ? "Creating…" : "Unlocking…") : setup ? "Create vault" : "Unlock"}
          </button>
        </div>
      </form>
    </Modal>
  );
}
