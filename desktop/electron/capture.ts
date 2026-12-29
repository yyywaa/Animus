import {
  app,
  BrowserWindow,
  clipboard,
  desktopCapturer,
  dialog,
  ipcMain,
  Menu,
  nativeImage,
  powerMonitor,
  Tray,
} from "electron";
import { execFile, type ChildProcess } from "node:child_process";
import { createInterface } from "node:readline";
import { promisify } from "node:util";
import fs from "node:fs";
import path from "node:path";

const names = {
  "device.activity": "空闲时间与电源状态",
  "device.foreground": "前台应用与窗口标题",
  "device.clipboard": "剪贴板文字",
  "device.screenshot": "指定窗口或屏幕截图",
};
type Tool = keyof typeof names;
type Source = { type: "screen" | "window"; id: string; name: string };
type Grant = { actor: string; label: string; tool: Tool; source?: Source };
type Character = { character_uuid: string; display_name: string };
const run = promisify(execFile);

async function selectSource(win: BrowserWindow): Promise<Source | undefined> {
  const { response } = await dialog.showMessageBox(win, {
    message: "选择共享范围",
    buttons: ["取消", "一个窗口", "一块屏幕"],
    defaultId: 0,
    cancelId: 0,
  });
  if (!response) return;
  const type = response === 1 ? "window" : "screen";
  const sources = (
    await desktopCapturer.getSources({ types: [type], thumbnailSize: { width: 0, height: 0 } })
  ).filter((s) => s.id !== win.getMediaSourceId());
  if (!sources.length) throw new Error("没有可用来源，请检查系统录屏权限。");
  for (let i = 0; i < sources.length; i += 5) {
    const page = sources.slice(i, i + 5);
    const buttons = ["取消", ...page.map((s) => s.name.slice(0, 80) || s.id)];
    if (i + 5 < sources.length) buttons.push("下一页");
    const choice = await dialog.showMessageBox(win, {
      message: "仅共享所选来源",
      buttons,
      defaultId: 0,
      cancelId: 0,
    });
    if (!choice.response) return;
    const source = page[choice.response - 1];
    if (source) return { type, id: source.id, name: source.name };
  }
}

async function observe(grant: Grant) {
  switch (grant.tool) {
    case "device.activity":
      return {
        state: powerMonitor.getSystemIdleState(120),
        idleSeconds: powerMonitor.getSystemIdleTime(),
        onBattery: powerMonitor.isOnBatteryPower(),
        time: new Date().toISOString(),
      };
    case "device.clipboard":
      return { text: clipboard.readText().slice(0, 8000) };
    case "device.foreground": {
      if (process.platform !== "darwin") throw new Error("unsupported platform");
      const { stdout } = await run(
        "/usr/bin/osascript",
        [
          "-l",
          "JavaScript",
          "-e",
          `
        const front = Application("System Events").applicationProcesses.whose({frontmost:true})()[0];
        const app = front.name();
        let title = null;
        try { title = front.windows[0].name(); } catch (_) {}
        JSON.stringify({app, title});
      `,
        ],
        { timeout: 4000 },
      );
      return JSON.parse(stdout);
    }
    case "device.screenshot": {
      const source = grant.source!;
      const sources = await desktopCapturer.getSources({
        types: [source.type],
        thumbnailSize: { width: 1440, height: 900 },
      });
      const image = sources.find((s) => s.id === source.id && s.name === source.name)?.thumbnail;
      if (!image || image.isEmpty()) throw new Error("source unavailable");
      const jpeg = image.toJPEG(82);
      return {
        attached: true,
        __animus_media: {
          kind: "image",
          mime_type: "image/jpeg",
          bytes: jpeg.length,
          source_path: "desktop://snapshot",
          data_url: "data:image/jpeg;base64," + jpeg.toString("base64"),
        },
      };
    }
  }
}

