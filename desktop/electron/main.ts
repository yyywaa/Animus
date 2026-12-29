import { app, BrowserWindow, clipboard, dialog, ipcMain, nativeImage, shell } from "electron";
import { registerCapture } from "./capture";
import { ChildProcess, spawn } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import https from "node:https";
import os from "node:os";
import path from "node:path";

const DEFAULT_API_URL = (process.env.ANIMUS_URL || "http://127.0.0.1:8787").replace(/\/+$/, "");
let nodeProcess: ChildProcess | null = null;
let apiToken: string | null = process.env.ANIMUS_API_TOKEN?.trim() || null;
const activeStreams = new Map<string, AbortController>();

interface DiskUiPluginPack {
  id: string;
  name: string;
  description?: string;
  author?: string;
  version?: string;
  styleCss?: string;
  widgetCode?: string;
}

function uiPluginsRoot(): string {
  const dir = path.join(app.getPath("userData"), "ui-plugins");
  fs.mkdirSync(dir, { recursive: true });
  return dir;
}

function sanitizePluginId(raw: string): string {
  return raw.replace(/[^a-zA-Z0-9_-]/g, "").slice(0, 64);
}

function readRegularFileContained(dir: string, fileName: string): string | undefined {
  const safeName = path.basename(fileName);
  const fullPath = path.join(dir, safeName);
  if (!fs.existsSync(fullPath)) return undefined;
  const stat = fs.lstatSync(fullPath);
  if (stat.isSymbolicLink() || !stat.isFile()) return undefined;
  const realDir = fs.realpathSync(dir);
  const realFile = fs.realpathSync(fullPath);
  if (!realFile.startsWith(realDir + path.sep)) return undefined;
  return fs.readFileSync(realFile, "utf-8");
}

function containsSymlink(dir: string): boolean {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (entry.isSymbolicLink()) return true;
    const full = path.join(dir, entry.name);
    if (entry.isDirectory() && containsSymlink(full)) return true;
  }
  return false;
}

function loadDiskUiPlugins(): DiskUiPluginPack[] {
  const root = uiPluginsRoot();
  const out: DiskUiPluginPack[] = [];
  for (const entry of fs.readdirSync(root, { withFileTypes: true })) {
    if (!entry.isDirectory() || entry.isSymbolicLink()) continue;
    const dir = path.join(root, entry.name);
    try {
      const manifestRaw = readRegularFileContained(dir, "manifest.json");
      if (!manifestRaw) continue;
      const raw = JSON.parse(manifestRaw) as Record<string, unknown>;
      const id = sanitizePluginId(String(raw.id || entry.name));
      const name = String(raw.name || id).trim();
      if (!id || !name) continue;
      const cssFile = typeof raw.style === "string" ? raw.style : "style.css";
      out.push({
        id,
        name,
        description: typeof raw.description === "string" ? raw.description : undefined,
        author: typeof raw.author === "string" ? raw.author : undefined,
        version: typeof raw.version === "string" ? raw.version : undefined,
        styleCss: readRegularFileContained(dir, cssFile),
      });
    } catch {
      // Skip malformed plugin directories gracefully
    }
  }
  return out;
}

