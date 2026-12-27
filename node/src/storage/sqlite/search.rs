use rusqlite::params;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{SqliteStore, StorageError, read_raw_event_row};
use crate::core::{
    EventPayload, ExperienceCategory, InputOrigin, ModelOutputItem, normalize_experience_tag,
};

#[derive(Clone, Default, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExperienceQuery {
    pub query: String,
    #[serde(skip)]
    pub fuzzy: bool,
    pub tags: Vec<String>,
    pub source_device_id: Option<String>,
    pub experience_id: Option<Uuid>,
    #[serde(default)]
    pub category: Option<ExperienceCategory>,
    pub since: Option<i64>,
    pub until: Option<i64>,
    pub before: Option<(i64, i64)>,
    pub limit: Option<usize>,
    /// Host-computed allow-list of visible Experience IDs. Never accepted
    /// from JSON callers (`#[serde(skip)]`) so callers cannot widen scope.
    #[serde(skip)]
    pub allowed_experience_ids: Option<Vec<Uuid>>,
}

impl ExperienceQuery {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.query.chars().count() > 256 || self.query.contains('\0') {
            return Err("Expected up to 256 characters without NUL");
        }
        if self.tags.len() > 16 {
            return Err("At most 16 tag filters are allowed");
        }
        if matches!((self.since, self.until), (Some(a), Some(b)) if a > b) {
            return Err("since must not be later than until");
        }
        Ok(())
    }
}

#[derive(Debug, Serialize)]
pub struct SearchHit {
    pub event_id: String,
    pub experience_id: String,
    pub source_device_id: String,
    pub kind: String,
    pub text: String,
    pub tags: Vec<String>,
    pub cursor: (i64, i64),
}

// After the first mismatch, the rest must agree after one insertion,
// deletion or substitution. Compare characters, not UTF-8 bytes.
fn matches_typo(text: &str, query: &[char]) -> bool {
    let text: Vec<_> = text.to_lowercase().chars().collect();
    (0..text.len()).any(|i| {
        let tail = &text[i..];
        let same = tail.iter().zip(query).take_while(|(a, b)| a == b).count();
        let rest = &tail[same..];
        let wanted = &query[same..];
        wanted.is_empty()
            || rest.starts_with(&wanted[1..])
            || rest
                .get(1..)
                .is_some_and(|next| next.starts_with(wanted) || next.starts_with(&wanted[1..]))
    })
}

