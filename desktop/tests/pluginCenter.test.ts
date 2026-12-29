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