function registerUiPluginIpc(): void {
  ipcMain.handle("animus:list-ui-plugins", () => loadDiskUiPlugins());

  ipcMain.handle("animus:import-ui-plugin", async () => {
    const picked = await dialog.showOpenDialog({
      properties: ["openDirectory"],
      title: "Select Animus UI Plugin Folder (containing manifest.json)",
    });
    if (picked.canceled || picked.filePaths.length === 0) {
      return { cancelled: true, plugins: loadDiskUiPlugins() };
    }
    const srcDir = picked.filePaths[0]!;
    const manifestPath = path.join(srcDir, "manifest.json");
    if (!fs.existsSync(manifestPath)) {
      throw new Error("Selected folder does not contain manifest.json");
    }
    const manifest = JSON.parse(fs.readFileSync(manifestPath, "utf-8")) as Record<string, unknown>;
    const id = sanitizePluginId(String(manifest.id || path.basename(srcDir)));
    if (!id) {
      throw new Error("Invalid plugin id in manifest.json");
    }
    const destDir = path.join(uiPluginsRoot(), id);
    const resolvedSrc = path.resolve(srcDir);
    const resolvedDest = path.resolve(destDir);
    if (
      resolvedSrc === resolvedDest ||
      resolvedDest.startsWith(resolvedSrc + path.sep) ||
      resolvedSrc.startsWith(resolvedDest + path.sep)
    ) {
      throw new Error("Cannot import a plugin folder onto itself");
    }
    if (containsSymlink(resolvedSrc)) {
      throw new Error("Plugin folders containing symlinks are not allowed");
    }
    fs.rmSync(resolvedDest, { recursive: true, force: true });
    fs.cpSync(resolvedSrc, resolvedDest, { recursive: true });
    return { cancelled: false, importedId: id, plugins: loadDiskUiPlugins() };
  });

  ipcMain.handle("animus:remove-ui-plugin", (_evt, rawId: string) => {
    const id = sanitizePluginId(String(rawId || ""));
    if (id) {
      fs.rmSync(path.join(uiPluginsRoot(), id), { recursive: true, force: true });
    }
    return loadDiskUiPlugins();
  });

  ipcMain.handle("animus:pick-files", async () => {
    const props: Array<"openFile" | "openDirectory" | "multiSelections"> =
      process.platform === "darwin"
        ? ["openFile", "openDirectory", "multiSelections"]
        : ["openFile", "multiSelections"];
    const picked = await dialog.showOpenDialog({
      properties: props,
      title: "Attach files",
    });
    if (picked.canceled) {
      return [];
    }
    return picked.filePaths;
  });

  ipcMain.handle("animus:pick-folder", async () => {
    const picked = await dialog.showOpenDialog({
      properties: ["openDirectory"],
      title: "Select Animus Capability Plugin Folder (containing manifest.json)",
    });
    if (picked.canceled || picked.filePaths.length === 0) {
      return null;
    }
    return picked.filePaths[0];
  });

  ipcMain.handle("animus:open-external", async (_evt, rawUrl: string) => {
    const parsed = new URL(String(rawUrl || ""));
    if (parsed.protocol !== "https:") {
      throw new Error("Only https:// URLs may be opened in the system browser");
    }
    await shell.openExternal(parsed.toString());
  });
}

async function checkHealth(url: string): Promise<boolean> {
  try {
    const resp = await fetch(`${url.replace(/\/+$/, "")}/health`, {
      signal: AbortSignal.timeout(1500),
    });
    return resp.status === 200;
  } catch {
    return false;
  }
}

function findLocalNodeBinary(): string | null {
  const repoRoot = path.resolve(__dirname, "../..");
  const exe = process.platform === "win32" ? "animus-node.exe" : "animus-node";
  const candidates = [
    path.join(process.resourcesPath, exe),
    path.join(repoRoot, "node/target/release", exe),
    path.join(repoRoot, "node/target/debug", exe),
  ];
  for (const p of candidates) {
    if (fs.existsSync(p)) return p;
  }
  return null;
}

function resolveDefaultDataDirs(): string[] {
  const dirs: string[] = [];
  if (process.env.ANIMUS_DATA_DIR?.trim()) {
    dirs.push(process.env.ANIMUS_DATA_DIR.trim());
  }
  if (process.platform === "win32") {
    if (process.env.LOCALAPPDATA?.trim()) {
      dirs.push(path.join(process.env.LOCALAPPDATA.trim(), "animus"));
    }
  } else {
    if (process.env.XDG_DATA_HOME?.trim()) {
      dirs.push(path.join(process.env.XDG_DATA_HOME.trim(), "animus"));
    }
    dirs.push(path.join(os.homedir(), ".local", "share", "animus"));
  }
  dirs.push(path.join(os.homedir(), ".animus"));
  return dirs;
}

function resolveLocalApiToken(forceReload = false): string | null {
  if (apiToken && !forceReload) return apiToken;
  for (const dataDir of resolveDefaultDataDirs()) {
    const tokenPath = path.join(dataDir, "api.token");
    try {
      const raw = fs.readFileSync(tokenPath, "utf-8").trim();
      if (raw) {
        apiToken = raw;
        return apiToken;
      }
    } catch {
      // Try next candidate data directory
    }
  }
  return apiToken;
}

function assertAllowedApiPath(rawPath: string): string {
  if (typeof rawPath !== "string" || (!rawPath.startsWith("/api/v1/") && rawPath !== "/health")) {
    throw new Error(`Disallowed API path: ${String(rawPath)}`);
  }
  return rawPath;
}

