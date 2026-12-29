#!/usr/bin/env python3
"""One-time migration from legacy plugin character_scope/permissions to access grants.

Run with Animus stopped. The script rewrites <data-dir>/plugins.json after
keeping a timestamped backup; it never prints secrets.

Usage:
  python3 scripts/migrate_plugin_access.py --data-dir ~/.local/share/animus --dry-run
  python3 scripts/migrate_plugin_access.py --data-dir ~/.local/share/animus --apply
"""
import argparse
import json
import os
import shutil
import sys
import time
from pathlib import Path


def load_json(path):
    return json.loads(path.read_text(encoding="utf-8"))


def device_key(root, config):
    delegation = root / "device_delegation.json"
    if delegation.is_file():
        value = load_json(delegation).get("device_id")
        if isinstance(value, str) and value:
            return value
    return str(config.get("device_id") or "")


def characters(root):
    result = []
    for path in sorted((root / "characters").glob("*.json")):
        cfg = load_json(path)
        uuid = cfg.get("character_uuid")
        if not uuid:
            raise SystemExit(f"character {path.name} has no character_uuid; update it first")
        result.append(
            {
                "slug": cfg.get("character_id"),
                "uuid": str(uuid),
                "name": cfg.get("display_name") or cfg.get("character_id"),
            }
        )
    return result


def manifest_for(root, plugin_id):
    for base in (root / "plugins" / plugin_id, root / "bundled-plugins" / plugin_id):
        path = base / "manifest.json"
        if path.is_file():
            return load_json(path)
    return {}


def enabled_operations(cfg, manifest):
    permissions = {
        p.get("key"): bool(p.get("default", False))
        for p in manifest.get("permissions", [])
        if p.get("key")
    }
    for key, value in (cfg.get("permissions") or {}).items():
        permissions[key] = bool(value)
    tool_permissions = manifest.get("tool_permissions") or {}
    ops = {key for key in tool_permissions.values() if permissions.get(key, False)}
    capabilities = manifest.get("capabilities") or []
    prefix = f"{manifest.get('id') or ''}."
    unmapped = False
    for cap in capabilities:
        name = cap.get("name") or ""
        short = name[len(prefix):] if name.startswith(prefix) else name
        if name not in tool_permissions and short not in tool_permissions:
            unmapped = True
    if unmapped or not tool_permissions:
        ops.add("use")
    return ops


def scoped_actors(cfg, chars):
    scope = cfg.get("character_scope")
    if scope is None or str(scope).strip() == "":
        return [c["uuid"] for c in chars]
    needle = str(scope).strip()
    for c in chars:
        if c["slug"] == needle or c["uuid"] == needle:
            return [c["uuid"]]
    raise SystemExit(f"character_scope `{needle}` has no matching character config")


def account_bindings(plugin_id, cfg, tokens, ops, actors, key):
    grants = {actor: sorted(ops) for actor in actors} if ops else {}
    bindings = []

    def add(local_id, account_id, label):
        bindings.append(
            {
                "local_account_id": local_id,
                "enabled": True,
                "account": {
                    "id": account_id,
                    "label": label or account_id,
                    "devices": [key] if key else [],
                    "grants": {actor: list(ops_list) for actor, ops_list in grants.items()},
                },
            }
        )

    if plugin_id == "mail":
        prefix = "plugin:mail:account:"
        for token_key, token in sorted(tokens.items()):
            if not token_key.startswith(prefix):
                continue
            alias = token_key[len(prefix):]
            metadata = token.get("metadata") or {}
            secrets = token.get("secrets") or {}
            email = str(metadata.get("email") or secrets.get("email") or "").strip().lower()
            if not email:
                raise SystemExit(f"mail account `{alias}` has no verified email")
            add(alias, email, metadata.get("account_hint") or email)
    elif plugin_id in ("qq", "xuexitong"):
        key_name = "uin" if plugin_id == "qq" else "uid"
        token = tokens.get(f"plugin:{plugin_id}")
        if plugin_id == "qq" and (cfg.get("settings") or {}).get("managed") is False:
            bound = str((cfg.get("settings") or {}).get("bound_uin") or "").strip()
            if bound:
                add(bound, bound, bound)
        elif token:
            metadata = token.get("metadata") or {}
            account_id = str(metadata.get(key_name) or "").strip()
            if account_id:
                add(account_id, account_id, metadata.get("account_hint") or account_id)
    return bindings


