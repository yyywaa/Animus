// Test-only Electron entry. Keep the production window, preload and IPC.
const { app } = require("electron");
app.setName("Animus");
require("../dist-electron/main.js");
