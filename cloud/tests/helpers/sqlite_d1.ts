import fs from "node:fs";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

import type { CharacterAuthClaim, HybridVerifyKey } from "../../src/types.ts";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const MIGRATION_0001_SQL = fs.readFileSync(
  path.resolve(__dirname, "../../migrations/0001_init.sql"),
  "utf8",
);
const MIGRATION_0002_SQL = fs.readFileSync(
  path.resolve(__dirname, "../../migrations/0002_pqc_encrypted_ghost_ledger.sql"),
  "utf8",
);
const MIGRATION_0003_SQL = fs.readFileSync(
  path.resolve(__dirname, "../../migrations/0003_vault.sql"),
  "utf8",
);

interface StatementOp {
  sql: string;
  params: unknown[];
}

export class SqliteD1Harness {
  readonly raw: DatabaseSync;
  failBatchOnMatch: RegExp | null = null;
  afterFirstMatchHook: { match: RegExp; fn: () => void } | null = null;

  constructor(applyV1First = true) {
    this.raw = new DatabaseSync(":memory:");
    if (applyV1First) {
      this.raw.exec(MIGRATION_0001_SQL);
    }
    this.raw.exec(MIGRATION_0002_SQL);
    this.raw.exec(MIGRATION_0003_SQL);
    this.raw.exec(fs.readFileSync(path.resolve(__dirname, "../../migrations/0004_snapshots_and_compaction.sql"), "utf8"));
    this.raw.exec(fs.readFileSync(path.resolve(__dirname, "../../migrations/0005_compaction_budget.sql"), "utf8"));
    this.raw.exec(fs.readFileSync(path.resolve(__dirname, "../../migrations/0006_phone_channel_owners.sql"), "utf8"));
  }

  asD1(): D1Database {
    const self = this;
    const makeStmt = (sql: string, params: unknown[] = []) => {
      const op: StatementOp = { sql, params };
      return {
        _op: op,
        bind(...bound: unknown[]) {
          return makeStmt(sql, bound);
        },
        async first<T = Record<string, unknown>>() {
          const stmt = self.raw.prepare(sql);
          const row = stmt.get(...(params as never[]));
          if (self.afterFirstMatchHook && self.afterFirstMatchHook.match.test(sql)) {
            const hook = self.afterFirstMatchHook;
            self.afterFirstMatchHook = null;
            hook.fn();
          }
          return (row as T | undefined) ?? null;
        },
        async all<T = Record<string, unknown>>() {
          const stmt = self.raw.prepare(sql);
          const rows = stmt.all(...(params as never[])) as T[];
          return { results: rows, success: true, meta: { changes: rows.length } };
        },
        async run() {
          const stmt = self.raw.prepare(sql);
          const info = stmt.run(...(params as never[]));
          return {
            results: [],
            success: true,
            meta: { changes: Number(info.changes ?? 0) },
          };
        },
      };
    };

    return {
      prepare(sql: string) {
        return makeStmt(sql);
      },
      async batch(stmts: Array<{ _op: StatementOp }>) {
        self.raw.exec("BEGIN IMMEDIATE");
        try {
          const results = [];
          for (const s of stmts) {
            const { sql, params } = s._op;
            if (self.failBatchOnMatch && self.failBatchOnMatch.test(sql)) {
              self.failBatchOnMatch = null;
              throw new Error("simulated D1 transient batch failure");
            }
            const stmt = self.raw.prepare(sql);
            if (/\bRETURNING\b/i.test(sql) || /^\s*SELECT\b/i.test(sql)) {
              const rows = stmt.all(...(params as never[]));
              results.push({ results: rows, success: true, meta: { changes: rows.length } });
            } else {
              const info = stmt.run(...(params as never[]));
              results.push({
                results: [],
                success: true,
                meta: { changes: Number(info.changes ?? 0) },
              });
            }
          }
          self.raw.exec("COMMIT");
          return results;
        } catch (err) {
          self.raw.exec("ROLLBACK");
          throw err;
        }
      },
    } as unknown as D1Database;
  }