impl SqliteStore {
    /// Incrementally backfills the local derived FTS5 trigram index inside the
    /// SQLCipher-encrypted database by decrypting newly arrived events in Rust.
    fn refresh_search(&mut self) -> Result<(), StorageError> {
        self.conn.execute_batch(
            "CREATE VIRTUAL TABLE IF NOT EXISTS experience_text USING fts5(
                body, kind UNINDEXED, tokenize='trigram'
             );
             CREATE VIRTUAL TABLE IF NOT EXISTS experience_directory_fts USING fts5(
                body, character_uuid UNINDEXED, experience_id UNINDEXED, event_id UNINDEXED,
                source_device_id UNINDEXED, occurred_at UNINDEXED, kind UNINDEXED, tokenize='trigram'
             );
             CREATE TABLE IF NOT EXISTS search_progress (
                singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
                last_seq INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS search_revoked (
                character_uuid TEXT NOT NULL,
                event_id TEXT NOT NULL,
                PRIMARY KEY (character_uuid, event_id)
             );
             CREATE TABLE IF NOT EXISTS experience_tags (
                character_uuid TEXT NOT NULL,
                experience_id TEXT NOT NULL,
                tag TEXT NOT NULL,
                PRIMARY KEY (character_uuid, experience_id, tag)
             );
             CREATE INDEX IF NOT EXISTS idx_experience_tags_lookup
                ON experience_tags (character_uuid, tag, experience_id);",
        )?;

        let last_seq: i64 = self.conn.query_row(
            "SELECT coalesce((SELECT last_seq FROM search_progress WHERE singleton = 1), 0)",
            [],
            |row| row.get(0),
        )?;
        let max_seq: i64 = self.conn.query_row(
            "SELECT coalesce(max(local_seq), 0) FROM events",
            [],
            |row| row.get(0),
        )?;
        if max_seq <= last_seq {
            return Ok(());
        }

        let mut raw_rows = Vec::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT local_seq, event_id, character_uuid, channel, event_type,
                        experience_id, slot_key, base_revision, resolves_conflict_id,
                        occurred_at, source_device_id, dek_version, payload_enc,
                        cloud_seq, sync_state
                 FROM events
                 WHERE local_seq > ?1
                   AND sync_state != 'rejected'
                   AND event_type IN (
                     'input_recorded',
                     'agent_step_completed',
                     'event_revoked'
                   )
                 ORDER BY local_seq ASC",
            )?;
            for row in stmt.query_map(params![last_seq], read_raw_event_row)? {
                raw_rows.push(row?);
            }
        }

        let mut indexed: Vec<(i64, String, &'static str)> = Vec::new();
        let mut revoked: Vec<(String, String)> = Vec::new();
        for raw in raw_rows {
            let local_seq = raw.local_seq;
            let Ok(stored) = self.decrypt_raw_row(raw) else {
                continue;
            };
            let cid = stored.envelope.character_uuid.to_string();
            match stored.envelope.payload {
                EventPayload::InputRecorded {
                    origin: InputOrigin::UserClient,
                    content,
                    ..
                } if !content.is_empty() => {
                    indexed.push((local_seq, content, "input_recorded"));
                }
                EventPayload::AgentStepCompleted { outputs, .. } => {
                    let body: String = outputs
                        .into_iter()
                        .filter_map(|o| match o {
                            ModelOutputItem::Message { text } if !text.is_empty() => Some(text),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    if !body.is_empty() {
                        indexed.push((local_seq, body, "agent_step_completed"));
                    }
                }
                EventPayload::EventRevoked {
                    target_event_ids, ..
                } => {
                    for target in target_event_ids {
                        revoked.push((cid.clone(), target.to_string()));
                    }
                }
                _ => {}
            }
        }

        let tx = self.conn.transaction()?;
        {
            let mut ins_text = tx.prepare(
                "INSERT OR REPLACE INTO experience_text(rowid, body, kind) VALUES (?1, ?2, ?3)",
            )?;
            for (local_seq, body, kind) in indexed {
                ins_text.execute(params![local_seq, body, kind])?;
            }
            let mut ins_rev = tx.prepare(
                "INSERT OR IGNORE INTO search_revoked(character_uuid, event_id) VALUES (?1, ?2)",
            )?;
            for (cid, target_id) in revoked {
                ins_rev.execute(params![cid, target_id])?;
            }
            tx.execute(
                "INSERT OR REPLACE INTO search_progress(singleton, last_seq) VALUES (1, ?1)",
                params![max_seq],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    fn refresh_directory(&mut self, cid: Uuid) -> Result<(), StorageError> {
        let id = cid.to_string();
        if self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM directory_ready WHERE character_uuid=?)",
            [&id],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(());
        }
        let state = self.load_core_state(cid)?;
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM experience_directory_fts WHERE character_uuid=?",
            [&id],
        )?;
        tx.execute("DELETE FROM experience_tags WHERE character_uuid=?", [&id])?;
        for exp in state.experiences.values() {
            let Some(event) = exp.directory_event_id else {
                continue;
            };
            if state.revoked_event_ids.contains(&event) {
                continue;
            }
            let eid = exp.experience_id.to_string();
            let mut parts: Vec<_> = exp
                .title
                .iter()
                .chain(exp.summary.iter())
                .cloned()
                .collect();
            for tag in &exp.tags {
                parts.push(format!("#{tag}"));
                tx.execute(
                    "INSERT INTO experience_tags VALUES(?,?,?)",
                    params![id, eid, tag],
                )?;
            }
            if !parts.is_empty() {
                tx.execute("INSERT INTO experience_directory_fts(body,character_uuid,experience_id,event_id,source_device_id,occurred_at,kind)
                  VALUES(?,?,?,?,?,?,'experience_created')",params![parts.join(" "),id,eid,event.to_string(),exp.source_device_id,exp.last_active_at])?;
            }
        }
        tx.execute("INSERT INTO directory_ready VALUES(?)", [id])?;
        tx.commit()?;
        Ok(())
    }

    pub fn search_experiences(
        &mut self,
        character_uuid: Uuid,
        mut query: ExperienceQuery,
    ) -> Result<Vec<SearchHit>, StorageError> {
        self.refresh_search()?;
        self.refresh_directory(character_uuid)?;
        if let Some(category) = query.category {
            let state = self.load_core_state(character_uuid)?;
            let category_ids: Vec<Uuid> = state
                .experiences
                .values()
                .filter(|experience| experience.category == category)
                .map(|experience| experience.experience_id)
                .collect();
            query.allowed_experience_ids = Some(match query.allowed_experience_ids {
                Some(ids) => ids
                    .into_iter()
                    .filter(|id| category_ids.contains(id))
                    .collect(),
                None => category_ids,
            });
        }
        if matches!(&query.allowed_experience_ids, Some(ids) if ids.is_empty()) {
            return Ok(Vec::new());
        }
        let literal = query.query.trim();
        // FTS5 trigram MATCH cannot find one- or two-character Chinese words.
        // The short-query path treats wildcard and operator characters literally too.
        let fuzzy = query.fuzzy && literal.chars().count() >= 4;
        let (predicate, needle) = if fuzzy && literal.chars().count() >= 6 {
            // One edit leaves at least one half intact. Both halves fit the trigram index.
            let mid = literal
                .char_indices()
                .nth(literal.chars().count() / 2)
                .unwrap()
                .0;
            let (left, right) = literal.split_at(mid);
            let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
            (
                "f.body MATCH ?2",
                format!("{} OR {}", quote(left), quote(right)),
            )
        } else if fuzzy {
            // Four or five characters: each side of the split has at least two.
            (
                "(instr(lower(f.body), lower(substr(?2,1,2))) > 0 OR instr(lower(f.body), lower(substr(?2,3))) > 0)",
                literal.to_string(),
            )
        } else if literal.is_empty() {
            ("?2 = ''", String::new())
        } else if literal.chars().count() < 3 {
            ("instr(lower(f.body), lower(?2)) > 0", literal.to_string())
        } else {
            (
                "f.body MATCH ?2",
                format!("\"{}\"", literal.replace('"', "\"\"")),
            )
        };
        let norm_tags: Vec<String> = query
            .tags
            .iter()
            .filter_map(|t| normalize_experience_tag(t))
            .collect();
        let mut tag_clauses = String::new();
        for idx in 0..norm_tags.len() {
            let param_idx = 10 + idx;
            tag_clauses.push_str(&format!(
                " AND EXISTS (SELECT 1 FROM experience_tags t{idx}
                  WHERE t{idx}.character_uuid = e.character_uuid
                    AND t{idx}.experience_id = e.experience_id
                    AND t{idx}.tag = ?{param_idx})"
            ));
        }
        let mut allowed_clause = String::new();
        let mut allowed_json: Option<String> = None;
        if let Some(ids) = &query.allowed_experience_ids {
            let param_idx = 10 + norm_tags.len();
            let ids_json: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
            allowed_json = Some(serde_json::to_string(&ids_json)?);
            allowed_clause =
                format!(" AND e.experience_id IN (SELECT value FROM json_each(?{param_idx}))");
        }

        let directory_predicate = predicate.replace("f.body", "e.body");
        let sql = format!(
            "SELECT e.event_id, e.experience_id, e.source_device_id, f.kind, f.body, e.occurred_at, e.local_seq
             FROM experience_text f
             JOIN events e ON f.rowid = e.local_seq
             WHERE e.character_uuid = ?1
               AND {predicate}
               AND e.channel='stream' AND e.sync_state != 'rejected'
               AND e.experience_id IS NOT NULL
               AND (?3 IS NULL OR e.source_device_id = ?3)
               AND (?4 IS NULL OR e.experience_id = ?4)
               AND (?5 IS NULL OR e.occurred_at >= ?5)
               AND (?6 IS NULL OR e.occurred_at <= ?6)
               AND (?7 IS NULL OR (e.occurred_at, e.local_seq) < (?7, ?8))
               AND NOT EXISTS (
                 SELECT 1 FROM search_revoked r
                 WHERE r.character_uuid = e.character_uuid
                   AND r.event_id = e.event_id
               )
               {tag_clauses}
               {allowed_clause}
             UNION ALL
             SELECT e.event_id,e.experience_id,e.source_device_id,e.kind,e.body,e.occurred_at,-e.rowid
             FROM experience_directory_fts e WHERE e.character_uuid=?1 AND {directory_predicate}
               AND (?3 IS NULL OR e.source_device_id = ?3)
               AND (?4 IS NULL OR e.experience_id = ?4)
               AND (?5 IS NULL OR e.occurred_at >= ?5)
               AND (?6 IS NULL OR e.occurred_at <= ?6)
               AND (?7 IS NULL OR (e.occurred_at, -e.rowid) < (?7, ?8))
               {tag_clauses}
               {allowed_clause}
             ORDER BY 6 DESC, 7 DESC
             LIMIT ?9"
        );
        let char_str = character_uuid.to_string();
        let exp_str = query.experience_id.map(|x| x.to_string());
        let before_ts = query.before.map(|v| v.0);
        let before_seq = query.before.map(|v| v.1);
        let limit_i64 = query.limit.unwrap_or(40).clamp(1, 100) as i64;
        let sql_limit = if fuzzy { -1 } else { limit_i64 };
        let mut bound_params: Vec<&dyn rusqlite::ToSql> = vec![
            &char_str,
            &needle,
            &query.source_device_id,
            &exp_str,
            &query.since,
            &query.until,
            &before_ts,
            &before_seq,
            &sql_limit,
        ];
        for tag in &norm_tags {
            bound_params.push(tag);
        }
        if let Some(json) = &allowed_json {
            bound_params.push(json);
        }

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(bound_params), |row| {
            Ok(SearchHit {
                event_id: row.get(0)?,
                experience_id: row.get(1)?,
                source_device_id: row.get(2)?,
                kind: row.get(3)?,
                text: row.get(4)?,
                tags: Vec::new(),
                cursor: (row.get(5)?, row.get(6)?),
            })
        })?;
        let mut hits = Vec::new();
        let pattern: Vec<_> = literal.to_lowercase().chars().collect();
        for row in rows {
            let hit = row?;
            if !fuzzy || matches_typo(&hit.text, &pattern) {
                hits.push(hit);
                if hits.len() == limit_i64 as usize {
                    break;
                }
            }
        }
        if !hits.is_empty() {
            let mut tag_stmt = self.conn.prepare(
                "SELECT tag FROM experience_tags WHERE character_uuid = ?1 AND experience_id = ?2 ORDER BY tag ASC",
            )?;
            let mut cache = std::collections::HashMap::<String, Vec<String>>::new();
            for hit in &mut hits {
                if let Some(cached) = cache.get(&hit.experience_id) {
                    hit.tags = cached.clone();
                } else {
                    let tags: Vec<String> = tag_stmt
                        .query_map(params![&char_str, &hit.experience_id], |r| r.get(0))?
                        .collect::<Result<_, _>>()?;
                    cache.insert(hit.experience_id.clone(), tags.clone());
                    hit.tags = tags;
                }
            }
        }
        Ok(hits)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use uuid::Uuid;

    use super::ExperienceQuery;
    use crate::core::{EventEnvelope, EventPayload, ExperienceKind, InputOrigin, ModelOutputItem};
    use crate::storage::{DataPaths, SqliteStore};

    #[test]
    fn encrypted_fts5_search_supports_short_cjk_quotes_pagination_and_revocation() {
        let dir = std::env::temp_dir().join(format!("animus-search-test-{}", Uuid::new_v4()));
        let paths = DataPaths::from_root(&dir);
        paths.ensure_dirs().unwrap();
        let mut store = SqliteStore::open_in_data_dir(&paths).unwrap();
        let char_a = Uuid::now_v7();
        let char_b = Uuid::now_v7();
        store
            .vault()
            .write()
            .unwrap()
            .ensure_character_dek(char_a)
            .unwrap();
        store
            .vault()
            .write()
            .unwrap()
            .ensure_character_dek(char_b)
            .unwrap();

        let exp_a = Uuid::now_v7();
        let exp_b = Uuid::now_v7();
        let msg_1 = EventEnvelope::new(
            Uuid::now_v7(),
            char_a,
            1_700_000_000_001,
            "mac",
            EventPayload::ExperienceCreated {
                category: crate::core::ExperienceCategory::Conversation,
                experience_id: exp_a,
                title: Some("量子化学讨论".into()),
                summary: Some("讨论 DFT 基组选择与过渡态验证".into()),
                kind: ExperienceKind::Direct {
                    peer_user_id: "usr_owner".into(),
                },
                participants: BTreeSet::from(["usr_owner".into()]),
                tags: BTreeSet::from(["dft".into(), "paper".into()]),
            },
        )
        .unwrap();
        let msg_2 = EventEnvelope::new(
            Uuid::now_v7(),
            char_a,
            1_700_000_000_002,
            "mac",
            EventPayload::InputRecorded {
                experience_id: exp_a,
                origin: InputOrigin::UserClient,
                content: "帮我查一下 \"B3LYP\" 泛函的色散校正".into(),
                speaker_user_id: Some("usr_owner".into()),
            },
        )
        .unwrap();
        let msg_3 = EventEnvelope::new(
            Uuid::now_v7(),
            char_a,
            1_700_000_000_003,
            "vps",
            EventPayload::agent_step_completed(
                exp_a,
                "test-model",
                vec![ModelOutputItem::Message {
                    text: "B3LYP-D3(BJ) 是最常用的色散校正方案".into(),
                }],
                vec![],
            )
            .unwrap(),
        )
        .unwrap();
        let other_char_msg = EventEnvelope::new(
            Uuid::now_v7(),
            char_b,
            1_700_000_000_004,
            "mac",
            EventPayload::InputRecorded {
                experience_id: exp_b,
                origin: InputOrigin::UserClient,
                content: "量子化学机密".into(),
                speaker_user_id: Some("usr_owner".into()),
            },
        )
        .unwrap();
        let msg_3_id = msg_3.event_id;
        store
            .append_local_batch(&[msg_1, msg_2, msg_3, other_char_msg])
            .unwrap();

        for typo in ["量子花学", "量子化学讨伦", "B3LYXP", "色散校正方安"] {
            let hits = store
                .search_experiences(
                    char_a,
                    ExperienceQuery {
                        query: typo.into(),
                        fuzzy: true,
                        ..Default::default()
                    },
                )
                .unwrap();
            assert!(!hits.is_empty(), "{typo}");
            assert!(hits.iter().all(|h| h.experience_id == exp_a.to_string()));
        }

        // 2-char Chinese query hits only char_a, not char_b.
        let hits = store
            .search_experiences(
                char_a,
                ExperienceQuery {
                    query: "量子".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].kind, "experience_created");

        // Literal quote query works without FTS syntax error.
        let quoted = store
            .search_experiences(
                char_a,
                ExperienceQuery {
                    query: "\"B3LYP\"".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(quoted.len(), 1);

        // Device filter + revocation.
        let vps_hits = store
            .search_experiences(
                char_a,
                ExperienceQuery {
                    query: "色散校正".into(),
                    source_device_id: Some("vps".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(vps_hits.len(), 1);

        let rev = EventEnvelope::new(
            Uuid::now_v7(),
            char_a,
            1_700_000_000_010,
            "vps",
            EventPayload::EventRevoked {
                experience_id: exp_a,
                target_event_ids: vec![msg_3_id],
                reason: None,
            },
        )
        .unwrap();
        store.append_local(&rev).unwrap();
        let after_rev = store
            .search_experiences(
                char_a,
                ExperienceQuery {
                    query: "色散校正".into(),
                    source_device_id: Some("vps".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(after_rev.is_empty());

        // Tag filtering (AND semantics, case-insensitive / leading-# normalized) and tag updates.
        let by_tag = store
            .search_experiences(
                char_a,
                ExperienceQuery {
                    query: String::new(),
                    tags: vec!["#DFT".into(), "paper".into()],
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(!by_tag.is_empty());
        assert!(by_tag.iter().all(|h| h.tags == vec!["dft", "paper"]));

        // Replacing tags via ExperienceUpdated drops old tag from lookup index.
        let retag = EventEnvelope::new(
            Uuid::now_v7(),
            char_a,
            1_700_000_000_020,
            "mac",
            EventPayload::ExperienceUpdated {
                stream_tip: None,
                source_endpoint: None,
                experience_id: exp_a,
                title: None,
                summary: Some("已确认转投 JCIM 并整理好摘要索引".into()),
                status: None,
                participants: None,
                tags: Some(BTreeSet::from(["jcim".into()])),
            },
        )
        .unwrap();
        store.append_local(&retag).unwrap();
        let old_tag_hits = store
            .search_experiences(
                char_a,
                ExperienceQuery {
                    query: String::new(),
                    tags: vec!["paper".into()],
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(old_tag_hits.is_empty());
        let new_tag_hits = store
            .search_experiences(
                char_a,
                ExperienceQuery {
                    query: "B3LYP".into(),
                    tags: vec!["JCIM".into()],
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(new_tag_hits.len(), 1);
        assert_eq!(new_tag_hits[0].tags, vec!["jcim"]);

        // Summary text from both ExperienceCreated and ExperienceUpdated is searchable.
        let summary_hits = store
            .search_experiences(
                char_a,
                ExperienceQuery {
                    query: "转投 JCIM".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(summary_hits.len(), 1);
        assert_eq!(summary_hits[0].experience_id, exp_a.to_string());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn visible_experience_prefilter_prevents_limit_starvation_with_and_without_tags() {
        use crate::core::{CharacterPolicy, ExperienceVisibilityScope};
        use crate::runtime::tools::memory::read_experience_search;
        use crate::storage::StoreHandle;

        let dir = std::env::temp_dir().join(format!("animus-search-prefilter-{}", Uuid::now_v7()));
        let paths = DataPaths::from_root(&dir);
        paths.ensure_dirs().unwrap();
        let mut store = SqliteStore::open_in_data_dir(&paths).unwrap();
        let character_uuid = Uuid::now_v7();
        store
            .vault()
            .write()
            .unwrap()
            .ensure_character_dek(character_uuid)
            .unwrap();

        let owner = "usr_owner".to_string();
        let friend = "usr_friend".to_string();
        let exp_invisible = Uuid::now_v7();
        let exp_visible = Uuid::now_v7();
        let mut ts = 1_700_000_000_000i64;
        let next_event = |ts: &mut i64, payload: EventPayload| {
            *ts += 1;
            EventEnvelope::new(Uuid::now_v7(), character_uuid, *ts, "mac", payload).unwrap()
        };
        let mut events = vec![next_event(
            &mut ts,
            EventPayload::CharacterPolicyUpdated {
                policy: CharacterPolicy {
                    owner_user_id: owner.clone(),
                    direct_chat_users: BTreeSet::from([friend.clone()]),
                    ..CharacterPolicy::default()
                },
                base_revision: 0,
                auth_claim: None,
            },
        )];
        events.push(next_event(
            &mut ts,
            EventPayload::ExperienceCreated {
                category: crate::core::ExperienceCategory::Conversation,
                experience_id: exp_invisible,
                title: Some("Owner private".into()),
                summary: None,
                kind: ExperienceKind::Direct {
                    peer_user_id: owner.clone(),
                },
                participants: BTreeSet::from([owner.clone()]),
                tags: BTreeSet::from(["shared".into()]),
            },
        ));
        for _ in 0..120 {
            events.push(next_event(
                &mut ts,
                EventPayload::InputRecorded {
                    experience_id: exp_invisible,
                    origin: InputOrigin::UserClient,
                    speaker_user_id: Some(owner.clone()),
                    content: "NEEDLE_INVISIBLE".into(),
                },
            ));
        }
        events.push(next_event(
            &mut ts,
            EventPayload::ExperienceCreated {
                category: crate::core::ExperienceCategory::Conversation,
                experience_id: exp_visible,
                title: Some("Friend private".into()),
                summary: None,
                kind: ExperienceKind::Direct {
                    peer_user_id: friend.clone(),
                },
                participants: BTreeSet::from([friend.clone()]),
                tags: BTreeSet::from(["shared".into()]),
            },
        ));
        events.push(next_event(
            &mut ts,
            EventPayload::InputRecorded {
                experience_id: exp_visible,
                origin: InputOrigin::UserClient,
                speaker_user_id: Some(friend.clone()),
                content: "NEEDLE_VISIBLE".into(),
            },
        ));
        store.append_local_batch(&events).unwrap();
        let store = StoreHandle::spawn(store);

        for tags in [Vec::new(), vec!["shared".to_string()]] {
            let result = read_experience_search(
                &store,
                character_uuid,
                Some(exp_visible),
                ExperienceVisibilityScope::Chat,
                ExperienceQuery {
                    query: "NEEDLE".into(),
                    tags: tags.clone(),
                    limit: Some(8),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            let hits = result["hits"].as_array().unwrap();
            assert_eq!(
                hits.len(),
                1,
                "invisible hits must not starve the visible hit (tags={tags:?})"
            );
            assert_eq!(hits[0]["experience_id"], exp_visible.to_string());
        }

        let _ = std::fs::remove_dir_all(dir);
    }
}
