// Run pnpm --dir desktop test:qq in a graphical session.
const assert = require("node:assert/strict");
const { randomBytes } = require("node:crypto");
const fs = require("node:fs");
const http = require("node:http");
const os = require("node:os");
const path = require("node:path");
const { _electron } = require("playwright-core");

const root = fs.mkdtempSync(path.join(fs.realpathSync(os.tmpdir()), "animus-qq-e2e-"));
const profile = path.join(root, "profile");
const token = randomBytes(32).toString("hex");
const key = randomBytes(32).toString("hex");

const state = {
  connected: false,
  accountHint: null,
  settings: {
    managed: true,
    endpoint: "http://127.0.0.1:3000",
    sign_api_url: "https://sign.lagrangecore.org/",
    protocol_version: "46494",
    private_memory: false,
  },
  starts: [],
  cancels: [],
  disconnects: 0,
  patches: [],
  flowId: null,
  flowMode: null,
  pollCount: 0,
};

const configSchema = [
  { key: "endpoint", label: "Milky HTTP 地址", type: "string", default: "http://127.0.0.1:3000" },
  { key: "token", label: "Milky Access Token", type: "secret", required: false },
  { key: "managed", label: "使用内置 Yogurt", type: "boolean", default: true },
  { key: "sign_api_url", label: "签名服务地址", type: "string", default: "https://sign.lagrangecore.org/" },
  { key: "protocol_version", label: "QQ 协议版本", type: "string", default: "46494" },
  { key: "private_memory", label: "允许 QQ 回复使用主人隐私记忆", type: "boolean", default: false },
];

function pluginRecord() {
  return {
    id: "qq",
    name: "QQ",
    version: "0.1.0",
    description: "测试 QQ 服务",
    scope: "node",
    kind: "command",
    builtin: false,
    bundled: true,
    enabled: true,
    status: "loaded",
    settings: { ...state.settings },
    config_schema: configSchema,
    configured_secrets: [],
    permission_schema: [],
    permissions: {},
    auth_status: {
      provider_label: "QQ",
      flow: "qr",
      auth_kind: "qr",
      connected: state.connected,
      ...(state.accountHint ? { account_hint: state.accountHint } : {}),
      fields: [
        { key: "uin", label: "QQ 号", type: "string", required: true, description: "QQ 号" },
        { key: "sign_mode", label: "签名方式", type: "string", required: false },
        { key: "sign_token", label: "签名 Token", type: "secret", required: true, description: "签名 Token" },
      ],
      help_url: "https://github.com/LagrangeDev/SignApiGuide",
      multi_account: false,
      accounts: [],
    },
    capabilities: [],
  };
}

function overview() {
  return {
    catalog: ["qq"],
    plugins_dir: path.join(root, "plugins"),
    global: [],
    nodes: [
      {
        device_id: "stub",
        label: "stub",
        is_self: true,
        online: true,
        plugins: [pluginRecord()],
      },
    ],
  };
}

function send(res, status, body) {
  const raw = JSON.stringify(body);
  res.writeHead(status, {
    "Content-Type": "application/json",
    "Content-Length": String(Buffer.byteLength(raw)),
  });
  res.end(raw);
}

function flowView(status, extra = {}) {
  return {
    flow_id: state.flowId,
    owner: { kind: "plugin", id: "qq" },
    status,
    ...extra,
  };
}