function buildProxyHeaders(extra?: Record<string, string>): Record<string, string> {
  const headers: Record<string, string> = {};
  if (extra) {
    for (const [k, v] of Object.entries(extra)) {
      if (k.toLowerCase() !== "authorization" && k.toLowerCase() !== "host") {
        headers[k] = v;
      }
    }
  }
  const token = resolveLocalApiToken();
  if (token) {
    headers["Authorization"] = `Bearer ${token}`;
  }
  return headers;
}

function registerClipboardIpc(): void {
  ipcMain.handle("animus:copy-text", (_evt, text: unknown) => {
    clipboard.writeText(String(text ?? ""));
    return true;
  });
}

function registerApiProxyIpc(): void {
  ipcMain.handle(
    "animus:api-request",
    async (
      _evt,
      req: { path: string; method?: string; headers?: Record<string, string>; body?: string },
    ) => {
      const apiPath = assertAllowedApiPath(req.path);
      const targetUrl = new URL(`${DEFAULT_API_URL}${apiPath}`);
      const isHttps = targetUrl.protocol === "https:";
      const reqHeaders = buildProxyHeaders(req.headers);
      if (req.body !== undefined) {
        reqHeaders["content-length"] = String(Buffer.byteLength(req.body, "utf8"));
      }
      return await new Promise<{
        status: number;
        statusText: string;
        headers: Record<string, string>;
        bodyText: string;
      }>((resolve, reject) => {
        const transport = isHttps ? https : http;
        const clientReq = transport.request(
          targetUrl,
          {
            method: req.method || "GET",
            headers: reqHeaders,
            // Long-running local actions (e.g. multi-experience Dreaming) can exceed
            // undici's default 5-minute headersTimeout; disable socket timeout here.
            timeout: 0,
          },
          (res) => {
            const chunks: Buffer[] = [];
            res.on("data", (chunk: Buffer | string) => {
              chunks.push(typeof chunk === "string" ? Buffer.from(chunk) : chunk);
            });
            res.on("end", () => {
              const headers: Record<string, string> = {};
              for (const [k, v] of Object.entries(res.headers)) {
                if (Array.isArray(v)) headers[k] = v.join(", ");
                else if (v !== undefined) headers[k] = v;
              }
              resolve({
                status: res.statusCode ?? 0,
                statusText: res.statusMessage ?? "",
                headers,
                bodyText: Buffer.concat(chunks).toString("utf8"),
              });
            });
            res.on("error", reject);
          },
        );
        clientReq.on("error", reject);
        if (req.body !== undefined) {
          clientReq.write(req.body);
        }
        clientReq.end();
      });
    },
  );

  ipcMain.handle(
    "animus:api-stream-open",
    async (
      evt,
      req: {
        streamId: string;
        path: string;
        method?: string;
        headers?: Record<string, string>;
        body?: string;
      },
    ) => {
      const apiPath = assertAllowedApiPath(req.path);
      const controller = new AbortController();
      activeStreams.set(req.streamId, controller);

      try {
        const resp = await fetch(`${DEFAULT_API_URL}${apiPath}`, {
          method: req.method || "GET",
          headers: buildProxyHeaders(req.headers),
          body: req.body,
          signal: controller.signal,
        });
        const headers: Record<string, string> = {};
        resp.headers.forEach((v, k) => {
          headers[k] = v;
        });

        if (resp.body) {
          const reader = resp.body.getReader();
          void (async () => {
            try {
              while (true) {
                const { done, value } = await reader.read();
                if (done) break;
                if (!evt.sender.isDestroyed()) {
                  evt.sender.send("animus:api-stream-event", {
                    type: "chunk",
                    streamId: req.streamId,
                    chunk: value,
                  });
                }
              }
              if (!evt.sender.isDestroyed()) {
                evt.sender.send("animus:api-stream-event", {
                  type: "end",
                  streamId: req.streamId,
                });
              }
            } catch (err) {
              if (!controller.signal.aborted && !evt.sender.isDestroyed()) {
                evt.sender.send("animus:api-stream-event", {
                  type: "error",
                  streamId: req.streamId,
                  message: err instanceof Error ? err.message : String(err),
                });
              }
            } finally {
              activeStreams.delete(req.streamId);
              reader.releaseLock();
            }
          })();
        } else {
          activeStreams.delete(req.streamId);
        }

        return {
          status: resp.status,
          statusText: resp.statusText,
          headers,
        };
      } catch (err) {
        activeStreams.delete(req.streamId);
        throw err;
      }
    },
  );

  ipcMain.on("animus:api-stream-abort", (_evt, streamId: string) => {
    const controller = activeStreams.get(streamId);
    if (controller) {
      controller.abort();
      activeStreams.delete(streamId);
    }
  });
}

