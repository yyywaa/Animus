import importlib.util
import json
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "migrate_plugin_access.py"
spec = importlib.util.spec_from_file_location("migrate_plugin_access", SCRIPT)
migrate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(migrate)


class MigratePluginAccessTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        (self.root / "characters").mkdir()
        (self.root / "plugins" / "chat").mkdir(parents=True)
        (self.root / "bundled-plugins" / "mail").mkdir(parents=True)
        (self.root / "characters" / "alice.json").write_text(json.dumps({
            "character_id": "alice", "character_uuid": "uuid-alice", "display_name": "Alice"}))
        (self.root / "characters" / "bob.json").write_text(json.dumps({
            "character_id": "bob", "character_uuid": "uuid-bob", "display_name": "Bob"}))
        (self.root / "device_delegation.json").write_text(json.dumps({"device_id": "mac-endpoint"}))
        (self.root / "plugins" / "chat" / "manifest.json").write_text(json.dumps({
            "id": "chat", "permissions": [], "tool_permissions": {},
            "capabilities": [{"name": "chat.echo"}]}))
        (self.root / "bundled-plugins" / "mail" / "manifest.json").write_text(json.dumps({
            "id": "mail", "permissions": [{"key": "read", "default": True}, {"key": "send", "default": False}],
            "tool_permissions": {"read_mail": "read", "send_mail": "send"},
            "capabilities": [{"name": "mail.read_mail"}, {"name": "mail.send_mail"}]}))
        (self.root / "plugins.json").write_text(json.dumps({"plugins": {
            "chat": {"enabled": True, "character_scope": "alice", "settings": {}, "permissions": {}},
            "mail": {"enabled": True, "character_scope": None, "settings": {},
                     "permissions": {"read": True, "send": True}},
            "qq": {"enabled": True, "character_scope": None, "settings": {"managed": True}, "permissions": {}},
        }}))
        (self.root / "oauth_tokens.json").write_text(json.dumps({"tokens": {
            "plugin:mail:account:work": {
                "metadata": {"email": "Work@Example.org", "account_hint": "Work Mail"}},
        }}))

    def tearDown(self):
        self.tmp.cleanup()

    def test_migrates_scopes_accounts_and_device(self):
        import sys
        original = sys.argv
        try:
            sys.argv = ["migrate_plugin_access.py", "--data-dir", str(self.root), "--apply"]
            migrate.main()
        finally:
            sys.argv = original
        doc = json.loads((self.root / "plugins.json").read_text())["plugins"]
        self.assertEqual(doc["chat"]["access"]["accounts"], [])
        self.assertEqual(doc["chat"]["access"]["device_grants"], {"uuid-alice": ["use"]})
        self.assertEqual(doc["chat"]["revision"], 1)
        mail = doc["mail"]["access"]
        self.assertEqual(mail["device_grants"], {})
        self.assertEqual(mail["accounts"][0]["local_account_id"], "work")
        self.assertEqual(mail["accounts"][0]["account"]["id"], "work@example.org")
        self.assertEqual(mail["accounts"][0]["account"]["devices"], ["mac-endpoint"])
        self.assertEqual(set(mail["accounts"][0]["account"]["grants"]), {"uuid-alice", "uuid-bob"})
        self.assertEqual(mail["accounts"][0]["account"]["grants"]["uuid-alice"], ["read", "send"])
        self.assertEqual(doc["qq"]["access"]["accounts"], [])
        backups = list(self.root.glob("plugins.json.pre-access-*.bak"))
        self.assertEqual(len(backups), 1)

    def test_creates_plugins_json_when_missing(self):
        import sys
        root = self.root
        (root / "plugins.json").unlink()
        # local plugin dir with no persisted config must still be migrated
        (root / "plugins" / "localonly").mkdir()
        (root / "plugins" / "localonly" / "manifest.json").write_text(json.dumps({
            "id": "localonly", "permissions": [], "tool_permissions": {},
            "capabilities": [{"name": "localonly.ping"}]}))
        original = sys.argv
        try:
            sys.argv = ["migrate_plugin_access.py", "--data-dir", str(root), "--apply"]
            migrate.main()
        finally:
            sys.argv = original
        doc = json.loads((root / "plugins.json").read_text())["plugins"]
        self.assertTrue(doc["localonly"]["enabled"])
        self.assertEqual(doc["localonly"]["access"]["device_grants"],
                         {"uuid-alice": ["use"], "uuid-bob": ["use"]})
        self.assertEqual(doc["mail"]["access"]["accounts"][0]["account"]["id"],
                         "work@example.org")

    def test_second_run_is_noop(self):
        import sys
        for _ in range(2):
            original = sys.argv
            try:
                sys.argv = ["migrate_plugin_access.py", "--data-dir", str(self.root), "--apply"]
                migrate.main()
            finally:
                sys.argv = original
        doc = json.loads((self.root / "plugins.json").read_text())["plugins"]
        self.assertEqual(doc["chat"]["revision"], 1)


if __name__ == "__main__":
    unittest.main()
