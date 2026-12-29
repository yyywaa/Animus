import type { PluginGrants, PluginNodeGroup, PluginRecord } from "@animus/client";

/** One device's last confirmed view of a plugin. */
export type PluginDeviceState = {
  node: PluginNodeGroup;
  record: PluginRecord;
  /** Writes are disabled while the device is offline or the plugin is built in. */
  editable: boolean;
  /** Last confirmed state; "unknown" when the offline device was never seen. */
  lastKnown: "connected" | "disabled" | "unknown";
};

export type PluginAccountCard = {
  id: string;
  label: string;
  devices: PluginDeviceState[];
  grants: PluginGrants;
};

export type PluginCard = {
  id: string;
  name: string;
  source?: string;
  version?: string;
  accounts: PluginAccountCard[];
  devices: PluginDeviceState[];
};

function deviceKey(node: PluginNodeGroup): string {
  return node.management_id || node.peer_id || node.device_id;
}

function lastKnownOf(node: PluginNodeGroup, record: PluginRecord): PluginDeviceState["lastKnown"] {
  if (node.online) return record.enabled ? "connected" : "disabled";
  if (!node.last_known) return "unknown";
  return record.enabled ? "connected" : "disabled";
}

/**
 * Group plugin records by plugin id, then by stable account id. Two devices
 * sharing an account stay two device entries; an offline device's last known
 * state is kept but never becomes editable.
 */
export function groupPlugins(nodes: PluginNodeGroup[]): PluginCard[] {
  const cards = new Map<string, PluginCard>();
  for (const node of nodes) {
    for (const record of node.plugins) {
      let card = cards.get(record.id);
      if (!card) {
        card = {
          id: record.id,
          name: record.name,
          version: record.version,
          accounts: [],
          devices: [],
        };
        cards.set(record.id, card);
      }
      const state: PluginDeviceState = {
        node,
        record,
        editable: node.online && !record.builtin,
        lastKnown: lastKnownOf(node, record),
      };
      card.devices.push(state);
      for (const binding of record.access?.accounts ?? []) {
        let account = card.accounts.find((item) => item.id === binding.account.id);
        if (!account) {
          account = {
            id: binding.account.id,
            label: binding.account.label || binding.account.id,
            devices: [],
            grants: binding.account.grants,
          };
          card.accounts.push(account);
        }
        if (!account.devices.some((device) => deviceKey(device.node) === deviceKey(node))) {
          account.devices.push(state);
        }
      }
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

export function accountEdits(devices: PluginDeviceState[], id: string, grants: PluginGrants) {
  const key = (node: PluginNodeGroup) => deviceKey(node);
  const holders = devices.filter((d) => d.record.access?.accounts.some((b) => b.account.id === id));
  const required = new Set(holders.map((d) => key(d.node)));
  for (const { record } of holders) {
    for (const binding of record.access!.accounts) {
      if (binding.account.id === id) binding.account.devices.forEach((device) => required.add(device));
    }
  }
  for (const device of required) {
    if (!holders.some((d) => key(d.node) === device && d.node.online)) {
      throw new Error(`Offline / unavailable · ${device}`);
    }
  }
  return holders.map(({ node, record }) => {
    const access = record.access!;
    const accounts = access.accounts.map((b) =>
      b.account.id !== id
        ? b
        : { ...b, account: { ...b.account, devices: [...required].sort(), grants } },
    );
    return { node, patch: { expected_revision: record.revision, access: { ...access, accounts } } };
  });
}
