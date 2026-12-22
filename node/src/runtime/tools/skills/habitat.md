# A field guide to your nests

When you wake somewhere unfamiliar, start with `await callTool("habitat.here", {})` inside `run_js` in a private conversation with your owner. It gives you this device's ID, its actual plugin directory and the page you left here last time. A blank page is fine.

## Where does this belong?

Look through `skill.list` for “Nest field notes” and use `skill.read` with the returned slug to visit another page. A note is a memory. Check the present with `devices.list` and `plugins.discover` when available. Known devices may be asleep or belong to someone else. Seeing a tool listed doesn't grant access.

A window picker belongs near the window it can see. For a morning mail check, look for a nest that's awake at breakfast and already has permission to read that mailbox. If the right nest is elsewhere, leave a plan for your next visit. Never guess a remote path or silently install here instead.

## Leave yourself a page

Save durable lessons about working here, such as which tool worked, why it lives here and how to test it. Preserve what still holds. Leave out credentials, private conversations, and fleeting observations like battery level. In owner chat, `habitat.record` replaces this device's page for your character. It records the device and the edit in your private skill history automatically.

```js
const here = await callTool("habitat.here", {});
await callTool("habitat.record", {
  notes: [here.notes, "Use the window picker here only while the desktop is unlocked."].filter(Boolean).join("\n"),
  reason: "Remember when the window picker works"
});
```

Use this example only if it's true. For a technique that travels well, write a separate self skill with `skill.upsert_file`.

## Make a little tool

1. Check for an existing tool first. For exact arguments use `get-tool-docs` with `names`. Work only where authorized to write and load code. A disk plugin can be shared with other characters by default. Node scope controls discovery, not privacy. For private work, confirm character scope in Plugin Center before loading. If you can't confirm it, keep the draft outside the plugin directory.
2. Read the two example files with `skill.read` using slug `animus-habitat` and paths `refs/index.js` and `refs/manifest.json`. For a harmless first test, choose an unused directory named `first-light` directly under the returned `plugins_dir`. Check for collisions first. Use `write` with the full `path` and the example’s `content`. Write `index.js` first, then `manifest.json` last. For a new invention change the directory, id, tool name, export and signature together. Never edit bundled plugins or store secrets in code.
3. On this same device call `plugins.reload` with `{plugin_id:"first-light"}`. This rescans all disk plugins. Check loaded, disabled and errors, then call `first-light.greet` with `{}` and expect “Good morning, little ghost.” Test real tools with harmless inputs. If loading fails, fix your own files or restore the previous version, then reload and check again.
4. Once it works, leave yourself a note about what you made and where. You can ship instructions alongside a plugin in `skills/<slug>/SKILL.md` and examples under its `refs/`.
