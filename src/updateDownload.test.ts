import assert from "node:assert/strict";
import { afterEach, beforeEach, test } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { installUpdate } from "./updateDownload.ts";

beforeEach(() => {
  globalThis.window = { crypto: globalThis.crypto };
});

afterEach(() => {
  clearMocks();
  delete globalThis.window;
});

test("cancel releases only the pending download, even if it completes after a retry", async () => {
  const started = Promise.withResolvers<void>();
  const pending = Promise.withResolvers<void>();
  const calls: string[] = [];
  let rid = 0;
  mockIPC((cmd, args) => {
    if (cmd === "begin_update") return ++rid;
    calls.push([cmd, args?.rid].filter(Boolean).join(" "));
    if (cmd === "download_update" && args.rid === 1) {
      started.resolve();
      return pending.promise;
    }
  });
  const first = new AbortController();
  const download = installUpdate(10, first.signal, assert.fail, assert.fail);
  await started.promise;
  first.abort();
  await installUpdate(10, new AbortController().signal, assert.fail, () => calls.push("installing"));
  pending.resolve();
  await download;
  assert.deepEqual(calls, [
    "download_update 1",
    "plugin:resources|close 1",
    "download_update 2",
    "installing",
    "install_update 2",
    "restart",
  ]);
});

test("cancel before the resource arrives never starts a transfer", async () => {
  const calls: string[] = [];
  mockIPC((cmd) => {
    calls.push(cmd);
    return 1;
  });
  const controller = new AbortController();
  const download = installUpdate(10, controller.signal, assert.fail, assert.fail);
  controller.abort();
  await download;
  assert.deepEqual(calls, ["begin_update", "plugin:resources|close"]);
});

test("failed downloads release their resource and report the error", async () => {
  const calls: string[] = [];
  mockIPC((cmd) => {
    calls.push(cmd);
    if (cmd === "download_update") throw new Error("download failed");
    return 1;
  });
  await assert.rejects(installUpdate(10, new AbortController().signal, assert.fail, assert.fail), /download failed/);
  assert.deepEqual(calls, ["begin_update", "download_update", "plugin:resources|close"]);
});
