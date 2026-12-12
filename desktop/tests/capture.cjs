// Run after build:electron with fake OS APIs.
const assert = require("node:assert/strict");
const Module = require("node:module");
const handlers = new Map();
let focused = true, allowed = false, reads = 0;
const frame = {};
const event = { sender: { id: 1, mainFrame: frame }, senderFrame: frame };
const fake = {
  ipcMain: { handle: (key, fn) => handlers.set(key, fn) },
  BrowserWindow: { fromWebContents: () => ({ isFocused: () => focused }) },
  dialog: { showMessageBox: async () => ({ response: allowed ? 1 : 0 }) },
  clipboard: { readText: () => { reads++; return "sample"; } },
};
const load = Module._load;
Module._load = function (name, ...args) { return name === "electron" ? fake : load.call(this, name, ...args); };
require("../dist-electron/capture.js").registerCapture();
Module._load = load;
(async () => {
  const read = handlers.get("animus:capture");
  assert.equal(await read(event, "clipboard"), null);
  assert.equal(reads, 0);
  allowed = true;
  assert.equal((await read(event, "clipboard")).text, "sample");
  focused = false;
  await assert.rejects(read(event, "clipboard"));
  focused = true;
  await assert.rejects(read({ ...event, senderFrame: {} }, "clipboard"));
  assert.throws(() => handlers.get("animus:capture-attach")(event, "invalid"), /expired/);
  assert.equal(reads, 1);
  console.log("Consent, focus, subframe and ticket checks passed");
})();
