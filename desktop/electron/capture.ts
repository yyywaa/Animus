import { BrowserWindow, clipboard, desktopCapturer, dialog, ipcMain, powerMonitor } from "electron";
import { randomUUID } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

function foreground(event: Electron.IpcMainInvokeEvent) {
  const owner = BrowserWindow.fromWebContents(event.sender);
  if (!owner?.isFocused() || event.senderFrame !== event.sender.mainFrame) {
    throw new Error("Only the focused Animus window can request a snapshot");
  }
  return owner;
}

export function registerCapture() {
  const pending = new Map<number, { ticket: string; png: Buffer }>();
  ipcMain.handle("animus:capture-forget", event => { pending.delete(event.sender.id); });
  ipcMain.handle("animus:capture-attach", (event, ticket: string) => {
    foreground(event);
    const current = pending.get(event.sender.id);
    if (!current || current.ticket !== ticket) throw new Error("Preview expired");
    pending.delete(event.sender.id);
    const directory = fs.mkdtempSync(path.join(os.tmpdir(), "animus-view-"));
    const file = path.join(directory, "snapshot.png");
    fs.writeFileSync(file, current.png, { mode: 0o600, flag: "wx" });
    const remove = () => {
      try { fs.unlinkSync(file); fs.rmdirSync(directory); } catch { /* Already removed */ }
    };
    const timer = setTimeout(remove, 15 * 60_000);
    timer.unref();
    event.sender.once("destroyed", remove);
    return file;
  });
  ipcMain.handle("animus:capture", async (event, type: string) => {
    const owner = foreground(event);
    const id = event.sender.id;
    pending.delete(id);
    const purpose: Record<string, string> = {
      clipboard: "Read up to 8,000 characters from the clipboard?",
      screen: "Capture a screen for one preview?",
      window: "Show window names and capture a selected application?",
      status: "Read system idle state, time and battery status?",
    };
    if (!Object.hasOwn(purpose, type)) throw new Error("Unknown snapshot type");
    const permission = await dialog.showMessageBox(owner, {
      message: purpose[type]!, detail: "The selected content will be visible in the Animus preview. Nothing is sent until you confirm.",
      buttons: ["Cancel", "Preview once"], defaultId: 0, cancelId: 0,
    });
    if (permission.response !== 1) return null;
    if (type === "clipboard") return { text: clipboard.readText().slice(0, 8000) };
    if (type === "status") return {
      text: JSON.stringify({ state: powerMonitor.getSystemIdleState(120),
        idleSeconds: powerMonitor.getSystemIdleTime(), onBattery: powerMonitor.isOnBatteryPower(),
        time: new Date().toISOString() }, null, 2),
    };
    const kind = type === "screen" ? "screen" : "window";
    const options = await desktopCapturer.getSources({ types: [kind], thumbnailSize: { width: 0, height: 0 } });
    const sources = options.filter(s => s.id !== owner.getMediaSourceId());
    if (!sources.length) throw new Error("No sources available. Check screen recording permissions.");
    let index = 0;
    while (index < sources.length) {
      const page = sources.slice(index, index + 5);
      const buttons = ["Cancel", ...page.map(s => s.name.slice(0, 70))];
      if (index + page.length < sources.length) buttons.push("More…");
      const choice = await dialog.showMessageBox(owner, {
        message: "Select a source", buttons, defaultId: 0, cancelId: 0,
      });
      if (!choice.response) return null;
      const source = page[choice.response - 1];
      if (!source) { index += page.length; continue; }
      const shots = await desktopCapturer.getSources({ types: [kind], thumbnailSize: { width: 1440, height: 900 } });
      const image = shots.find(s => s.id === source.id && s.name === source.name)?.thumbnail;
      if (!image || image.isEmpty()) throw new Error("Capture unavailable. Check screen recording permissions.");
      const ticket = randomUUID();
      pending.set(id, { ticket, png: image.toPNG() });
      setTimeout(() => { if (pending.get(id)?.ticket === ticket) pending.delete(id); }, 300_000).unref();
      return { text: source.name, preview: image.toDataURL(), ticket };
    }
    return null;
  });
}