def migrate_plugin(cfg, chars, tokens, root, key):
    if "access" in cfg:
        return None
    plugin_id = cfg.get("_id")
    manifest = manifest_for(root, plugin_id)
    ops = enabled_operations(cfg, manifest)
    actors = scoped_actors(cfg, chars)
    bindings = (
        account_bindings(plugin_id, cfg, tokens, ops, actors, key)
        if plugin_id in ("mail", "qq", "xuexitong")
        else []
    )
    if plugin_id in ("mail", "qq", "xuexitong"):
        access = {"accounts": bindings, "device_grants": {}}
    else:
        grants = {actor: sorted(ops) for actor in actors} if ops else {}
        access = {"accounts": [], "device_grants": grants}
    return access


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--data-dir", default=str(Path.home() / ".local/share/animus"))
    parser.add_argument("--apply", action="store_true", help="write changes (default is a dry run)")
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args()
    root = Path(args.data_dir).expanduser()
    plugins_path = root / "plugins.json"
    plugins_doc = load_json(plugins_path) if plugins_path.is_file() else {"plugins": {}}
    plugins = plugins_doc.setdefault("plugins", {})
    # A node may have local/bundled plugin directories without a persisted
    # plugins.json yet (default enabled for local, disabled for bundled).
    for sub, enabled_default in (("plugins", True), ("bundled-plugins", False)):
        base = root / sub
        if not base.is_dir():
            continue
        for folder in sorted(base.iterdir()):
            manifest_path = folder / "manifest.json"
            if not manifest_path.is_file():
                continue
            manifest = load_json(manifest_path)
            plugin_id = manifest.get("id") or folder.name
            if plugin_id not in plugins:
                plugins[plugin_id] = {
                    "enabled": enabled_default,
                    "character_scope": None,
                    "settings": {},
                    "permissions": {},
                }
    tokens = (load_json(root / "oauth_tokens.json").get("tokens") or {}) if (root / "oauth_tokens.json").is_file() else {}
    chars = characters(root)
    config = load_json(root / "config.json") if (root / "config.json").is_file() else {}
    key = device_key(root, config)
    changed = []
    for plugin_id, cfg in sorted(plugins.items()):
        cfg["_id"] = plugin_id
        access = migrate_plugin(cfg, chars, tokens, root, key)
        del cfg["_id"]
        if access is None:
            continue
        cfg["access"] = access
        cfg["revision"] = int(cfg.get("revision", 0)) + 1
        changed.append(plugin_id)
        print(f"migrate {plugin_id}: accounts={len(access['accounts'])} device_grants={len(access['device_grants'])}")
    if args.apply and not args.dry_run:
        stamp = time.strftime("%Y%m%d-%H%M%S")
        backup = plugins_path.with_name(f"plugins.json.pre-access-{stamp}.bak")
        if plugins_path.is_file():
            shutil.copy2(plugins_path, backup)
        else:
            backup = None
        tmp = plugins_path.with_name(f".plugins.json.tmp-{os.getpid()}")
        tmp.write_text(json.dumps(plugins_doc, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        os.chmod(tmp, 0o600)
        os.replace(tmp, plugins_path)
        print(f"updated {len(changed)} plugins; backup={backup or 'none (new file)'}")
    else:
        print(f"dry run: would update {len(changed)} plugins")


if __name__ == "__main__":
    main()