  seedCharacterAuth(opts: {
    characterUuid: string;
    ownerPk: HybridVerifyKey;
    claim: CharacterAuthClaim;
    policyRevision?: number;
  }): void {
    const rev = opts.policyRevision ?? opts.claim.policy_revision;
    const now = opts.claim.issued_at;
    this.raw
      .prepare(
        `INSERT INTO character_owners (character_uuid, owner_user_id, owner_public_key_json, updated_at)
         VALUES (?1, ?2, ?3, ?4)`,
      )
      .run(
        opts.characterUuid,
        opts.claim.owner_user_id,
        JSON.stringify(opts.ownerPk),
        now,
      );
    this.raw
      .prepare(
        `INSERT INTO character_policy_revisions (character_uuid, current_revision)
         VALUES (?1, ?2)`,
      )
      .run(opts.characterUuid, rev);
    this.raw
      .prepare(
        `INSERT INTO character_auth_claims (
          character_uuid, policy_revision, active_dek_version, owner_user_id,
          sync_device_ids, claim_json, issued_at, expires_at, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)`,
      )
      .run(
        opts.characterUuid,
        opts.claim.policy_revision,
        opts.claim.active_dek_version,
        opts.claim.owner_user_id,
        JSON.stringify(opts.claim.sync_device_ids),
        JSON.stringify(opts.claim),
        opts.claim.issued_at,
        opts.claim.expires_at ?? null,
        now,
      );
  }

  getMemoryRevision(characterUuid: string, slotKey: string): number | null {
    const row = this.raw
      .prepare(
        "SELECT current_revision FROM memory_revisions WHERE character_uuid = ?1 AND slot_key = ?2",
      )
      .get(characterUuid, slotKey) as { current_revision: number } | undefined;
    return row ? row.current_revision : null;
  }

  listMemoryRevisions(characterUuid: string): Array<{ slot_key: string; current_revision: number }> {
    return this.raw
      .prepare(
        "SELECT slot_key, current_revision FROM memory_revisions WHERE character_uuid = ?1 ORDER BY slot_key ASC",
      )
      .all(characterUuid) as Array<{ slot_key: string; current_revision: number }>;
  }

  getPolicyRevision(characterUuid: string): number | null {
    const row = this.raw
      .prepare("SELECT current_revision FROM character_policy_revisions WHERE character_uuid = ?1")
      .get(characterUuid) as { current_revision: number } | undefined;
    return row ? row.current_revision : null;
  }

  getAuthClaimRow(characterUuid: string): {
    policy_revision: number;
    active_dek_version: number;
    owner_user_id: string;
    sync_device_ids: string[];
    claim: CharacterAuthClaim;
  } | null {
    const row = this.raw
      .prepare(
        `SELECT policy_revision, active_dek_version, owner_user_id, sync_device_ids, claim_json
         FROM character_auth_claims WHERE character_uuid = ?1`,
      )
      .get(characterUuid) as
      | {
          policy_revision: number;
          active_dek_version: number;
          owner_user_id: string;
          sync_device_ids: string;
          claim_json: string;
        }
      | undefined;
    if (!row) return null;
    return {
      policy_revision: row.policy_revision,
      active_dek_version: row.active_dek_version,
      owner_user_id: row.owner_user_id,
      sync_device_ids: JSON.parse(row.sync_device_ids) as string[],
      claim: JSON.parse(row.claim_json) as CharacterAuthClaim,
    };
  }

  listRawCloudEvents(): Array<{
    cloud_seq: number;
    event_id: string;
    character_uuid: string;
    channel: string;
    event_type: string;
    experience_id: string | null;
    slot_key: string | null;
    base_revision: number | null;
    resolves_conflict_id: string | null;
    occurred_at: number;
    source_device_id: string;
    dek_version: number;
    payload_enc: Uint8Array;
  }> {
    return this.raw
      .prepare(
        `SELECT cloud_seq, event_id, character_uuid, channel, event_type,
                experience_id, slot_key, base_revision, resolves_conflict_id,
                occurred_at, source_device_id, dek_version, payload_enc
         FROM cloud_events ORDER BY cloud_seq ASC`,
      )
      .all() as Array<{
      cloud_seq: number;
      event_id: string;
      character_uuid: string;
      channel: string;
      event_type: string;
      experience_id: string | null;
      slot_key: string | null;
      base_revision: number | null;
      resolves_conflict_id: string | null;
      occurred_at: number;
      source_device_id: string;
      dek_version: number;
      payload_enc: Uint8Array;
    }>;
  }
}
