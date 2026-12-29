// Test-only Electron entry. Keep the production window, preload, IPC and Rust child.
const { app, dialog, desktopCapturer } = require("electron");
const childProcess = require("node:child_process");
const { randomUUID } = require("node:crypto");
app.setName("Animus");
global.dialogAnswers = [];
dialog.showMessageBox = async (_, { buttons }) => {
  const response = buttons.indexOf(global.dialogAnswers.shift() ?? "允许");
  if (response < 0) throw new Error("Unexpected dialog");
  return { response };
};
desktopCapturer.getSources = async ({ types: [type] }) => [{ id: type + ":123", name: "Test " + type }];

// Feed a scoped activity request into the same pipe as the node, without a model call.
const spawn = childProcess.spawn;
childProcess.spawn = function (...args) {
  const child = spawn(...args);
  if (args[1]?.includes("--desktop-stdio")) {
    global.testActivity = actor => {
      const req = { id: randomUUID(), actor, name: "device.activity" };
      child.stdout.emit("data", Buffer.from("animus.desktop " + JSON.stringify(req) + "\n"));
    };
  }
  return child;
};
require("../dist-electron/main.js");
