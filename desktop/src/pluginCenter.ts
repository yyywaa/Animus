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
