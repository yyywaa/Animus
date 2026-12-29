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
