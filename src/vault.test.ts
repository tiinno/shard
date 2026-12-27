import assert from "node:assert/strict";
import { test } from "node:test";
import {
  MIN_MASTER_CHARACTERS,
  VAULT_LOCKED,
  VAULT_SETUP_REQUIRED,
  VaultGate,
  VaultPromptCancelled,
  unlockVault,
  validateVaultSetup,
  vaultPromptFor,
  vaultUnlockError,
} from "./vault.ts";

const settle = async () => {
  await Promise.resolve();
  await Promise.resolve();
};

test("recognizes only exact vault errors", () => {
  assert.equal(vaultPromptFor(VAULT_SETUP_REQUIRED), "setup");
  assert.equal(vaultPromptFor(new Error(VAULT_LOCKED)), "unlock");
  assert.equal(vaultPromptFor(`prefix ${VAULT_LOCKED}`), null);
  assert.equal(vaultPromptFor({ message: VAULT_LOCKED }), null);
  assert.equal(vaultPromptFor("some other error"), null);
});

test("shares one prompt across concurrent calls and retries each once", async () => {
  const gate = new VaultGate();
  const attempts = new Map<string, number>();
  const call = async (command: string) => {
    const attempt = (attempts.get(command) ?? 0) + 1;
    attempts.set(command, attempt);
    if (attempt === 1) throw VAULT_LOCKED;
    return `${command}-done`;
  };

  const first = gate.invoke<string>("schemas", undefined, call);
  const second = gate.invoke<string>("tables", undefined, call);
  await settle();

  assert.equal(gate.getSnapshot(), "unlock");
  gate.complete();
  assert.deepEqual(await Promise.all([first, second]), ["schemas-done", "tables-done"]);
  assert.deepEqual(Object.fromEntries(attempts), { schemas: 2, tables: 2 });
  assert.equal(gate.getSnapshot(), null);
});

test("setup takes precedence when concurrent errors disagree", async () => {
  const gate = new VaultGate();
  let unlocked = false;
  const locked = gate.invoke("one", undefined, async () => {
    if (!unlocked) throw VAULT_LOCKED;
  });
  const setup = gate.invoke("two", undefined, async () => {
    if (!unlocked) throw VAULT_SETUP_REQUIRED;
  });
  await settle();

  assert.equal(gate.getSnapshot(), "setup");
  unlocked = true;
  gate.complete();
  await Promise.all([locked, setup]);
});

test("a call that needs a new vault after a reset prompts for setup", async () => {
  const gate = new VaultGate();
  const errors = [VAULT_LOCKED, VAULT_SETUP_REQUIRED];
  const saved = gate.invoke<string>("update_connection", undefined, (async () => {
    const error = errors.shift();
    if (error) throw error;
    return "saved";
  }) as Parameters<VaultGate["invoke"]>[2]);
  await settle();
  assert.equal(gate.getSnapshot(), "unlock");
  gate.complete();
  await new Promise((done) => setTimeout(done));
  assert.equal(gate.getSnapshot(), "setup");
  gate.complete();
  assert.equal(await saved, "saved");
});

test("cancel rejects every waiter without retrying", async () => {
  const gate = new VaultGate();
  let attempts = 0;
  const call = async () => {
    attempts += 1;
    throw VAULT_LOCKED;
  };
  const first = gate.invoke("schemas", undefined, call);
  const second = gate.invoke("tables", undefined, call);
  const firstRejected = assert.rejects(first, VaultPromptCancelled);
  const secondRejected = assert.rejects(second, VaultPromptCancelled);
  await settle();

  gate.cancel();
  await Promise.all([firstRejected, secondRejected]);
  assert.equal(attempts, 2);
  assert.equal(gate.getSnapshot(), null);
});

test("validates setup length by Unicode characters and confirmation", () => {
  assert.equal(validateVaultSetup("short", "short"), `Use at least ${MIN_MASTER_CHARACTERS} characters.`);
  const unicodeMaster = "🔐".repeat(MIN_MASTER_CHARACTERS);
  assert.equal(validateVaultSetup(unicodeMaster, unicodeMaster), null);
  assert.equal(validateVaultSetup("a".repeat(MIN_MASTER_CHARACTERS), "different value"), "The passwords do not match.");
});

test("unlock command creates only during setup and forwards failures", async () => {
  const calls: { command: string; args?: Record<string, unknown> }[] = [];
  const call = async (command: string, args?: Record<string, unknown>) => {
    calls.push({ command, args });
  };

  await unlockVault("setup", "synthetic setup master", call);
  await unlockVault("unlock", "synthetic unlock master", call);
  assert.deepEqual(calls, [
    { command: "unlock_vault", args: { master: "synthetic setup master", create: true } },
    { command: "unlock_vault", args: { master: "synthetic unlock master", create: false } },
  ]);

  await assert.rejects(
    unlockVault("unlock", "synthetic wrong master", async () => {
      throw "invalid master password or vault is damaged";
    }),
    /invalid master password/,
  );
  assert.equal(
    vaultUnlockError(new Error("invalid master password or vault is damaged")),
    "The master password was not accepted, or the password vault is damaged.",
  );
});
