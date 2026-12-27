import { invoke } from "@tauri-apps/api/core";

export const VAULT_SETUP_REQUIRED = "VAULT_SETUP_REQUIRED";
export const VAULT_LOCKED = "VAULT_LOCKED";

export type VaultPrompt = "setup" | "unlock";
export const MIN_MASTER_CHARACTERS = 12;
type Invoke = <T>(command: string, args?: Record<string, unknown>) => Promise<T>;
type Pending = {
  mode: VaultPrompt;
  promise: Promise<void>;
  resolve: () => void;
  reject: (reason: Error) => void;
};

export class VaultPromptCancelled extends Error {
  constructor() {
    super("Password vault prompt cancelled");
    this.name = "VaultPromptCancelled";
  }
}

/** Turns exact vault errors into one shared prompt, then replays each waiting IPC call. */
export class VaultGate {
  private pending: Pending | undefined;
  private readonly listeners = new Set<() => void>();

  readonly getSnapshot = (): VaultPrompt | null => this.pending?.mode ?? null;

  readonly subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  async invoke<T>(command: string, args: Record<string, unknown> | undefined, call: Invoke): Promise<T> {
    try {
      return await call<T>(command, args);
    } catch (error) {
      const mode = vaultPromptFor(error);
      if (!mode) throw error;
      await this.request(mode);
      // Through the gate again: after a reset, saving a password still needs a new vault.
      return this.invoke<T>(command, args, call);
    }
  }

  complete() {
    const pending = this.pending;
    if (!pending) return;
    this.pending = undefined;
    this.emit();
    pending.resolve();
  }

  cancel() {
    const pending = this.pending;
    if (!pending) return;
    this.pending = undefined;
    this.emit();
    pending.reject(new VaultPromptCancelled());
  }

  private request(mode: VaultPrompt) {
    if (this.pending) {
      // Setup is the stronger requirement and must use create=true for every waiting caller.
      if (mode === "setup" && this.pending.mode !== "setup") {
        this.pending.mode = mode;
        this.emit();
      }
      return this.pending.promise;
    }

    let resolve!: () => void;
    let reject!: (reason: Error) => void;
    const promise = new Promise<void>((onResolve, onReject) => {
      resolve = onResolve;
      reject = onReject;
    });
    this.pending = { mode, promise, resolve, reject };
    this.emit();
    return promise;
  }

  private emit() {
    for (const listener of this.listeners) listener();
  }
}

const errorMessage = (error: unknown) => (typeof error === "string" ? error : error instanceof Error ? error.message : String(error));

export function vaultPromptFor(error: unknown): VaultPrompt | null {
  const message = errorMessage(error);
  if (message === VAULT_SETUP_REQUIRED) return "setup";
  if (message === VAULT_LOCKED) return "unlock";
  return null;
}

export function validateVaultSetup(master: string, confirmation: string): string | null {
  if (Array.from(master).length < MIN_MASTER_CHARACTERS) return `Use at least ${MIN_MASTER_CHARACTERS} characters.`;
  if (master !== confirmation) return "The passwords do not match.";
  return null;
}

export function vaultUnlockError(error: unknown) {
  const message = errorMessage(error);
  return message === "invalid master password or vault is damaged"
    ? "The master password was not accepted, or the password vault is damaged."
    : message;
}

export const vaultGate = new VaultGate();

export const vaultInvoke = <T>(command: string, args?: Record<string, unknown>) => vaultGate.invoke<T>(command, args, invoke);

/** Bypasses the gate so a failed password leaves the current prompt open. */
export const unlockVault = (mode: VaultPrompt, master: string, call: Invoke = invoke) =>
  call<void>("unlock_vault", { master, create: mode === "setup" });

export const resetVault = () => invoke<void>("reset_vault");
