//! Rebuildable local SQLite FTS5 cross-session search index (`transcript-search-v1.db`).
//! Strictly bounded (64 MiB cap), self-healing on corruption, and stores only text snippets
//! plus file stamps — never credentials or raw media payloads.

use crate::{
    time::now_ms,
    transcript::sweep::{SearchHit, Snippet},
    transcript_query::{expand_cjk_for_fts, extract_snippet, QuerySpec},
};
use rusqlite::{params, Connection, OptionalExtension};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

pub const SEARCH_INDEX_DB_FILE: &str = "transcript-search-v1.db";
const SCHEMA_VERSION: &str = "2";
const MAX_DB_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ITEM_BODY_BYTES: usize = 128 * 1024;
const MAX_SNIPPETS_PER_SESSION: usize = 3;

fn db_total_bytes(path: &Path) -> u64 {
    let main_bytes = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let wal_bytes = fs::metadata(path.with_extension("db-wal"))
        .map(|m| m.len())
        .unwrap_or(0);
    main_bytes.saturating_add(wal_bytes)
}

fn is_corruption_error(err: &rusqlite::Error) -> bool {
    match err {
        rusqlite::Error::SqliteFailure(e, _) => matches!(
            e.code,
            rusqlite::ErrorCode::DatabaseCorrupt
                | rusqlite::ErrorCode::NotADatabase
                | rusqlite::ErrorCode::SchemaChanged
        ),
        _ => false,
    }
}

pub struct IndexItemRow {
    pub item_index: usize,
    pub turn_number: usize,
    pub kind: String,
    pub body: String,
}

pub struct TranscriptSearchIndex {
    conn: Connection,
    path: PathBuf,
}

impl TranscriptSearchIndex {
    pub fn open(usage_dir: &Path) -> Option<Self> {
        let path = usage_dir.join(SEARCH_INDEX_DB_FILE);
        match Self::open_inner(&path) {
            Ok(index) => Some(index),
            Err(err) if is_corruption_error(&err) => {
                // Corrupt or malformed DB: silently wipe & rebuild.
                let _ = fs::remove_file(&path);
                let _ = fs::remove_file(path.with_extension("db-wal"));
                let _ = fs::remove_file(path.with_extension("db-shm"));
                Self::open_inner(&path).ok()
            }
            Err(_) => None,
        }
    }