// Remember selections locally. Reading always requires confirmation in this window.
export function registerCapture(child: ChildProcess | null, characters: () => Promise<Character[]>) {
  const grants = new Map<string, Grant>();
  const file = path.join(app.getPath("userData"), "sharing.json");
  if (child && fs.existsSync(file)) {
    try {
      const saved: Grant[] = JSON.parse(fs.readFileSync(file, "utf8"));
      for (const g of saved) {
        if (g.actor && Object.hasOwn(names, g.tool)) grants.set(g.actor + ":" + g.tool, g);
      }
    } catch (error) {
      grants.clear();
      console.warn("Cannot load desktop sharing settings", error);
    }
  }
  function saveSelections() {
    if (!grants.size) return fs.rmSync(file, { force: true });
    fs.writeFileSync(file + ".tmp", JSON.stringify([...grants.values()]), { mode: 0o600 });
    fs.renameSync(file + ".tmp", file);
  }
  const log: { actor: string; tool: Tool; time: number; status: string }[] = [];
  let connected = false;
  let paused = grants.size > 0;
  let generation = 0;
  let tray: Tray | undefined;
  const state = () => ({ connected, paused, grants: [...grants.values()], log });
  function notify() {
    for (const win of BrowserWindow.getAllWindows()) win.webContents.send("animus:sharing-changed", state());
  }
  function update() {
    generation++;
    if (!grants.size) {
      paused = false;
      tray?.destroy();
      tray = undefined;
    } else if (tray) {
      const title = paused ? "共享已暂停" : "正在共享环境";
      tray.setToolTip("Animus · " + title);
      if (process.platform === "darwin") tray.setTitle(title);
      tray.setContextMenu(
        Menu.buildFromTemplate([
          { label: title, enabled: false },
          ...[...grants.values()].map((g) => ({ label: g.label + " · " + names[g.tool], enabled: false })),
          ...(!paused ? [{ label: "暂停全部", click: pause }] : []),
          { label: "停止全部共享", click: stop },
        ]),
      );
    }
    notify();
  }
  function stop() {
    grants.clear();
    update();
    saveSelections();
  }
  function pause() {
    paused = grants.size > 0;
    update();
  }
  powerMonitor.on("lock-screen", pause);
  powerMonitor.on("suspend", pause);

  ipcMain.handle("animus:sharing", async (event, action: string, actor: string, tool: Tool) => {
    const win = BrowserWindow.fromWebContents(event.sender);
    if (!win || event.senderFrame !== event.sender.mainFrame) throw new Error("Invalid sharing window");
    if (action === "state") return state();
    if (!win.isFocused()) throw new Error("Focus Animus to change sharing");
    const key = actor + ":" + tool;
    if (action === "stop") stop();
    else if (action === "pause") pause();
    else if (action === "revoke") {
      grants.delete(key);
      update();
      saveSelections();
    } else if (action === "grant" || action === "resume") {
      if (!connected) throw new Error("Desktop node unavailable");
      const version = generation;
      let grant: Grant | undefined;
      if (action === "grant") {
        if (
          typeof tool !== "string" ||
          !Object.hasOwn(names, tool) ||
          !actor ||
          (tool === "device.foreground" && process.platform !== "darwin")
        )
          throw new Error("Invalid grant");
        const character = (await characters()).find((c) => c.character_uuid === actor);
        if (!character) throw new Error("Unknown character");
        grant = { actor, label: character.display_name, tool };
        if (tool === "device.screenshot") {
          grant.source = await selectSource(win);
          if (!grant.source) return state();
        }
      }
      const entries = grant ? [grant] : [...grants.values()];
      const { response } = await dialog.showMessageBox(win, {
        message: grant ? "允许角色按需读取本机环境？" : "恢复本机环境共享？",
        detail:
          entries
            .map(
              (g) =>
                g.label + " (" + g.actor + ") · " + names[g.tool] + (g.source ? " · " + g.source.name : ""),
            )
            .join("\n") +
          "\n\n本机会记住所选范围。关闭窗口后暂停，下次需确认恢复。角色可在后台或通过已授权设备读取，无需逐次确认。内容可能发送给模型，文字可能进入历史与同步。请勿共享含密码或他人隐私的内容。",
        buttons: ["取消", "允许"],
        defaultId: 0,
        cancelId: 0,
      });
      if (response === 1 && version === generation && !win.isDestroyed() && connected) {
        if (!tray)
          tray = new Tray(
            nativeImage
              .createFromPath(path.resolve(__dirname, "../assets/icon.png"))
              .resize({ width: 18, height: 18 }),
          );
        if (grant) grants.set(key, grant);
        else paused = false;
        update();
        if (grant) saveSelections();
      }
    }
    return state();
  });

  if (!child?.stdout || !child.stdin) return pause;
  const output = child.stdin;
  function disconnect() {
    connected = false;
    pause();
  }
  output.on("error", disconnect);
  const lines = createInterface({ input: child.stdout });
  lines.on("close", disconnect);
  lines.on("line", async (line) => {
    if (line === "animus.desktop ready") {
      connected = true;
      notify();
      return;
    }
    if (!connected || !line.startsWith("animus.desktop ")) return;
    let req;
    try {
      req = JSON.parse(line.slice("animus.desktop ".length));
    } catch {
      return;
    }
    if (
      !req ||
      typeof req.name !== "string" ||
      typeof req.id !== "string" ||
      typeof req.actor !== "string" ||
      !Object.hasOwn(names, req.name)
    )
      return;
    const { id, actor, name: tool } = req;
    const grant = grants.get(actor + ":" + tool);
    const version = generation;
    let status = "denied";
    let result;
    try {
      if (grant && !paused && powerMonitor.getSystemIdleState(120) !== "locked") {
        // Keep the single request pipe available even if the OS picker stalls.
        let timer: NodeJS.Timeout | undefined;
        try {
          result = await Promise.race([
            observe(grant),
            new Promise<never>((_, reject) => {
              timer = setTimeout(() => reject(new Error("Capture timed out")), 8000);
            }),
          ]);
        } finally {
          clearTimeout(timer);
        }
        status =
          version === generation && powerMonitor.getSystemIdleState(120) !== "locked" ? "shared" : "denied";
      }
    } catch {
      status = "unavailable";
    }
    log.unshift({ actor, tool, time: Date.now(), status });
    log.length = Math.min(log.length, 50);
    if (output.writable)
      output.write(
        JSON.stringify(status === "shared" ? { id, result } : { id, error: "Desktop sharing " + status }) +
          "\n",
      );
    notify();
  });
  return pause;
}