const server = http.createServer((req, res) => {
  const url = new URL(req.url, "http://127.0.0.1");
  const pathname = url.pathname;
  let raw = "";
  req.on("data", (chunk) => {
    raw += chunk;
  });
  req.on("end", () => {
    const body = raw ? JSON.parse(raw) : {};
    if (req.method === "GET") {
      if (pathname === "/health") return send(res, 200, { status: "ok", service: "animus-node" });
      if (pathname === "/api/v1/config") {
        return send(res, 200, {
          device_id: "stub",
          workspace_root: root,
          llm: {
            max_recent_experiences: 10,
            auto_compact_threshold_tokens: 100000,
            reasoning_effort: null,
            policy: { background: "", fallback: "", monthly_budget_nanos: 0, monthly_tokens: 0, rates: {} },
            connections: [],
            connection_id: "",
            default_model: "stub",
          },
          sandbox: { memory_limit_mb: 256, default_timeout_ms: 1000, max_timeout_ms: null },
          bash: { default_wait_ms: 1000 },
          p2p: { relay_mode: "disabled", relay_url: null, udp_port: null },
          cloud: {
            sync_url: null,
            sync_token_set: false,
            metered_network_override: null,
            metered_stream_policy: "ask",
            backup_retention_count: 3,
          },
        });
      }
      if (pathname === "/api/v1/characters") return send(res, 200, { characters: [] });
      if (pathname === "/api/v1/network/identity") {
        return send(res, 200, { enabled: false, device_id: "stub", endpoint_id: null, endpoint_addr: null });
      }
      if (pathname === "/api/v1/network/peers") return send(res, 200, { peers: [] });
      if (pathname === "/api/v1/sync/status") {
        return send(res, 200, {
          cloud_configured: false,
          is_metered_network: false,
          metered_network_override: null,
          metered_stream_policy: "ask",
          last_full_backup_at_ms: null,
          next_auto_backup_at_ms: null,
          last_backup_path: null,
          pending_metered_prompt: null,
          pending_experiences: [],
        });
      }
      if (pathname === "/api/v1/identity") {
        return send(res, 200, {
          has_root_key: false,
          user_id: null,
          public_key: null,
          device_id: "stub",
          device_sig_pk: { ed25519: "", mldsa65: "" },
          device_kem_pk: { bytes: "" },
          p2p_enabled: false,
          endpoint_id: null,
          endpoint_addr: null,
        });
      }
      if (pathname === "/api/v1/users") return send(res, 200, { users: [] });
      if (pathname === "/api/v1/plugins") return send(res, 200, overview());
      const flowMatch = pathname.match(/^\/api\/v1\/oauth\/flows\/([^/]+)$/);
      if (flowMatch) {
        const id = decodeURIComponent(flowMatch[1]);
        if (id !== state.flowId) return send(res, 404, { error: "flow not found" });
        state.pollCount += 1;
        if (state.flowMode === "login") {
          if (state.pollCount === 1) {
            return send(res, 200, flowView("pending", {
              qr_url: "https://example.test/qr-1",
              stage: "waiting_scan",
            }));
          }
          if (state.pollCount === 2) {
            return send(res, 200, flowView("pending", {
              qr_url: "https://example.test/qr-2",
              stage: "scanned",
            }));
          }
          state.connected = true;
          state.accountHint = "10001";
          return send(res, 200, flowView("completed", {
            qr_url: "https://example.test/qr-2",
            stage: "scanned",
          }));
        }
        if (state.flowMode === "rescan") {
          return send(res, 200, flowView("pending", {
            qr_url: "https://example.test/qr-rescan",
            stage: "waiting_scan",
          }));
        }
        return send(res, 200, flowView("failed", { error: "Login cancelled" }));
      }
      return send(res, 404, { error: "not found" });
    }
    if (req.method === "POST" && pathname === "/api/v1/oauth/start") {
      state.starts.push(body);
      state.flowId = `flow-${state.starts.length}`;
      state.flowMode = body.fields ? "login" : "rescan";
      state.pollCount = 0;
      if (body.fields) {
        state.connected = false;
        state.accountHint = null;
      }
      return send(res, 200, { flow_id: state.flowId, flow: "qr", expires_in: 300 });
    }
    const cancelMatch = pathname.match(/^\/api\/v1\/oauth\/flows\/([^/]+)\/cancel$/);
    if (req.method === "POST" && cancelMatch) {
      state.cancels.push(decodeURIComponent(cancelMatch[1]));
      state.flowMode = "cancelled";
      return send(res, 200, { ok: true });
    }
    if (req.method === "POST" && pathname === "/api/v1/oauth/disconnect") {
      state.disconnects += 1;
      state.connected = false;
      state.accountHint = null;
      return send(res, 200, { ok: true });
    }
    if (req.method === "POST" && pathname === "/api/v1/plugins/qq/probe") {
      return send(res, 200, { uin: "10001", nickname: "Alice" });
    }
    if (req.method === "PATCH" && pathname === "/api/v1/plugins/qq") {
      state.patches.push(body);
      if (body.settings) Object.assign(state.settings, body.settings);
      return send(res, 200, { plugin: pluginRecord(), cloud_sync_triggered: false });
    }
    return send(res, 404, { error: "not found" });
  });
});

function waitFor(fn, timeout = 10000) {
  return new Promise((resolve, reject) => {
    const deadline = Date.now() + timeout;
    const check = () => {
      if (fn()) return resolve();
      if (Date.now() >= deadline) return reject(new Error("timed out waiting for stub state"));
      setTimeout(check, 20);
    };
    check();
  });
}