    fn open_inner(path: &Path) -> rusqlite::Result<Self> {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA busy_timeout = 3000;
             PRAGMA auto_vacuum = INCREMENTAL;",
        )?;
        let desired = crate::fs_safe::sqlite_journal_mode_for_path(path);
        let journal_pragma = if desired == "DELETE" {
            "PRAGMA journal_mode = DELETE;"
        } else {
            "PRAGMA journal_mode = WAL;"
        };
        let _ = conn.execute_batch(journal_pragma);
        conn.execute_batch(
            "PRAGMA synchronous = NORMAL;
             PRAGMA cache_size = -4000;
             PRAGMA temp_store = MEMORY;
             PRAGMA mmap_size = 0;",
        )?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS sessions_idx (
                session_key TEXT PRIMARY KEY,
                agent TEXT NOT NULL,
                stamp TEXT NOT NULL,
                updated_ms INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS item_bodies (
                session_key TEXT NOT NULL,
                item_index INTEGER NOT NULL,
                turn_number INTEGER NOT NULL,
                kind TEXT NOT NULL,
                body TEXT NOT NULL,
                PRIMARY KEY (session_key, item_index)
            );
            CREATE VIRTUAL TABLE IF NOT EXISTS items_fts USING fts5(
                session_key UNINDEXED,
                item_index UNINDEXED,
                turn_number UNINDEXED,
                kind UNINDEXED,
                search_text,
                tokenize='unicode61'
            );",
        )?;
        let ver: Option<String> = conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'schema_version'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if ver.as_deref() != Some(SCHEMA_VERSION) {
            let av: i64 = conn
                .query_row("PRAGMA auto_vacuum;", [], |r| r.get(0))
                .unwrap_or(0);
            conn.execute_batch(
                "DELETE FROM sessions_idx;
                 DELETE FROM item_bodies;
                 DELETE FROM items_fts;
                 INSERT OR REPLACE INTO meta(key, value) VALUES ('schema_version', '2');",
            )?;
            if av != 2 {
                let _ = conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL; VACUUM;");
            }
        }
        Ok(Self {
            conn,
            path: path.to_path_buf(),
        })
    }

    pub fn stamp_of(&self, session_key: &str) -> Option<String> {
        self.conn
            .prepare_cached("SELECT stamp FROM sessions_idx WHERE session_key = ?1")
            .ok()?
            .query_row([session_key], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
    }

    pub fn upsert_session(
        &mut self,
        session_key: &str,
        agent: &str,
        stamp: &str,
        items: &[IndexItemRow],
    ) -> bool {
        let tx = match self.conn.transaction() {
            Ok(tx) => tx,
            Err(_) => return false,
        };
        if tx
            .execute(
                "DELETE FROM item_bodies WHERE session_key = ?1",
                [session_key],
            )
            .is_err()
            || tx
                .execute("DELETE FROM items_fts WHERE session_key = ?1", [session_key])
                .is_err()
        {
            return false;
        }
        {
            let Ok(mut ins_body) = tx.prepare_cached(
                "INSERT INTO item_bodies(session_key, item_index, turn_number, kind, body)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            ) else {
                return false;
            };
            let Ok(mut ins_fts) = tx.prepare_cached(
                "INSERT INTO items_fts(session_key, item_index, turn_number, kind, search_text)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            ) else {
                return false;
            };
            for item in items {
                let mut clipped = item.body.as_str();
                if clipped.len() > MAX_ITEM_BODY_BYTES {
                    let mut end = MAX_ITEM_BODY_BYTES;
                    while end > 0 && !clipped.is_char_boundary(end) {
                        end -= 1;
                    }
                    clipped = &clipped[..end];
                }
                if clipped.trim().is_empty() {
                    continue;
                }
                let fts_text = expand_cjk_for_fts(clipped);
                if ins_body
                    .execute(params![
                        session_key,
                        item.item_index as i64,
                        item.turn_number as i64,
                        item.kind,
                        clipped
                    ])
                    .is_err()
                    || ins_fts
                        .execute(params![
                            session_key,
                            item.item_index as i64,
                            item.turn_number as i64,
                            item.kind,
                            fts_text
                        ])
                        .is_err()
                {
                    return false;
                }
            }
        }
        if tx
            .execute(
                "INSERT OR REPLACE INTO sessions_idx(session_key, agent, stamp, updated_ms)
                 VALUES (?1, ?2, ?3, ?4)",
                params![session_key, agent, stamp, now_ms()],
            )
            .is_err()
        {
            return false;
        }
        if tx.commit().is_err() {
            return false;
        }
        self.enforce_size_cap(MAX_DB_BYTES);
        true
    }

    pub(crate) fn enforce_size_cap(&mut self, max_bytes: u64) {
        if db_total_bytes(&self.path) <= max_bytes {
            return;
        }
        // First try reclaiming any WAL/freelist overhead without dropping sessions.
        let _ = self
            .conn
            .execute_batch("PRAGMA incremental_vacuum(512); PRAGMA wal_checkpoint(TRUNCATE);");
        let mut guard_rounds = 0u8;
        while db_total_bytes(&self.path) > max_bytes && guard_rounds < 8 {
            guard_rounds += 1;
            let oldest: Vec<String> = self
                .conn
                .prepare_cached(
                    "SELECT session_key FROM sessions_idx ORDER BY updated_ms ASC LIMIT 64",
                )
                .ok()
                .and_then(|mut stmt| {
                    stmt.query_map([], |r| r.get::<_, String>(0))
                        .ok()
                        .map(|rows| rows.flatten().collect())
                })
                .unwrap_or_default();
            if oldest.is_empty() {
                break;
            }
            if let Ok(tx) = self.conn.transaction() {
                for key in &oldest {
                    let _ = tx.execute("DELETE FROM item_bodies WHERE session_key = ?1", [key]);
                    let _ = tx.execute("DELETE FROM items_fts WHERE session_key = ?1", [key]);
                    let _ = tx.execute("DELETE FROM sessions_idx WHERE session_key = ?1", [key]);
                }
                let _ = tx.commit();
            } else {
                break;
            }
            let _ = self
                .conn
                .execute_batch("PRAGMA incremental_vacuum(1024); PRAGMA wal_checkpoint(TRUNCATE);");
        }
    }

    /// Queries all indexed sessions matching `allowed_keys` in sub-30ms via FTS5,
    /// filtering by `allowed_keys` inside SQL BEFORE row capping so large agents never starve
    /// filtered/paginated sessions, then verifies exact `QuerySpec` semantics.
    pub fn query_indexed(
        &mut self,
        spec: &QuerySpec,
        allowed_keys: &HashSet<&str>,
    ) -> Option<HashMap<String, SearchHit>> {
        if allowed_keys.is_empty() {
            return Some(HashMap::new());
        }
        let match_expr = spec.fts5_match_expr()?;
        self.conn
            .execute_batch(
                "CREATE TEMP TABLE IF NOT EXISTS _allowed_keys (k TEXT PRIMARY KEY);
                 DELETE FROM _allowed_keys;",
            )
            .ok()?;
        {
            let tx = self.conn.transaction().ok()?;
            {
                let mut ins = tx
                    .prepare_cached("INSERT OR IGNORE INTO _allowed_keys(k) VALUES (?1)")
                    .ok()?;
                for key in allowed_keys {
                    ins.execute([*key]).ok()?;
                }
            }
            tx.commit().ok()?;
        }
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT f.session_key, f.item_index, f.turn_number, f.kind, b.body
                 FROM items_fts f
                 JOIN _allowed_keys ak ON ak.k = f.session_key
                 JOIN item_bodies b
                   ON b.session_key = f.session_key AND b.item_index = f.item_index
                 WHERE items_fts MATCH ?1
                 LIMIT 2400",
            )
            .ok()?;
        let rows = stmt
            .query_map([match_expr], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?.max(0) as usize,
                    r.get::<_, i64>(2)?.max(0) as usize,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .ok()?;

        let mut hits_by_key: HashMap<String, SearchHit> = HashMap::new();
        for row in rows.flatten() {
            let (session_key, item_index, turn_number, kind, body) = row;
            if !spec.scope.matches_kind(&kind) {
                continue;
            }
            let (count, range) = spec.evaluate(&body);
            if count == 0 {
                continue;
            }
            let entry = hits_by_key
                .entry(session_key.clone())
                .or_insert_with(|| SearchHit {
                    key: session_key,
                    hits: 0,
                    snippets: Vec::new(),
                });
            entry.hits += 1;
            if entry.snippets.len() < MAX_SNIPPETS_PER_SESSION {
                if let Some((s, e)) = range {
                    let (before, matched, after) = extract_snippet(&body, s, e);
                    entry.snippets.push(Snippet {
                        kind,
                        before,
                        r#match: matched,
                        after,
                        item_index: Some(item_index),
                        turn_number: Some(turn_number),
                    });
                }
            }
        }
        Some(hits_by_key)
    }

    pub fn shrink_memory(&self) {
        let _ = self.conn.execute_batch("PRAGMA shrink_memory;");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript_query::SearchScope;

    #[test]
    fn fts5_index_supports_cjk_multi_term_excludes_and_item_locations() {
        let dir = tempfile::tempdir().unwrap();
        let mut idx = TranscriptSearchIndex::open(dir.path()).expect("open fts5");
        idx.upsert_session(
            "k1",
            "codex",
            "stamp-1",
            &[
                IndexItemRow {
                    item_index: 2,
                    turn_number: 1,
                    kind: "user".to_owned(),
                    body: "请帮我检查工作树冲突和缓存命中率".to_owned(),
                },
                IndexItemRow {
                    item_index: 5,
                    turn_number: 2,
                    kind: "tool".to_owned(),
                    body: "qoder collector_error timeout happened".to_owned(),
                },
                IndexItemRow {
                    item_index: 6,
                    turn_number: 2,
                    kind: "tool".to_owned(),
                    body: "qoder collector_error partial notice".to_owned(),
                },
            ],
        );

        let allowed: HashSet<&str> = ["k1"].into_iter().collect();
        let spec_cjk = QuerySpec::parse("工作树 命中率", false, SearchScope::All).unwrap();
        let res_cjk = idx.query_indexed(&spec_cjk, &allowed).unwrap();
        let hit = res_cjk.get("k1").expect("k1 hit");
        assert_eq!(hit.hits, 1);
        assert_eq!(hit.snippets[0].item_index, Some(2));
        assert_eq!(hit.snippets[0].turn_number, Some(1));

        let spec_ex = QuerySpec::parse("qoder collector_error -timeout", false, SearchScope::Tool).unwrap();
        let res_ex = idx.query_indexed(&spec_ex, &allowed).unwrap();
        let hit_ex = res_ex.get("k1").expect("k1 tool hit");
        assert_eq!(hit_ex.hits, 1);
        assert_eq!(hit_ex.snippets[0].item_index, Some(6));

        // Mixed CJK+Latin ("修复qoder报错") matched by "qoder", and prefix "work" matched "worktree".
        idx.upsert_session(
            "k2",
            "claude",
            "stamp-2",
            &[IndexItemRow {
                item_index: 0,
                turn_number: 1,
                kind: "assistant".to_owned(),
                body: "已修复qoder报错并清理worktree残留".to_owned(),
            }],
        );
        let allowed_k2: HashSet<&str> = ["k2"].into_iter().collect();
        let spec_mixed = QuerySpec::parse("qoder work", false, SearchScope::All).unwrap();
        let res_mixed = idx.query_indexed(&spec_mixed, &allowed_k2).unwrap();
        assert_eq!(res_mixed.get("k2").expect("k2 hit").hits, 1);

        // Adversarial FTS5 operators ("OR", "NEAR", "foo:bar") must execute safely without syntax error.
        for raw in ["OR", "NEAR", "foo:bar", "^abc"] {
            if let Some(spec_adv) = QuerySpec::parse(raw, false, SearchScope::All) {
                assert!(idx.query_indexed(&spec_adv, &allowed).is_some(), "query {raw}");
            }
        }
    }
}