let startupIssue: "missing" | "launch" | "exited" | "timeout" | null = null;

async function ensureLocalNode(): Promise<void> {
  if (await checkHealth(DEFAULT_API_URL)) {
    resolveLocalApiToken(true);
    return;
  }
  const binary = findLocalNodeBinary();
  if (!binary) {
    startupIssue = "missing";
    return;
  }
  if (!apiToken) {
    apiToken = crypto.randomBytes(32).toString("hex");
  }
  const local = ["127.0.0.1", "localhost", "[::1]"].includes(new URL(DEFAULT_API_URL).hostname);
  nodeProcess = spawn(binary, local ? ["--desktop-stdio"] : [], {
    env: { ...process.env, ANIMUS_API_TOKEN: apiToken },
    stdio: local ? ["pipe", "pipe", "inherit"] : ["ignore", "ignore", "inherit"],
  });
  nodeProcess.once("error", () => { startupIssue = "launch"; });
  nodeProcess.once("exit", () => { startupIssue = "exited"; });
  for (let i = 0; i < 100; i++) {
    if (startupIssue) return;
    await new Promise((r) => setTimeout(r, 150));
    if (await checkHealth(DEFAULT_API_URL)) {
      return;
    }
  }
  startupIssue ??= "timeout";
}

function resolveAppIconPath(): string | null {
  const candidate = path.resolve(__dirname, "../assets/icon.png");
  return fs.existsSync(candidate) ? candidate : null;
}

function createWindow(pauseSharing: () => void): void {
  const iconPath = resolveAppIconPath();
  const win = new BrowserWindow({
    width: 1180,
    height: 760,
    minWidth: 880,
    minHeight: 560,
    title: "Animus",
    ...(iconPath ? { icon: iconPath } : {}),
    titleBarStyle: process.platform === "darwin" ? "hiddenInset" : "default",
    webPreferences: {
      preload: path.join(__dirname, "preload.js"),
      contextIsolation: true,
      nodeIntegration: false,
    },
  });

  win.on("closed", pauseSharing);
  win.webContents.on("render-process-gone", pauseSharing);
  const devUrl = process.env.VITE_DEV_SERVER_URL;
  if (devUrl) {
    void win.loadURL(devUrl);
  } else {
    void win.loadFile(path.join(__dirname, "../dist/index.html"));
  }
}

app.setName("Animus");

app.whenReady().then(async () => {
  const iconPath = resolveAppIconPath();
  if (process.platform === "darwin" && iconPath && app.dock) {
    const img = nativeImage.createFromPath(iconPath);
    if (!img.isEmpty()) {
      app.dock.setIcon(img);
    }
  }
  registerUiPluginIpc();
  registerClipboardIpc();
  registerApiProxyIpc();
  ipcMain.handle("animus:startup-issue", () => startupIssue);
  await ensureLocalNode();
  const pauseSharing = registerCapture(nodeProcess, async () => {
    const res = await fetch(DEFAULT_API_URL + "/api/v1/characters", {
      headers: buildProxyHeaders(), signal: AbortSignal.timeout(5000), redirect: "error",
    });
    if (!res.ok) throw new Error("Cannot verify local characters");
    return (await res.json()).characters;
  });
  createWindow(pauseSharing);

  app.on("activate", () => {
    if (BrowserWindow.getAllWindows().length === 0) {
      createWindow(pauseSharing);
    }
  });
});

app.on("window-all-closed", () => {
  if (process.platform !== "darwin") {
    app.quit();
  }
});

app.on("before-quit", () => {
  for (const controller of activeStreams.values()) {
    controller.abort();
  }
  activeStreams.clear();
  if (nodeProcess && !nodeProcess.killed) {
    nodeProcess.kill("SIGINT");
    nodeProcess = null;
  }
});
