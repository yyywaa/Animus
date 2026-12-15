import React, { useCallback, useEffect, useState } from "react";
import type {
  AnimusClient,
  CharacterConfig,
  PluginRecord,
  PluginWebhookRuleItem,
  WebhookDeliveryRecord,
} from "@animus/client";

interface PluginWebhookPanelProps {
  client: AnimusClient;
  record: PluginRecord;
  characters: CharacterConfig[];
}

export const PluginWebhookPanel: React.FC<PluginWebhookPanelProps> = ({
  client,
  record,
  characters,
}) => {
  const webhookEnabled = Boolean(record.permissions?.webhook);
  const accounts = record.auth_status?.accounts ?? [];
  const baseUrl = `${client.getBaseUrl()}/api/v1/plugins/${encodeURIComponent(record.id)}/webhook`;

  const [rules, setRules] = useState<PluginWebhookRuleItem[]>([]);
  const [deliveries, setDeliveries] = useState<WebhookDeliveryRecord[]>([]);
  const [loading, setLoading] = useState(false);
  const [copied, setCopied] = useState<string | null>(null);
  const [feedback, setFeedback] = useState<{ ok: boolean; msg: string } | null>(null);

  // Create rule form
  const [showNewRule, setShowNewRule] = useState(false);
  const [ruleChar, setRuleChar] = useState(
    record.character_scope || characters[0]?.character_id || "",
  );
  const [ruleName, setRuleName] = useState("");
  const [ruleEventType, setRuleEventType] = useState(record.id === "mail" ? "mail.received" : "");
  const [ruleSource, setRuleSource] = useState("");
  const [ruleFiltersText, setRuleFiltersText] = useState("");
  const [ruleCooldown, setRuleCooldown] = useState("60");
  const [rulePrompt, setRulePrompt] = useState("");

  // Test panel
  const [showTest, setShowTest] = useState(false);
  const [testChannel, setTestChannel] = useState(accounts[0]?.account_id ?? "");
  const [testDryRun, setTestDryRun] = useState(true);
  const [testPayload, setTestPayload] = useState(
    record.id === "mail"
      ? JSON.stringify(
          {
            from: "alice@lab.edu",
            to: "me@example.com",
            subject: "Re: DFT calculation results",
            text: "Attached is the updated barrier table.",
            message_id: "<test-1@lab.edu>",
          },
          null,
          2,
        )
      : JSON.stringify({ event: "test", message: "hello" }, null, 2),
  );
  const [testResult, setTestResult] = useState<string | null>(null);

  const loadData = useCallback(async () => {
    setLoading(true);
    try {
      const [rulesRes, delRes] = await Promise.all([
        client.listPluginWebhookRules(record.id),
        client.listPluginWebhookDeliveries(record.id, 20),
      ]);
      setRules(rulesRes.rules);
      setDeliveries(delRes.deliveries);
    } catch (err) {
      setFeedback({ ok: false, msg: err instanceof Error ? err.message : String(err) });
    } finally {
      setLoading(false);
    }
  }, [client, record.id]);

  useEffect(() => {
    void loadData();
  }, [loadData]);

  function copyUrl(url: string) {
    navigator.clipboard?.writeText(url).then(() => {
      setCopied(url);
      window.setTimeout(() => setCopied(null), 1500);
    });
  }

  async function handleCreateRule(e: React.FormEvent) {
    e.preventDefault();
    if (!ruleChar || !ruleName.trim() || !rulePrompt.trim()) {
      setFeedback({ ok: false, msg: "Character, rule name, and wake prompt are required." });
      return;
    }
    const filters: Record<string, string> = {};
    for (const line of ruleFiltersText.split("\n")) {
      const trimmed = line.trim();
      if (!trimmed || !trimmed.includes("=")) continue;
      const idx = trimmed.indexOf("=");
      const k = trimmed.slice(0, idx).trim();
      const v = trimmed.slice(idx + 1).trim();
      if (k && v) filters[k] = v;
    }
    setFeedback(null);
    try {
      await client.createPluginWebhookRule(record.id, {
        character_id: ruleChar,
        name: ruleName.trim(),
        prompt: rulePrompt.trim(),
        event_type: ruleEventType.trim() || undefined,
        source: ruleSource.trim() || undefined,
        filters,
        cooldown_secs: Math.max(0, Number(ruleCooldown) || 60),
      });
      setShowNewRule(false);
      setRuleName("");
      setRulePrompt("");
      setRuleFiltersText("");
      setFeedback({ ok: true, msg: "Trigger rule created." });
      await loadData();
    } catch (err) {
      setFeedback({ ok: false, msg: err instanceof Error ? err.message : String(err) });
    }
  }

  async function handleToggleRule(item: PluginWebhookRuleItem) {
    try {
      await client.patchPluginWebhookRule(
        record.id,
        item.character_id,
        item.rule.rule_id,
        { enabled: !item.rule.enabled },
      );
      await loadData();
    } catch (err) {
      setFeedback({ ok: false, msg: err instanceof Error ? err.message : String(err) });
    }
  }

  async function handleDeleteRule(item: PluginWebhookRuleItem) {
    try {
      await client.deletePluginWebhookRule(record.id, item.character_id, item.rule.rule_id);
      await loadData();
    } catch (err) {
      setFeedback({ ok: false, msg: err instanceof Error ? err.message : String(err) });
    }
  }

  async function handleRunTest() {
    setTestResult(null);
    setFeedback(null);
    try {
      let parsedPayload: unknown = {};
      try {
        parsedPayload = JSON.parse(testPayload);
      } catch {
        // send as raw_body
      }
      const res = await client.testPluginWebhook(record.id, {
        channel: testChannel.trim() || undefined,
        payload: parsedPayload,
        raw_body: typeof parsedPayload === "object" && parsedPayload !== null ? undefined : testPayload,
        dry_run: testDryRun,
      });
      setTestResult(JSON.stringify(res.delivery, null, 2));
      if (!testDryRun) {
        await loadData();
      }
    } catch (err) {
      setFeedback({ ok: false, msg: err instanceof Error ? err.message : String(err) });
    }
  }

  const selectableChars = record.character_scope
    ? characters.filter((c) => c.character_id === record.character_scope)
    : characters;

  return (
    <div className="p-2.5 rounded border border-[var(--border)] bg-[var(--surface-muted)] space-y-2.5">
      <div className="flex items-center justify-between gap-2">
        <div className="text-[11px] font-medium text-[var(--fg)]">
          Webhook Triggers & Deliveries
        </div>
        <div className="flex items-center gap-1">
          <button
            type="button"
            onClick={() => setShowTest((v) => !v)}
            className="px-2 py-0.5 rounded text-[10px] border border-[var(--border)] bg-[var(--surface)] text-[var(--fg)] cursor-pointer"
          >
            {showTest ? "Hide Test" : "Test Webhook"}
          </button>
          <button
            type="button"
            onClick={() => setShowNewRule((v) => !v)}
            className="px-2 py-0.5 rounded text-[10px] border border-[var(--border)] bg-[var(--surface)] text-[var(--fg)] cursor-pointer"
          >
            {showNewRule ? "Cancel" : "+ New Rule"}
          </button>
        </div>
      </div>

      {!webhookEnabled && (
        <div className="px-2 py-1 rounded bg-amber-500/10 border border-amber-500/30 text-[10px] text-amber-700 dark:text-amber-300">
          Enable the `webhook` permission below to accept live inbound requests.
        </div>
      )}

      <div className="space-y-1">
        <div className="flex items-center gap-1.5">
          <code className="flex-1 px-2 py-1 rounded border border-[var(--border)] bg-[var(--surface)] text-[10px] font-mono truncate">
            {baseUrl}
          </code>
          <button
            type="button"
            onClick={() => copyUrl(baseUrl)}
            className="px-2 py-1 rounded text-[10px] border border-[var(--border)] bg-[var(--surface)] cursor-pointer"
          >
            {copied === baseUrl ? "Copied" : "Copy"}
          </button>
        </div>
        {accounts.length > 0 && (
          <div className="flex flex-wrap gap-1">
            {accounts.map((acc) => {
              const chUrl = `${baseUrl}/${encodeURIComponent(acc.account_id)}`;
              return (
                <button
                  key={acc.account_id}
                  type="button"
                  onClick={() => copyUrl(chUrl)}
                  title={chUrl}
                  className="px-1.5 py-0.5 rounded text-[10px] font-mono border border-[var(--border)] bg-[var(--surface)] text-[var(--fg-muted)] hover:text-[var(--fg)] cursor-pointer"
                >
                  {copied === chUrl ? "Copied!" : `/${acc.account_id}`}
                </button>
              );
            })}
          </div>
        )}
      </div>

      {showNewRule && (
        <form
          onSubmit={handleCreateRule}
          className="p-2 rounded border border-[var(--border)] bg-[var(--surface)] space-y-1.5"
        >
          <div className="grid grid-cols-2 gap-1.5">
            <select
              value={ruleChar}
              onChange={(e) => setRuleChar(e.target.value)}
              className="px-2 py-1 rounded border border-[var(--border)] bg-[var(--surface-muted)] text-[11px]"
            >
              {selectableChars.map((c) => (
                <option key={c.character_id} value={c.character_id}>
                  {c.display_name || c.character_id}
                </option>
              ))}
            </select>
            <input
              type="text"
              value={ruleName}
              onChange={(e) => setRuleName(e.target.value)}
              placeholder="Rule name (e.g. Advisor emails)"
              className="px-2 py-1 rounded border border-[var(--border)] bg-[var(--surface-muted)] text-[11px]"
            />
            <input
              type="text"
              value={ruleEventType}
              onChange={(e) => setRuleEventType(e.target.value)}
              placeholder="Event type (e.g. mail.received)"
              className="px-2 py-1 rounded border border-[var(--border)] bg-[var(--surface-muted)] text-[11px] font-mono"
            />
            <input
              type="text"
              value={ruleSource}
              onChange={(e) => setRuleSource(e.target.value)}
              placeholder="Source/account filter (optional)"
              className="px-2 py-1 rounded border border-[var(--border)] bg-[var(--surface-muted)] text-[11px] font-mono"
            />
          </div>
          <textarea
            rows={2}
            value={ruleFiltersText}
            onChange={(e) => setRuleFiltersText(e.target.value)}
            placeholder={"Optional field filters (one per line):\nsubject=*DFT*\nfrom=lab.edu"}
            className="w-full px-2 py-1 rounded border border-[var(--border)] bg-[var(--surface-muted)] text-[10px] font-mono"
          />
          <div className="flex gap-1.5">
            <input
              type="text"
              value={rulePrompt}
              onChange={(e) => setRulePrompt(e.target.value)}
              placeholder="Wake prompt (what the character should do when triggered)"
              className="flex-1 px-2 py-1 rounded border border-[var(--border)] bg-[var(--surface-muted)] text-[11px]"
            />
            <input
              type="number"
              min={0}
              value={ruleCooldown}
              onChange={(e) => setRuleCooldown(e.target.value)}
              title="Cooldown (seconds)"
              className="w-20 px-2 py-1 rounded border border-[var(--border)] bg-[var(--surface-muted)] text-[11px]"
            />
          </div>
          <div className="flex justify-end">
            <button
              type="submit"
              className="px-2.5 py-1 rounded text-[11px] bg-[var(--accent)] text-white cursor-pointer"
            >
              Save Trigger Rule
            </button>
          </div>
        </form>
      )}

      {showTest && (
        <div className="p-2 rounded border border-[var(--border)] bg-[var(--surface)] space-y-1.5">
          <div className="flex items-center gap-2">
            <input
              type="text"
              value={testChannel}
              onChange={(e) => setTestChannel(e.target.value)}
              placeholder="Channel / account alias (optional)"
              className="flex-1 px-2 py-1 rounded border border-[var(--border)] bg-[var(--surface-muted)] text-[11px] font-mono"
            />
            <label className="flex items-center gap-1 text-[10px] text-[var(--fg-muted)]">
              <input
                type="checkbox"
                checked={testDryRun}
                onChange={(e) => setTestDryRun(e.target.checked)}
              />
              Dry run
            </label>
            <button
              type="button"
              onClick={handleRunTest}
              className="px-2.5 py-1 rounded text-[10px] bg-[var(--accent)] text-white cursor-pointer"
            >
              Send Test
            </button>
          </div>
          <textarea
            rows={5}
            value={testPayload}
            onChange={(e) => setTestPayload(e.target.value)}
            className="w-full px-2 py-1 rounded border border-[var(--border)] bg-[var(--surface-muted)] text-[10px] font-mono"
          />
          {testResult && (
            <pre className="p-2 rounded bg-[var(--surface-muted)] text-[10px] font-mono overflow-x-auto max-h-40">
              {testResult}
            </pre>
          )}
        </div>
      )}

      <div className="space-y-1">
        <div className="text-[10px] font-medium text-[var(--fg-muted)]">
          Character Trigger Rules ({rules.length})
        </div>
        {rules.length === 0 ? (
          <div className="text-[10px] text-[var(--fg-muted)]">
            {loading ? "Loading..." : "No character rules subscribed to this plugin yet."}
          </div>
        ) : (
          rules.map((item) => (
            <div
              key={item.rule.rule_id}
              className="flex items-center justify-between gap-2 px-2 py-1 rounded border border-[var(--border)] bg-[var(--surface)]"
            >
              <div className="min-w-0">
                <div className="text-[11px] text-[var(--fg)] truncate">
                  <span className="font-medium">{item.rule.name}</span>
                  <span className="text-[10px] text-[var(--fg-muted)] ml-1.5">
                    → {item.character_name || item.character_id}
                  </span>
                </div>
                <div className="text-[10px] font-mono text-[var(--fg-muted)] truncate">
                  {item.rule.kind.event_type || "*"}
                  {item.rule.kind.source ? ` · src:${item.rule.kind.source}` : ""}
                  {item.rule.kind.filters && Object.keys(item.rule.kind.filters).length > 0
                    ? ` · ${Object.entries(item.rule.kind.filters)
                        .map(([k, v]) => `${k}=${v}`)
                        .join(", ")}`
                    : ""}
                </div>
              </div>
              <div className="flex items-center gap-1 shrink-0">
                <button
                  type="button"
                  onClick={() => handleToggleRule(item)}
                  className="px-1.5 py-0.5 rounded text-[10px] border border-[var(--border)] cursor-pointer"
                >
                  {item.rule.enabled ? "On" : "Off"}
                </button>
                <button
                  type="button"
                  onClick={() => handleDeleteRule(item)}
                  className="px-1.5 py-0.5 rounded text-[10px] border border-[var(--border)] text-[var(--fg-muted)] hover:text-red-500 cursor-pointer"
                >
                  Del
                </button>
              </div>
            </div>
          ))
        )}
      </div>

      {deliveries.length > 0 && (
        <div className="space-y-1">
          <div className="text-[10px] font-medium text-[var(--fg-muted)]">
            Recent Deliveries ({deliveries.length})
          </div>
          <div className="max-h-36 overflow-y-auto space-y-1">
            {deliveries.map((d) => (
              <div
                key={d.delivery_id}
                className="flex items-center justify-between gap-2 px-2 py-1 rounded border border-[var(--border)] bg-[var(--surface)] text-[10px]"
              >
                <div className="min-w-0 truncate">
                  <span
                    className={`inline-block px-1 py-0.2 rounded font-mono mr-1.5 ${
                      d.status === "dispatched"
                        ? "bg-emerald-500/15 text-emerald-600 dark:text-emerald-400"
                        : d.status === "rejected" || d.status === "error"
                          ? "bg-red-500/15 text-red-500"
                          : "bg-[var(--surface-muted)] text-[var(--fg-muted)]"
                    }`}
                  >
                    {d.status}
                  </span>
                  <span className="text-[var(--fg)]">
                    {d.summaries?.[0] || d.error || `${d.events_count} event(s)`}
                  </span>
                </div>
                <span className="text-[var(--fg-muted)] shrink-0 font-mono">
                  {new Date(d.received_at_ms).toLocaleTimeString()}
                </span>
              </div>
            ))}
          </div>
        </div>
      )}

      {feedback && (
        <div
          className={`text-[10px] ${
            feedback.ok ? "text-emerald-600 dark:text-emerald-400" : "text-red-500"
          }`}
        >
          {feedback.msg}
        </div>
      )}
    </div>
  );
};
