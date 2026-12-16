// Build electron first. Only simulated sources are used.
const assert = require("node:assert/strict");
const Module = require("node:module");
const { PassThrough } = require("node:stream");
const { once, EventEmitter } = require("node:events");
const handlers = new Map();
let focused = true,
  reads = 0,
  release;
const prompts = [];
const powerMonitor = Object.assign(new EventEmitter(), { getSystemIdleState: () => "active" });
const frame = {};
const event = { sender: { mainFrame: frame }, senderFrame: frame };
const win = { isFocused: () => focused, isDestroyed: () => false, getMediaSourceId: () => "animus" };
const fake = {
  ipcMain: { handle: (key, fn) => handlers.set(key, fn) },
  BrowserWindow: { fromWebContents: () => win, getAllWindows: () => [] },
  dialog: { showMessageBox: async () => ({ response: prompts.shift() ?? 0 }) },
  clipboard: {
    readText: () => {
      reads++;
      return "private test data";
    },
  },
  powerMonitor,
  nativeImage: { createFromPath: () => ({ resize() {} }) },
  Tray: class {
    setToolTip() {}
    setTitle() {}
    setContextMenu() {}
    destroy() {}
  },
  Menu: { buildFromTemplate: () => ({}) },
  desktopCapturer: {
    getSources: async ({ thumbnailSize }) => {
      const source = { name: "Shared window", id: "window:1" };
      if (!thumbnailSize.width) return [source];
      await new Promise((resolve) => {
        release = resolve;
      });
      return [{ ...source, thumbnail: { isEmpty: () => false, toJPEG: () => Buffer.from("pixels") } }];
    },
  },
};
const load = Module._load;
Module._load = function (name, ...args) {
  return name === "electron" ? fake : load.call(this, name, ...args);
};
const child = { stdin: new PassThrough(), stdout: new PassThrough() };
const stop = require("../dist-electron/capture.js").registerCapture(child, async () => [
  { character_uuid: "actor", display_name: "Cloudra" },
  { character_uuid: "other", display_name: "Cloudra" },
]);
Module._load = load;
const manage = handlers.get("animus:sharing");
const clip = "device.clipboard",
  shot = "device.screenshot";
const change = (action, tool = clip) => manage(event, action, "actor", tool);
let counter = 0;
async function request(actor = "actor", name = clip) {
  const id = String(counter++);
  const reply = once(child.stdin, "data");
  child.stdout.write("animus.desktop " + JSON.stringify({ actor, name, id }) + "\n");
  const res = JSON.parse((await reply)[0].toString());
  assert.equal(res.id, id);
  return res;
}
(async () => {
  child.stdout.write("animus.desktop ready\n");
  assert.equal((await change("state")).connected, true);
  focused = false;
  await assert.rejects(change("grant"), /Focus/);
  focused = true;
  await assert.rejects(manage({ ...event, senderFrame: {} }, "grant", "actor", clip), /Invalid/);
  await change("grant"); // cancelled
  assert.ok((await request()).error);
  prompts.push(1);
  await change("grant");
  assert.ok((await request("other")).error);
  assert.ok((await request("actor", shot)).error);
  assert.equal(reads, 0);
  focused = false; // normal background calls require no new prompt
  assert.equal((await request()).result.text, "private test data");
  focused = true;
  powerMonitor.emit("lock-screen");
  assert.ok((await request()).error);
  assert.equal(reads, 1);
  prompts.push(1);
  await change("resume");
  await change("revoke");
  assert.ok((await request()).error);
  assert.equal(reads, 1);
  prompts.push(1, 1, 1);
  await change("grant", shot);
  const pending = request("actor", shot);
  await change("pause");
  release();
  assert.ok((await pending).error);
  prompts.push(1);
  await change("resume");
  const allowed = request("actor", shot);
  release();
  assert.equal((await allowed).result.__animus_media.mime_type, "image/jpeg");
  stop();
  const state = await change("state");
  assert.equal(state.grants.length, 0);
  assert.equal(JSON.stringify(state.log).includes("private test data"), false);
  assert.equal(JSON.stringify(state.log).includes("base64"), false);
  assert.ok((await request("actor", shot)).error);
  console.log(
    "Sharing consent, actor isolation, pause, cancellation, sideband image and metadata-only log passed",
  );
})().catch((e) => {
  console.error(e);
  process.exitCode = 1;
});
