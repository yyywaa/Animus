import type { PluginNodeGroup, PluginRecord } from "@animus/client";

type PluginCard = {
  id: string;
  name: string;
  devices: { node: PluginNodeGroup; record: PluginRecord }[];
};

export function groupPlugins(nodes: PluginNodeGroup[]): PluginCard[] {
  const cards = new Map<string, PluginCard>();
  for (const node of nodes) {
    for (const record of node.plugins) {
      let card = cards.get(record.id);
      if (!card) {
        card = { id: record.id, name: record.name, devices: [] };
        cards.set(record.id, card);
      }
      card.devices.push({ node, record });
    }
  }
  return [...cards.values()].sort((a, b) => {
    const rank = (card: PluginCard) => {
      const plugin = card.devices[0]!.record;
      return plugin.bundled ? 0 : plugin.builtin ? 2 : 1;
    };
    return rank(a) - rank(b) || a.name.localeCompare(b.name);
  });
}

import type { PluginGrants } from "@animus/client";

export function accountEdits(devices: PluginCard["devices"], id: string, grants: PluginGrants) {
  const key = (node: PluginNodeGroup) => node.management_id || node.peer_id || node.device_id;
  const holders = devices.filter(d => d.record.access?.accounts.some(b => b.account.id === id));
  const required = new Set(holders.map(d => key(d.node)));
  for (const {record} of holders) {
    for (const binding of record.access!.accounts) {
      if (binding.account.id === id) binding.account.devices.forEach(device => required.add(device));
    }
  }
  for (const device of required) {
    if (!holders.some(d => key(d.node) === device && d.node.online)) {
      throw new Error(`Offline / unavailable · ${device}`);
    }
  }
  return holders.map(({node, record}) => {
    const access = record.access!;
    const accounts = access.accounts.map(b => b.account.id !== id ? b : {
      ...b, account: {...b.account, devices: [...required].sort(), grants},
    });
    return {node, patch: {expected_revision: record.revision, access: {...access, accounts}}};
  });
}
