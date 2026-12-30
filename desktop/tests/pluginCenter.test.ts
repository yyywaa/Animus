import assert from "node:assert/strict";
import test from "node:test";
import { groupPlugins } from "../src/pluginCenter.ts";

test("group by plugin without merging devices with the same label", () => {
  const plugin = {id: "qq", name: "QQ", bundled: true};
  const node = {device_id: "mac", label: "Mac", plugins: [plugin], online: true};
  const grouped = groupPlugins([
    {...node, is_self: true},
    {...node, is_self: false, peer_id: "peer", online: false},
  ]);
  assert.equal(grouped.length, 1);
  assert.equal(grouped[0].devices.length, 2);
  assert.equal(grouped[0].devices[1].node.online, false);
});

test("an unseen offline member blocks an account change", async () => {
  const { accountEdits } = await import("../src/pluginCenter.ts");
  const binding = {local_account_id:"inbox", enabled:true, account:{
    id:"a@example.org", label:"Work", grants:{}, devices:["mac","pc"]}};
  const device = (id: string) => ({
    node:{peer_id:id,online:true}, record:{revision:1,access:{accounts:[binding],device_grants:{}}}
  });
  const mac = device("mac");
  assert.throws(() => accountEdits([mac], binding.account.id, {}), /pc/);
  const edits = accountEdits([mac,device("pc")], binding.account.id, {cloudra:["read"]});
  assert.equal(edits.length, 2);
  assert.deepEqual(edits[1].patch.access.accounts[0].account.grants, {cloudra:["read"]});
  assert.deepEqual(binding.account.grants, {});
});

test("groups accounts without merging device states", async () => {
  const { groupPlugins } = await import("../src/pluginCenter.ts");
  const binding = {
    local_account_id: "10001",
    enabled: true,
    account: { id: "10001", label: "Cloudra QQ", devices: ["mac", "vps"], grants: { cloudra: ["read"] } },
  };
  const qqRecord = (online: boolean, enabled = true) => ({
    id: "qq", name: "QQ", version: "0.1.0", enabled,
    access: { accounts: [binding], device_grants: {} },
  });
  const terminalRecord = { id: "term", name: "Terminal", version: "0.1.0", enabled: true };
  const cards = groupPlugins([
    { device_id: "mac", peer_id: "mac", label: "Mac", is_self: true, online: true,
      plugins: [qqRecord(true), terminalRecord] },
    { device_id: "vps", peer_id: "vps", label: "VPS", is_self: false, online: true,
      plugins: [qqRecord(true)] },
    { device_id: "pc", peer_id: "pc", label: "PC", is_self: false, online: false,
      last_known: true, plugins: [terminalRecord] },
    { device_id: "stranger", peer_id: "stranger", label: "Stranger", is_self: false, online: true,
      owner_user_id: "someone-else", plugins: [] },
  ] as any);
  const qq = cards.find((c) => c.id === "qq")!;
  const terminal = cards.find((c) => c.id === "term")!;
  assert.equal(cards.filter((c) => c.id === "qq").length, 1);
  assert.equal(qq.accounts[0].devices.length, 2);
  assert.equal(terminal.accounts.length, 0);
  assert.equal(terminal.devices.length, 2);
  const offline = terminal.devices.find((d) => !d.node.online)!;
  assert.equal(offline.editable, false);
  assert.equal(offline.lastKnown, "connected");
});