(async () => {
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const addr = "127.0.0.1:" + server.address().port;
  const env = { ...process.env };
  for (const key of Object.keys(env)) {
    if (key.startsWith("ANIMUS_") || key === "VITE_DEV_SERVER_URL" || key === "ELECTRON_RUN_AS_NODE") {
      delete env[key];
    }
  }
  let app;
  try {
    app = await _electron.launch({
      executablePath: require("electron"),
      args: ["--user-data-dir=" + profile, path.join(__dirname, "qq-app.cjs")],
      env: {
        ...env,
        ANIMUS_URL: "http://" + addr,
        ANIMUS_ADDR: addr,
        ANIMUS_API_TOKEN: token,
        ANIMUS_DATA_DIR: path.join(root, "node"),
        ANIMUS_VAULT_KEY_HEX: key,
      },
      timeout: 25000,
    });
    const page = await app.firstWindow({ timeout: 25000 });
    page.setDefaultTimeout(20000);
    await page.evaluate(() =>
      localStorage.setItem("animus.desktop.appearance.v1", JSON.stringify({ locale: "zh" })),
    );
    await page.reload();
    await page.getByRole("button", { name: "设置", exact: true }).waitFor();
    await page.getByRole("button", { name: "设置", exact: true }).click();
    const panel = page.getByRole("dialog", { name: "设置" });
    await panel.getByRole("button", { name: "插件中心", exact: true }).click();
    await panel.getByRole("button", { name: /QQ/ }).first().click();
    assert.equal(await panel.getByLabel("签名 Token").count(), 0);
    await panel.getByRole("button", { name: "高级 · 使用 Yogurt" }).click();
    await panel.getByRole("button", { name: "自定义签名服务" }).click();
    assert.equal(await panel.getByLabel("签名 Token").count(), 0);
    assert.equal(await panel.getByText("换一种方式").count(), 1);
    await panel.getByLabel("签名 API 地址").fill("https://example.test/sign");
    await panel.getByLabel("使用签名令牌").check();
    await panel.getByLabel("签名 Token").fill("discard");
    await panel.getByLabel("签名 API 地址").fill("https://other.test/sign");
    assert.equal(await panel.getByLabel("签名 Token").inputValue(), "");
    assert.equal(state.starts.length, 0);
    await panel.getByRole("button", { name: "换一种方式" }).click();
    await panel.getByRole("button", { name: "Lagrange 白名单" }).click();
    await panel.getByLabel("QQ 号").fill("10001");
    await panel.getByLabel("签名 Token").fill("sign-token");
    await panel.getByRole("button", { name: "登录 QQ", exact: true }).click();
    await panel.locator('[data-qr-url="https://example.test/qr-1"]').waitFor();
    await panel.locator('[data-qr-url="https://example.test/qr-2"]').waitFor();
    await panel.getByText("已扫码，请在手机 QQ 确认", { exact: true }).waitFor();
    await panel.getByText("已连接 · 10001", { exact: true }).waitFor();
    assert.equal(state.starts.length, 1);
    assert.deepEqual(state.starts[0].fields, { uin: "10001", sign_token: "sign-token", sign_mode: "lagrange" });

    await panel.getByRole("button", { name: "重新扫码", exact: true }).click();
    await waitFor(() => state.starts.length === 2);
    assert.equal(state.starts[1].fields, undefined);
    await panel.locator('[data-qr-url="https://example.test/qr-rescan"]').waitFor();
    await panel.getByRole("button", { name: "取消登录", exact: true }).click();
    await waitFor(() => state.cancels.length === 1);
    await panel.getByRole("button", { name: "退出登录", exact: true }).waitFor();
    await panel.getByRole("button", { name: "退出登录", exact: true }).click();
    await waitFor(() => state.disconnects === 1);
    await panel.getByRole("button", { name: "返回", exact: true }).last().click();
    await panel.getByRole("button", { name: "连接已有服务" }).click();
    await panel.getByRole("button", { name: "Milky", exact: true }).click();
    await panel.getByLabel("Milky HTTP 地址").waitFor();
    assert.equal(state.patches.length, 0);
    await panel.getByRole("button", { name: "返回", exact: true }).last().click();
    await panel.getByRole("button", { name: "用 NapCat 接入" }).click();
    await panel.getByRole("button", { name: "生成访问密钥" }).click();
    await panel.getByRole("button", { name: "检查连接" }).click();
    await panel.getByText(/Alice.*10001/).waitFor();
    assert.equal(state.patches.length, 0);
    await panel.getByRole("button", { name: "连接此账号" }).click();
    await waitFor(() => state.patches.some(p => p.settings?.protocol === "onebot11" && p.settings?.bound_uin === "10001"));
    console.log("PASS QQ QR login, rescan, cancel, logout and external mode");
  } catch (error) {
    console.error(error);
    process.exitCode = 1;
  } finally {
    if (app) await app.close().catch(() => {});
    await new Promise((resolve) => server.close(resolve));
    fs.rmSync(root, { recursive: true, force: true });
  }
})();
