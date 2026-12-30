// Run pnpm test:sharing with a locally built animus-node and a graphical session.
const assert = require("node:assert/strict");
const { randomBytes } = require("node:crypto");
const fs = require("node:fs");
const net = require("node:net");
const os = require("node:os");
const path = require("node:path");
const { _electron } = require("playwright-core");

const root = fs.mkdtempSync(path.join(fs.realpathSync(os.tmpdir()), "animus-sharing-e2e-"));
const profile = path.join(root, "profile");
const token = randomBytes(32).toString("hex");
const key = randomBytes(32).toString("hex");
const tools = ["空闲时间与电源", "指定窗口或屏幕", "剪贴板文字"];
if (process.platform === "darwin") tools.push("前台应用和窗口标题");

async function launch(seed = false) {
  const server = net.createServer();
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
  const addr = "127.0.0.1:" + server.address().port;
  await new Promise(resolve => server.close(resolve));
  const env = { ...process.env };
  for (const k of Object.keys(env)) if (k.startsWith("ANIMUS_") || k === "VITE_DEV_SERVER_URL") delete env[k];
  const app = await _electron.launch({
    executablePath: require("electron"),
    args: ["--user-data-dir=" + profile, path.join(__dirname, "sharing-app.cjs")],
    env: { ...env, ANIMUS_URL: "http://" + addr, ANIMUS_ADDR: addr, ANIMUS_API_TOKEN: token,
      ANIMUS_DATA_DIR: path.join(root, "node"), ANIMUS_VAULT_KEY_HEX: key },
    timeout: 25000,
  });
  try {
    const page = await app.firstWindow({ timeout: 25000 });
    assert.equal(await app.evaluate(({ app }) => app.getPath("userData")), profile);
    page.setDefaultTimeout(5000);
    if (seed) {
      for (const id of ["alice", "bob"]) {
        const res = await fetch("http://" + addr + "/api/v1/characters", {
          method: "POST", headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
          body: JSON.stringify({ character_id: id, display_name: id, base_instructions: "Test",
            connection_id: "global", model: "test" }),
        });
        assert.ok(res.ok, await res.text());
      }
      await page.evaluate(() => localStorage.setItem("animus.desktop.appearance.v1", JSON.stringify({ locale: "zh" })));
      await page.reload();
    }
    await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].focus());
    const button = name => page.getByRole("button", { name, exact: true });
    await button("设置").click();
    await button("环境共享").click();
    const panel = page.getByRole("dialog", { name: "设置" });
    const select = id => panel.getByRole("combobox").selectOption({ label: id + " · " + id });
    await select("alice");
    const row = (tool, name) => panel.getByText(tool).locator("..").getByRole("button", { name, exact: true });
    const status = name => panel.getByText(name + " · " + tools.length, { exact: true }).waitFor();
    const verify = async name => {
      for (const tool of tools) await row(tool, name).waitFor();
      if (name === "撤销") await panel.getByText("Test window", { exact: true }).waitFor();
    };
    async function activity(expected) {
      const actor = await panel.getByRole("combobox").inputValue();
      await app.evaluate((_, id) => global.testActivity(id), actor);
      await panel.locator("ol li").first().getByText(expected, { exact: true }).waitFor();
    }
    async function answer(click, ...answers) {
      await app.evaluate((_, choices) => { global.dialogAnswers = choices; }, answers);
      await click.click();
      await page.waitForFunction(() => [...document.querySelectorAll("dialog section button:disabled")]
        .every(b => b.textContent === "不可用"));
      assert.deepEqual(await app.evaluate(() => global.dialogAnswers), []);
      assert.equal(await panel.getByRole("alert").count(), 0);
    }
    return { button, row, status, select, verify, activity, answer, panel, close: () => app.close() };
  } catch (error) {
    await app.close();
    throw error;
  }
}

(async () => {
  let ui = await launch(true);
  try {
    await ui.verify("授权");
    await ui.answer(ui.row("空闲时间与电源", "授权"), "取消");
    await ui.verify("授权");
    for (const tool of tools) {
      if (tool === "指定窗口或屏幕") {
        await ui.answer(ui.row(tool, "授权"), "一块屏幕", "Test screen", "允许");
        await ui.panel.getByText("Test screen", { exact: true }).waitFor();
        await ui.row(tool, "撤销").click();
        await ui.answer(ui.row(tool, "授权"), "一个窗口", "Test window", "允许");
        continue;
      }
      await ui.row(tool, "授权").click();
      await ui.row(tool, "撤销").click();
      await ui.row(tool, "授权").click();
    }
    await ui.status("已授权");
    await ui.select("bob");
    await ui.verify("授权");
    await ui.activity("已拒绝");
    await ui.select("alice");
    await ui.activity("已读取");
    await ui.button("全部暂停").click();
    await ui.status("已暂停");
    await ui.activity("已拒绝");
    await ui.answer(ui.button("恢复共享"), "取消");
    await ui.status("已暂停");
    await ui.button("恢复共享").click();
    await ui.status("已授权");
    await ui.activity("已读取");
    console.log("PASS grant, revoke, actor isolation, pause and resume");
  } finally { await ui.close(); }

  ui = await launch();
  try {
    await ui.verify("撤销");
    await ui.status("已暂停");
    await ui.activity("已拒绝");
    await ui.button("恢复共享").click();
    await ui.status("已授权");
    await ui.activity("已读取");
    console.log("PASS restart retained selections, denied until resumed, then read activity");
    await ui.button("全部停止").click();
    await ui.verify("授权");
    await ui.activity("已拒绝");
  } finally { await ui.close(); }

  ui = await launch();
  try {
    await ui.verify("授权");
    assert.equal(await ui.button("恢复共享").count(), 0);
    await ui.activity("已拒绝");
    console.log("PASS stop cleared selections across second restart");
  } finally { await ui.close(); }
})().catch(error => {
  console.error(error);
  process.exitCode = 1;
}).finally(() => fs.rmSync(root, { recursive: true, force: true }));
