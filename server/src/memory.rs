//! SQLite + FTS5 persistent companion memory for Byrd / Nori.
//!
//! Organizes personal memory into strict Unicode-character-budgeted layers:
//! 1. Core Identity Card (~250 tokens): user profile + explicitly pinned core facts
//! 2. Recent & Working Context (~200 tokens): active working items + recent episodic events (last 14d)
//! 3. Proactive / Explicit Recall (~300 tokens): FTS5 BM25 ranked search over unlimited vault
//!
//! Guarantees:
//! - Safe deletion: exact ID or unambiguous exact/AND match only (never accidental OR-bulk delete)
//! - Full version-chain deletion: forgetting a memory deletes every superseded historical ancestor too
//! - Clean live-session scrub: emits `MemoryChange::Forgotten { ids, phrases }` on delete
//! - Non-destructive versioning: updating an already-superseded ID is rejected (no duplicate active heads)
//! - Duplicate refresh preserves existing FTS5 tags

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::sync::Mutex;
use tokio::sync::broadcast;
use uuid::Uuid;

pub const CORE_IDENTITY_TOKEN_BUDGET: usize = 250;
pub const RECENT_CONTEXT_TOKEN_BUDGET: usize = 200;
pub const RELEVANT_RECALL_TOKEN_BUDGET: usize = 300;
const CHARS_PER_TOKEN: usize = 4;

#[derive(Debug, Clone)]
pub enum MemoryChange {
    Updated,
    /// Carries every deleted memory ID (including superseded chain ancestors) and their text
    /// so active chat/Realtime sessions can scrub forgotten data immediately.
    Forgotten {
        ids: Vec<String>,
        phrases: Vec<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UserProfile {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub city: String,
    #[serde(default)]
    pub timezone: String,
    #[serde(default)]
    pub occupation: String,
    #[serde(default)]
    pub about: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryRecord {
    pub id: String,
    /// One of: "identity", "preference", "relationship", "episodic", "working"
    pub kind: String,
    pub content: String,
    pub tags: String,
    /// "explicit" (user directly asked/edited) or "inferred" (extracted from conversation)
    pub source: String,
    pub confidence: f32,
    pub importance: i64,
    pub pinned: bool,
    pub created_at: String,
    pub confirmed_at: String,
    pub expires_at: Option<String>,
    pub access_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteRecord {
    pub id: i64,
    pub content: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MemorySnapshot {
    pub profile: UserProfile,
    pub memories: Vec<MemoryRecord>,
    pub notes: Vec<NoteRecord>,
    pub total_active: usize,
    pub limit: usize,
    pub offset: usize,
    pub has_more: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewMemoryInput {
    pub kind: String,
    pub content: String,
    #[serde(default)]
    pub tags: String,
    #[serde(default = "default_source")]
    pub source: String,
    #[serde(default = "default_confidence")]
    pub confidence: f32,
    #[serde(default = "default_importance")]
    pub importance: i64,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub expires_in_days: Option<i64>,
    #[serde(default)]
    pub expires_at: Option<String>,
}

fn default_source() -> String {
    "explicit".to_string()
}
fn default_confidence() -> f32 {
    1.0
}
fn default_importance() -> i64 {
    3
}

pub fn normalize_kind(raw: &str) -> &'static str {
    match raw.trim().to_lowercase().as_str() {
        "identity" | "profile" | "fact" => "identity",
        "preference" | "pref" | "style" | "like" | "dislike" => "preference",
        "relationship" | "person" | "people" | "family" | "friend" => "relationship",
        "episodic" | "event" | "plan" | "experience" => "episodic",
        "working" | "project" | "task" | "current" | "temp" | "temporary" => "working",
        _ => "episodic",
    }
}

pub struct MemoryStore {
    conn: Mutex<Connection>,
    changes_tx: broadcast::Sender<MemoryChange>,
}

impl MemoryStore {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let conn = Connection::open(path.as_ref())
            .with_context(|| format!("Failed to open memory DB {:?}", path.as_ref()))?;
        Self::init_conn(conn)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init_conn(conn)
    }

    fn init_conn(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;

             CREATE TABLE IF NOT EXISTS profile (
                 id INTEGER PRIMARY KEY CHECK (id = 1),
                 name TEXT NOT NULL DEFAULT '',
                 city TEXT NOT NULL DEFAULT '',
                 timezone TEXT NOT NULL DEFAULT '',
                 occupation TEXT NOT NULL DEFAULT '',
                 about TEXT NOT NULL DEFAULT '',
                 updated_at TEXT NOT NULL
             );

             INSERT OR IGNORE INTO profile (id, name, city, timezone, occupation, about, updated_at)
             VALUES (1, '', '', '', '', '', datetime('now'));

             CREATE TABLE IF NOT EXISTS memories (
                 id TEXT PRIMARY KEY,
                 kind TEXT NOT NULL,
                 content TEXT NOT NULL,
                 tags TEXT NOT NULL DEFAULT '',
                 source TEXT NOT NULL DEFAULT 'explicit',
                 confidence REAL NOT NULL DEFAULT 1.0,
                 importance INTEGER NOT NULL DEFAULT 3,
                 pinned INTEGER NOT NULL DEFAULT 0,
                 created_at TEXT NOT NULL,
                 confirmed_at TEXT NOT NULL,
                 expires_at TEXT,
                 superseded_by TEXT,
                 access_count INTEGER NOT NULL DEFAULT 0,
                 last_accessed_at TEXT
             );

             CREATE INDEX IF NOT EXISTS idx_memories_active
                 ON memories (kind, pinned, superseded_by, expires_at);

             CREATE INDEX IF NOT EXISTS idx_memories_superseded
                 ON memories (superseded_by);

             CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
                 mem_id UNINDEXED,
                 content,
                 tags,
                 kind
             );

             CREATE TABLE IF NOT EXISTS notes (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 content TEXT NOT NULL,
                 created_at TEXT NOT NULL
             );",
        )
        .context("Failed to initialize SQLite FTS5 memory schema")?;

        let (changes_tx, _) = broadcast::channel(64);
        Ok(Self {
            conn: Mutex::new(conn),
            changes_tx,
        })
    }

    pub fn subscribe_changes(&self) -> broadcast::Receiver<MemoryChange> {
        self.changes_tx.subscribe()
    }

    fn notify(&self, event: MemoryChange) {
        let _ = self.changes_tx.send(event);
    }

    pub fn get_profile(&self) -> Result<UserProfile> {
        let conn = self.conn.lock().map_err(|_| anyhow!("memory DB lock poisoned"))?;
        let profile = conn.query_row(
            "SELECT name, city, timezone, occupation, about FROM profile WHERE id = 1",
            [],
            |r| {
                Ok(UserProfile {
                    name: r.get(0)?,
                    city: r.get(1)?,
                    timezone: r.get(2)?,
                    occupation: r.get(3)?,
                    about: r.get(4)?,
                })
            },
        )?;
        Ok(profile)
    }

    pub fn update_profile(&self, p: UserProfile) -> Result<UserProfile> {
        let now = Utc::now().to_rfc3339();
        {
            let conn = self.conn.lock().map_err(|_| anyhow!("memory DB lock poisoned"))?;
            conn.execute(
                "UPDATE profile SET name = ?1, city = ?2, timezone = ?3, occupation = ?4, about = ?5, updated_at = ?6 WHERE id = 1",
                params![
                    p.name.trim(),
                    p.city.trim(),
                    p.timezone.trim(),
                    p.occupation.trim(),
                    p.about.trim(),
                    now
                ],
            )?;
        }
        self.notify(MemoryChange::Updated);
        self.get_profile()
    }

    pub fn remember(&self, input: NewMemoryInput) -> Result<MemoryRecord> {
        let content = input.content.trim().to_string();
        if content.is_empty() {
            return Err(anyhow!("Memory content cannot be empty"));
        }
        let kind = normalize_kind(&input.kind).to_string();
        let tags = input.tags.trim().to_string();
        let source = if input.source.trim().eq_ignore_ascii_case("inferred") {
            "inferred".to_string()
        } else {
            "explicit".to_string()
        };
        let confidence = input.confidence.clamp(0.1, 1.0);
        let importance = input.importance.clamp(1, 5);
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let expires_at = if let Some(explicit_exp) = input
            .expires_at
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(explicit_exp.to_string())
        } else if let Some(days) = input.expires_in_days {
            if days > 0 {
                Some((now + ChronoDuration::days(days.clamp(1, 3650))).to_rfc3339())
            } else {
                None
            }
        } else {
            None
        };

        let id = format!("mem_{}", &Uuid::new_v4().simple().to_string()[..8]);

        {
            let mut conn = self.conn.lock().map_err(|_| anyhow!("memory DB lock poisoned"))?;
            let tx = conn.transaction()?;

            // Exact duplicate check among active memories -> refresh & PRESERVE existing tags in FTS5!
            let existing_id: Option<String> = tx
                .query_row(
                    "SELECT id FROM memories
                     WHERE superseded_by IS NULL
                       AND lower(trim(content)) = lower(trim(?1))
                       AND (expires_at IS NULL OR expires_at > ?2)
                     LIMIT 1",
                    params![&content, &now_str],
                    |r| r.get(0),
                )
                .ok();

            if let Some(eid) = existing_id {
                tx.execute(
                    "UPDATE memories
                     SET kind = ?1, tags = CASE WHEN ?2 = '' THEN tags ELSE ?2 END,
                         importance = max(importance, ?3), pinned = max(pinned, ?4),
                         confirmed_at = ?5, expires_at = COALESCE(?6, expires_at)
                     WHERE id = ?7",
                    params![
                        &kind,
                        &tags,
                        importance,
                        i64::from(input.pinned),
                        &now_str,
                        &expires_at,
                        &eid
                    ],
                )?;
                // Fetch merged row FIRST so preserved tags are written back into FTS5!
                let rec = fetch_memory_by_id(&tx, &eid)?;
                tx.execute("DELETE FROM memories_fts WHERE mem_id = ?1", params![&eid])?;
                tx.execute(
                    "INSERT INTO memories_fts (mem_id, content, tags, kind) VALUES (?1, ?2, ?3, ?4)",
                    params![&rec.id, &rec.content, &rec.tags, &rec.kind],
                )?;
                tx.commit()?;
                drop(conn);
                self.notify(MemoryChange::Updated);
                return Ok(rec);
            }

            tx.execute(
                "INSERT INTO memories
                 (id, kind, content, tags, source, confidence, importance, pinned, created_at, confirmed_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    &id,
                    &kind,
                    &content,
                    &tags,
                    &source,
                    confidence,
                    importance,
                    i64::from(input.pinned),
                    &now_str,
                    &now_str,
                    &expires_at
                ],
            )?;
            tx.execute(
                "INSERT INTO memories_fts (mem_id, content, tags, kind) VALUES (?1, ?2, ?3, ?4)",
                params![&id, &content, &tags, &kind],
            )?;
            let rec = fetch_memory_by_id(&tx, &id)?;
            tx.commit()?;
            drop(conn);
            self.notify(MemoryChange::Updated);
            Ok(rec)
        }
    }

    /// Versions an active memory (marks old row `superseded_by = new_id` and removes it from FTS5).
    /// Rejects already-superseded IDs so two active heads can NEVER be created!
    pub fn update_memory(
        &self,
        id_or_query: &str,
        new_content: &str,
        new_kind: Option<&str>,
        pinned: Option<bool>,
        expires_in_days: Option<i64>,
    ) -> Result<MemoryRecord> {
        let new_content = new_content.trim();
        if new_content.is_empty() {
            return Err(anyhow!("Updated memory content cannot be empty"));
        }

        let target = self.resolve_active_memory(id_or_query)?;
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let new_id = format!("mem_{}", &Uuid::new_v4().simple().to_string()[..8]);
        let kind = new_kind
            .map(normalize_kind)
            .unwrap_or(&target.kind)
            .to_string();
        let pin_val = pinned.unwrap_or(target.pinned);
        let exp = match expires_in_days {
            Some(d) if d > 0 => Some((now + ChronoDuration::days(d.clamp(1, 3650))).to_rfc3339()),
            Some(_) => None,
            None => target.expires_at.clone(),
        };

        {
            let mut conn = self.conn.lock().map_err(|_| anyhow!("memory DB lock poisoned"))?;
            let tx = conn.transaction()?;

            // Atomic guard: refuse to supersede a row that is no longer active.
            let marked = tx.execute(
                "UPDATE memories SET superseded_by = ?1 WHERE id = ?2 AND superseded_by IS NULL",
                params![&new_id, &target.id],
            )?;
            if marked == 0 {
                return Err(anyhow!(
                    "Memory '{}' is already superseded and cannot be updated",
                    target.id
                ));
            }

            tx.execute(
                "INSERT INTO memories
                 (id, kind, content, tags, source, confidence, importance, pinned, created_at, confirmed_at, expires_at)
                 VALUES (?1, ?2, ?3, '', 'explicit', 1.0, ?4, ?5, ?6, ?7, ?8)",
                params![
                    &new_id,
                    &kind,
                    new_content,
                    target.importance,
                    i64::from(pin_val),
                    &now_str,
                    &now_str,
                    &exp
                ],
            )?;
            tx.execute(
                "DELETE FROM memories_fts WHERE mem_id = ?1",
                params![&target.id],
            )?;
            tx.execute(
                "INSERT INTO memories_fts (mem_id, content, tags, kind) VALUES (?1, ?2, '', ?3)",
                params![&new_id, new_content, &kind],
            )?;
            let rec = fetch_memory_by_id(&tx, &new_id)?;
            tx.commit()?;
            drop(conn);
            self.notify(MemoryChange::Updated);
            Ok(rec)
        }
    }

    pub fn set_pinned(&self, id: &str, pinned: bool) -> Result<MemoryRecord> {
        let rec = {
            let conn = self.conn.lock().map_err(|_| anyhow!("memory DB lock poisoned"))?;
            let changed = conn.execute(
                "UPDATE memories SET pinned = ?1 WHERE id = ?2 AND superseded_by IS NULL",
                params![i64::from(pinned), id],
            )?;
            if changed == 0 {
                return Err(anyhow!("Active memory '{id}' not found"));
            }
            fetch_memory_by_id(&conn, id)?
        };
        self.notify(MemoryChange::Updated);
        Ok(rec)
    }

    /// Safely forgets ONE resolved memory AND its entire `superseded_by` version history chain!
    /// Never performs broad OR-matching bulk deletion: if a phrase matches multiple active memories,
    /// returns an explicit disambiguation error listing candidate IDs.
    pub fn forget(&self, id_or_query: &str) -> Result<usize> {
        let q = id_or_query.trim();
        if q.is_empty() {
            return Err(anyhow!("Specify a memory ID or exact phrase to forget"));
        }

        let (deleted_ids, deleted_phrases) = {
            let mut conn = self.conn.lock().map_err(|_| anyhow!("memory DB lock poisoned"))?;
            let tx = conn.transaction()?;

            // 1. Direct ID match (works even if targeting any node in a version chain)
            let direct_exists: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM memories WHERE id = ?1)",
                    params![q],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap_or(0)
                != 0;

            let seed_id = if direct_exists {
                Some(q.to_string())
            } else {
                // 2. Exact case-insensitive content match among active memories
                let exact_matches: Vec<(String, String)> = {
                    let mut stmt = tx.prepare(
                        "SELECT id, content FROM memories
                         WHERE superseded_by IS NULL AND lower(trim(content)) = lower(trim(?1))",
                    )?;
                    let matched: Vec<(String, String)> = stmt
                        .query_map(params![q], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .flatten()
                        .collect();
                    matched
                };

                if exact_matches.len() == 1 {
                    Some(exact_matches[0].0.clone())
                } else if exact_matches.len() > 1 {
                    return Err(ambiguous_forget_error(q, &exact_matches));
                } else {
                    // 3. Strict AND-all-terms match (NEVER OR!) among active memories
                    let mut candidates: Vec<(String, String)> = Vec::new();
                    if let Some(and_fts) = build_fts_and_query(q) {
                        if let Ok(mut stmt) = tx.prepare(
                            "SELECT m.id, m.content
                             FROM memories_fts f
                             JOIN memories m ON m.id = f.mem_id
                             WHERE memories_fts MATCH ?1 AND m.superseded_by IS NULL
                             LIMIT 10",
                        ) {
                            if let Ok(rows) =
                                stmt.query_map(params![and_fts], |r| Ok((r.get(0)?, r.get(1)?)))
                            {
                                candidates.extend(rows.flatten());
                            }
                        }
                    }
                    if candidates.is_empty() {
                        let like = format!("%{}%", q.to_lowercase());
                        let mut stmt = tx.prepare(
                            "SELECT id, content FROM memories
                             WHERE superseded_by IS NULL
                               AND (lower(content) LIKE ?1 OR lower(tags) LIKE ?1)
                             LIMIT 10",
                        )?;
                        candidates.extend(
                            stmt.query_map(params![like], |r| Ok((r.get(0)?, r.get(1)?)))?
                                .flatten(),
                        );
                    }

                    match candidates.len() {
                        0 => None,
                        1 => Some(candidates[0].0.clone()),
                        _ => return Err(ambiguous_forget_error(q, &candidates)),
                    }
                }
            };

            let Some(seed) = seed_id else {
                return Ok(0);
            };

            // Walk the ENTIRE version chain (ancestors AND descendants) so NO historical version survives!
            let chain = collect_version_chain(&tx, &seed)?;
            let mut ids = Vec::with_capacity(chain.len());
            let mut phrases = Vec::with_capacity(chain.len());
            for (cid, content) in chain {
                tx.execute("DELETE FROM memories WHERE id = ?1", params![&cid])?;
                let _ = tx.execute("DELETE FROM memories_fts WHERE mem_id = ?1", params![&cid]);
                ids.push(cid);
                phrases.push(content);
            }
            tx.commit()?;
            (ids, phrases)
        };

        let removed = deleted_ids.len();
        if removed > 0 {
            self.notify(MemoryChange::Forgotten {
                ids: deleted_ids,
                phrases: deleted_phrases,
            });
        }
        Ok(removed)
    }

    /// Ranked FTS5 BM25 search over active, non-expired memories (with LIKE fallback).
    pub fn search(
        &self,
        query: &str,
        kind_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>> {
        let q = query.trim();
        if q.is_empty() {
            return self.list_active(kind_filter, limit, 0);
        }

        let now = Utc::now().to_rfc3339();
        let lim = limit.clamp(1, 50) as i64;
        let norm_kind = kind_filter
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
            .map(normalize_kind);

        let conn = self.conn.lock().map_err(|_| anyhow!("memory DB lock poisoned"))?;
        let mut results: Vec<MemoryRecord> = Vec::new();

        // 1. Primary: SQLite FTS5 BM25 ranked search weighted by importance & pin
        if let Some(fts_q) = build_fts_or_query(q) {
            let sql = "SELECT m.id, m.kind, m.content, m.tags, m.source, m.confidence,
                              m.importance, m.pinned, m.created_at, m.confirmed_at,
                              m.expires_at, m.access_count
                       FROM memories_fts f
                       JOIN memories m ON m.id = f.mem_id
                       WHERE memories_fts MATCH ?1
                         AND m.superseded_by IS NULL
                         AND (m.expires_at IS NULL OR m.expires_at > ?2)
                         AND (?3 IS NULL OR m.kind = ?3)
                       ORDER BY (bm25(memories_fts) - (m.importance * 0.35) - (m.pinned * 0.5)) ASC,
                                m.confirmed_at DESC
                       LIMIT ?4";
            if let Ok(mut stmt) = conn.prepare(sql) {
                if let Ok(rows) = stmt.query_map(params![fts_q, &now, norm_kind, lim], row_to_memory) {
                    results.extend(rows.flatten());
                }
            }
        }

        // 2. Fallback: substring LIKE match if FTS5 had 0 hits
        if results.is_empty() {
            let like = format!("%{}%", q.to_lowercase());
            let sql = "SELECT id, kind, content, tags, source, confidence,
                              importance, pinned, created_at, confirmed_at,
                              expires_at, access_count
                       FROM memories
                       WHERE superseded_by IS NULL
                         AND (expires_at IS NULL OR expires_at > ?1)
                         AND (?2 IS NULL OR kind = ?2)
                         AND (lower(content) LIKE ?3 OR lower(tags) LIKE ?3)
                       ORDER BY pinned DESC, importance DESC, confirmed_at DESC
                       LIMIT ?4";
            let mut stmt = conn.prepare(sql)?;
            let rows = stmt.query_map(params![&now, norm_kind, like, lim], row_to_memory)?;
            results.extend(rows.flatten());
        }

        // Bump access counters for retrieved rows
        for rec in &results {
            let _ = conn.execute(
                "UPDATE memories SET access_count = access_count + 1, last_accessed_at = ?1 WHERE id = ?2",
                params![&now, &rec.id],
            );
        }

        Ok(results)
    }

    pub fn list_active(
        &self,
        kind_filter: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<MemoryRecord>> {
        let now = Utc::now().to_rfc3339();
        let lim = limit.clamp(1, 200) as i64;
        let off = offset as i64;
        let norm_kind = kind_filter
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
            .map(normalize_kind);

        let conn = self.conn.lock().map_err(|_| anyhow!("memory DB lock poisoned"))?;
        let mut stmt = conn.prepare(
            "SELECT id, kind, content, tags, source, confidence,
                    importance, pinned, created_at, confirmed_at,
                    expires_at, access_count
             FROM memories
             WHERE superseded_by IS NULL
               AND (expires_at IS NULL OR expires_at > ?1)
               AND (?2 IS NULL OR kind = ?2)
             ORDER BY pinned DESC, importance DESC, confirmed_at DESC
             LIMIT ?3 OFFSET ?4",
        )?;
        let rows = stmt.query_map(params![&now, norm_kind, lim, off], row_to_memory)?;
        Ok(rows.flatten().collect())
    }

    /// Persistent voice notes backed by SQLite.
    pub fn save_note(&self, content: &str) -> Result<NoteRecord> {
        let text = content.trim();
        if text.is_empty() {
            return Err(anyhow!("Note cannot be empty"));
        }
        let now = Utc::now().to_rfc3339();
        let id = {
            let conn = self.conn.lock().map_err(|_| anyhow!("memory DB lock poisoned"))?;
            conn.execute(
                "INSERT INTO notes (content, created_at) VALUES (?1, ?2)",
                params![text, &now],
            )?;
            conn.last_insert_rowid()
        };
        self.notify(MemoryChange::Updated);
        Ok(NoteRecord {
            id,
            content: text.to_string(),
            created_at: now,
        })
    }

    pub fn list_notes(&self, limit: usize) -> Result<Vec<NoteRecord>> {
        let conn = self.conn.lock().map_err(|_| anyhow!("memory DB lock poisoned"))?;
        let mut stmt = conn.prepare(
            "SELECT id, content, created_at FROM notes ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit.clamp(1, 50) as i64], |r| {
            Ok(NoteRecord {
                id: r.get(0)?,
                content: r.get(1)?,
                created_at: r.get(2)?,
            })
        })?;
        Ok(rows.flatten().collect())
    }

    pub fn delete_note(&self, id: i64) -> Result<bool> {
        let deleted_content: Option<String> = {
            let conn = self.conn.lock().map_err(|_| anyhow!("memory DB lock poisoned"))?;
            let content: Option<String> = conn
                .query_row("SELECT content FROM notes WHERE id = ?1", params![id], |r| {
                    r.get(0)
                })
                .ok();
            let changed = conn.execute("DELETE FROM notes WHERE id = ?1", params![id])?;
            if changed > 0 {
                content
            } else {
                None
            }
        };
        if let Some(phrase) = deleted_content {
            self.notify(MemoryChange::Forgotten {
                ids: vec![format!("note_{id}")],
                phrases: vec![phrase],
            });
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn snapshot(
        &self,
        query: Option<&str>,
        kind_filter: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<MemorySnapshot> {
        let profile = self.get_profile()?;
        let page_limit = limit.clamp(1, 100);
        let memories = match query.map(str::trim).filter(|s| !s.is_empty()) {
            Some(q) => self.search(q, kind_filter, page_limit)?,
            None => self.list_active(kind_filter, page_limit, offset)?,
        };
        let notes = self.list_notes(30)?;
        let norm_kind = kind_filter
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
            .map(normalize_kind);
        let total_active = {
            let now = Utc::now().to_rfc3339();
            let conn = self.conn.lock().map_err(|_| anyhow!("memory DB lock poisoned"))?;
            conn.query_row(
                "SELECT COUNT(*) FROM memories
                 WHERE superseded_by IS NULL
                   AND (expires_at IS NULL OR expires_at > ?1)
                   AND (?2 IS NULL OR kind = ?2)",
                params![&now, norm_kind],
                |r| r.get::<_, i64>(0),
            )? as usize
        };
        let has_more = query.map(str::trim).unwrap_or("").is_empty()
            && (offset + memories.len() < total_active);

        Ok(MemorySnapshot {
            profile,
            memories,
            notes,
            total_active,
            limit: page_limit,
            offset,
            has_more,
        })
    }

    /// Builds the strictly budgeted Core Identity + Recent Context prompt section.
    pub fn build_system_memory_prompt(&self) -> String {
        let mut sections = Vec::new();

        let core = self.build_core_identity_block(CORE_IDENTITY_TOKEN_BUDGET);
        if !core.is_empty() {
            sections.push(format!("USER CORE IDENTITY:\n{core}"));
        }

        let recent = self.build_recent_context_block(RECENT_CONTEXT_TOKEN_BUDGET);
        if !recent.is_empty() {
            sections.push(format!(
                "RECENT & ACTIVE CONTEXT (bring up naturally when relevant):\n{recent}"
            ));
        }

        sections.join("\n\n")
    }

    /// Tier 1: Core Identity (~250 tokens hard cap).
    /// ONLY includes profile fields + explicitly `pinned = 1` memories so Unpin always works!
    pub fn build_core_identity_block(&self, max_tokens: usize) -> String {
        let max_chars = max_tokens * CHARS_PER_TOKEN;
        let mut lines: Vec<String> = Vec::new();

        if let Ok(p) = self.get_profile() {
            if !p.name.is_empty() {
                lines.push(format!("- Name: {}", p.name));
            }
            if !p.city.is_empty() {
                lines.push(format!("- Home city: {}", p.city));
            }
            if !p.timezone.is_empty() {
                lines.push(format!("- Timezone: {}", p.timezone));
            }
            if !p.occupation.is_empty() {
                lines.push(format!("- Occupation: {}", p.occupation));
            }
            if !p.about.is_empty() {
                lines.push(format!("- About: {}", p.about));
            }
        }

        let now = Utc::now().to_rfc3339();
        if let Ok(conn) = self.conn.lock() {
            if let Ok(mut stmt) = conn.prepare(
                "SELECT id, kind, content, tags, source, confidence, importance, pinned, created_at, confirmed_at, expires_at, access_count
                 FROM memories
                 WHERE superseded_by IS NULL
                   AND (expires_at IS NULL OR expires_at > ?1)
                   AND pinned = 1
                 ORDER BY importance DESC, confirmed_at DESC
                 LIMIT 12",
            ) {
                if let Ok(rows) = stmt.query_map(params![&now], row_to_memory) {
                    for rec in rows.flatten() {
                        lines.push(format!("- [{}] {}", rec.kind, rec.content));
                    }
                }
            }
        }

        join_within_budget(&lines, max_chars, 220)
    }

    /// Tier 2: Recent & Working Context (~200 tokens hard cap) for cross-session continuity.
    pub fn build_recent_context_block(&self, max_tokens: usize) -> String {
        let max_chars = max_tokens * CHARS_PER_TOKEN;
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let cutoff = (now - ChronoDuration::days(14)).to_rfc3339();

        let mut lines: Vec<String> = Vec::new();
        if let Ok(conn) = self.conn.lock() {
            if let Ok(mut stmt) = conn.prepare(
                "SELECT id, kind, content, tags, source, confidence, importance, pinned, created_at, confirmed_at, expires_at, access_count
                 FROM memories
                 WHERE superseded_by IS NULL
                   AND (expires_at IS NULL OR expires_at > ?1)
                   AND (
                       kind = 'working'
                       OR (kind = 'episodic' AND confirmed_at >= ?2)
                   )
                 ORDER BY CASE WHEN kind = 'working' THEN 0 ELSE 1 END, confirmed_at DESC, importance DESC
                 LIMIT 10",
            ) {
                if let Ok(rows) = stmt.query_map(params![&now_str, &cutoff], row_to_memory) {
                    for rec in rows.flatten() {
                        let date_label = short_date(&rec.confirmed_at);
                        lines.push(format!("- [{} · {}] {}", rec.kind, date_label, rec.content));
                    }
                }
            }
        }

        join_within_budget(&lines, max_chars, 200)
    }

    /// Tier 3: Shared budgeted recall formatter used by BOTH proactive recall AND `recall_memory` tool.
    /// Clamps individual oversized entries so one huge memory NEVER suppresses subsequent matches!
    pub fn build_relevant_recall_block(
        &self,
        user_text: &str,
        kind_filter: Option<&str>,
        max_tokens: usize,
    ) -> Option<String> {
        let hits = self.search(user_text, kind_filter, 5).ok()?;
        if hits.is_empty() {
            return None;
        }
        let max_chars = max_tokens * CHARS_PER_TOKEN;
        let per_item_cap = (max_chars / 2).clamp(160, 320);
        let lines: Vec<String> = hits
            .into_iter()
            .map(|r| format!("- [{} · {} · id={}] {}", r.kind, r.source, r.id, r.content))
            .collect();
        let block = join_within_budget(&lines, max_chars, per_item_cap);
        if block.is_empty() {
            None
        } else {
            Some(block)
        }
    }

    fn resolve_active_memory(&self, id_or_query: &str) -> Result<MemoryRecord> {
        let q = id_or_query.trim();
        if q.is_empty() {
            return Err(anyhow!("Memory ID or search phrase is required"));
        }
        {
            let conn = self.conn.lock().map_err(|_| anyhow!("memory DB lock poisoned"))?;
            // Check if the caller passed a direct ID (active OR already superseded)
            if let Ok((rec, superseded_by)) = conn.query_row(
                "SELECT id, kind, content, tags, source, confidence, importance, pinned, created_at, confirmed_at, expires_at, access_count, superseded_by
                 FROM memories WHERE id = ?1",
                params![q],
                |r| Ok((row_to_memory(r)?, r.get::<_, Option<String>>(12)?)),
            ) {
                if let Some(newer) = superseded_by {
                    return Err(anyhow!(
                        "Memory '{}' was already superseded by '{}'; update the active memory instead",
                        rec.id,
                        newer
                    ));
                }
                return Ok(rec);
            }
        }
        let hits = self.search(q, None, 1)?;
        hits.into_iter()
            .next()
            .ok_or_else(|| anyhow!("No matching active memory found for '{q}'"))
    }
}

/// Walks a memory's full `superseded_by` version chain (both ancestors and descendants).
fn collect_version_chain(conn: &Connection, seed_id: &str) -> Result<Vec<(String, String)>> {
    let mut visited: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    let mut out: Vec<(String, String)> = Vec::new();
    queue.push_back(seed_id.to_string());

    while let Some(cur) = queue.pop_front() {
        if !visited.insert(cur.clone()) {
            continue;
        }
        if let Ok((content, next_id)) = conn.query_row(
            "SELECT content, superseded_by FROM memories WHERE id = ?1",
            params![&cur],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
        ) {
            out.push((cur.clone(), content));
            if let Some(nxt) = next_id {
                if !visited.contains(&nxt) {
                    queue.push_back(nxt);
                }
            }
        }
        if let Ok(mut stmt) = conn.prepare("SELECT id FROM memories WHERE superseded_by = ?1") {
            if let Ok(rows) = stmt.query_map(params![&cur], |r| r.get::<_, String>(0)) {
                for prev in rows.flatten() {
                    if !visited.contains(&prev) {
                        queue.push_back(prev);
                    }
                }
            }
        }
    }
    Ok(out)
}

fn ambiguous_forget_error(query: &str, matches: &[(String, String)]) -> anyhow::Error {
    let preview: Vec<String> = matches
        .iter()
        .take(5)
        .map(|(id, c)| format!("{id}: '{}'", clamp_chars(c, 50)))
        .collect();
    anyhow!(
        "Refused bulk delete: '{}' matched {} active memories ({}). Pass the exact memory ID.",
        query,
        matches.len(),
        preview.join(", ")
    )
}

fn fetch_memory_by_id(conn: &Connection, id: &str) -> Result<MemoryRecord> {
    conn.query_row(
        "SELECT id, kind, content, tags, source, confidence, importance, pinned, created_at, confirmed_at, expires_at, access_count
         FROM memories WHERE id = ?1",
        params![id],
        row_to_memory,
    )
    .map_err(|_| anyhow!("Memory '{id}' not found"))
}

fn row_to_memory(r: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryRecord> {
    Ok(MemoryRecord {
        id: r.get(0)?,
        kind: r.get(1)?,
        content: r.get(2)?,
        tags: r.get(3)?,
        source: r.get(4)?,
        confidence: r.get(5)?,
        importance: r.get(6)?,
        pinned: r.get::<_, i64>(7)? != 0,
        created_at: r.get(8)?,
        confirmed_at: r.get(9)?,
        expires_at: r.get(10)?,
        access_count: r.get(11)?,
    })
}

fn extract_query_terms(raw: &str) -> Vec<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "that", "this", "with", "from", "have", "what", "when", "where",
        "about", "your", "you", "are", "was", "were", "can", "could", "would", "should", "did",
        "does", "hey", "nori", "please", "tell", "remember", "know", "into",
    ];
    let mut terms: Vec<String> = Vec::new();
    for word in raw.split(|c: char| !c.is_alphanumeric()) {
        let w = word.trim().to_lowercase();
        if w.len() >= 2 && !STOP.contains(&w.as_str()) && !terms.contains(&w) {
            terms.push(w);
            if terms.len() >= 8 {
                break;
            }
        }
    }
    terms
}

/// Broad OR-query for ranked BM25 retrieval (never used for deletion!).
fn build_fts_or_query(raw: &str) -> Option<String> {
    let terms = extract_query_terms(raw);
    if terms.is_empty() {
        None
    } else {
        Some(
            terms
                .into_iter()
                .map(|w| format!("\"{w}\"*"))
                .collect::<Vec<_>>()
                .join(" OR "),
        )
    }
}

/// Strict AND-query for safe disambiguated forget resolution.
fn build_fts_and_query(raw: &str) -> Option<String> {
    let terms = extract_query_terms(raw);
    if terms.is_empty() {
        None
    } else {
        Some(
            terms
                .into_iter()
                .map(|w| format!("\"{w}\"*"))
                .collect::<Vec<_>>()
                .join(" AND "),
        )
    }
}

fn clamp_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else if max_chars <= 1 {
        "…".to_string()
    } else {
        let mut out: String = s.chars().take(max_chars - 1).collect();
        out.push('…');
        out
    }
}

/// Joins lines within a Unicode character budget, clamping oversized individual lines
/// and skipping (never breaking) if an entry doesn't fit so subsequent relevant entries still appear.
fn join_within_budget(lines: &[String], max_chars: usize, per_item_max_chars: usize) -> String {
    let mut out = String::new();
    let mut used_chars = 0usize;
    for raw_line in lines {
        let line = clamp_chars(raw_line, per_item_max_chars.min(max_chars));
        let line_chars = line.chars().count();
        let extra = if used_chars == 0 {
            line_chars
        } else {
            line_chars + 1
        };
        if used_chars + extra > max_chars {
            continue;
        }
        if used_chars > 0 {
            out.push('\n');
            used_chars += 1;
        }
        out.push_str(&line);
        used_chars += line_chars;
    }
    out
}

fn short_date(rfc3339: &str) -> String {
    DateTime::parse_from_rfc3339(rfc3339)
        .map(|dt| dt.format("%b %d").to_string())
        .unwrap_or_else(|_| "recent".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem(kind: &str, content: &str, tags: &str, importance: i64, pinned: bool) -> NewMemoryInput {
        NewMemoryInput {
            kind: kind.into(),
            content: content.into(),
            tags: tags.into(),
            source: "explicit".into(),
            confidence: 1.0,
            importance,
            pinned,
            expires_in_days: None,
            expires_at: None,
        }
    }

    #[test]
    fn fts5_bm25_recalls_relevant_memories_and_respects_expiration() {
        let store = MemoryStore::open_in_memory().unwrap();
        store
            .remember(mem("identity", "Alex lives in Bangalore", "home city", 5, true))
            .unwrap();
        store
            .remember(NewMemoryInput {
                expires_in_days: Some(7),
                ..mem("working", "Visiting Berlin for a conference this week", "travel berlin", 4, false)
            })
            .unwrap();
        store
            .remember(NewMemoryInput {
                expires_at: Some("2020-01-01T00:00:00Z".into()),
                ..mem("working", "Expired trip to Tokyo", "travel tokyo", 3, false)
            })
            .unwrap();

        let bangalore_hits = store.search("Bangalore", None, 5).unwrap();
        assert_eq!(bangalore_hits.len(), 1);
        assert!(store.search("Tokyo", None, 5).unwrap().is_empty());
        assert!(store.build_core_identity_block(250).contains("Alex lives in Bangalore"));
        assert!(store.build_recent_context_block(200).contains("Visiting Berlin"));
    }

    #[test]
    fn regression_forget_never_deletes_unrelated_memories() {
        let store = MemoryStore::open_in_memory().unwrap();
        store.remember(mem("relationship", "Mom likes gardening", "", 3, false)).unwrap();
        store.remember(mem("relationship", "Dad likes cycling", "", 3, false)).unwrap();
        store.remember(mem("relationship", "Mom works in education", "", 3, false)).unwrap();

        // Ambiguous phrase matching 2 active memories must refuse bulk delete
        let err = store.forget("Mom").unwrap_err();
        assert!(err.to_string().contains("Refused bulk delete"));

        // Exact phrase deletes ONLY the intended memory
        let deleted = store.forget("Mom likes gardening").unwrap();
        assert_eq!(deleted, 1);

        let remaining = store.list_active(None, 20, 0).unwrap();
        assert_eq!(remaining.len(), 2, "must not delete Dad or Mom's job!");
        assert!(remaining.iter().any(|m| m.content == "Dad likes cycling"));
        assert!(remaining.iter().any(|m| m.content == "Mom works in education"));
    }

    #[test]
    fn regression_forget_deletes_entire_superseded_version_chain_from_sqlite() {
        let store = MemoryStore::open_in_memory().unwrap();
        let m1 = store.remember(mem("preference", "Prefers coffee", "drink", 4, true)).unwrap();
        let m2 = store.update_memory(&m1.id, "Prefers tea", None, None, None).unwrap();

        let deleted = store.forget(&m2.id).unwrap();
        assert_eq!(deleted, 2, "both active tea AND historical coffee rows must be deleted");

        // Verify directly in raw SQLite table that ZERO rows remain!
        let conn = store.conn.lock().unwrap();
        let total_rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))
            .unwrap();
        assert_eq!(total_rows, 0, "historical coffee version must not survive in SQLite");
    }

    #[test]
    fn regression_unpinning_removes_high_importance_memory_from_core_identity() {
        let store = MemoryStore::open_in_memory().unwrap();
        let m = store
            .remember(mem("identity", "Secret project codename Orion", "", 5, true))
            .unwrap();
        assert!(store.build_core_identity_block(250).contains("Orion"));

        store.set_pinned(&m.id, false).unwrap();
        assert!(
            !store.build_core_identity_block(250).contains("Orion"),
            "unpinned high-importance memory must leave Core Identity"
        );
    }

    #[test]
    fn regression_updating_superseded_id_is_rejected_preventing_duplicate_active_heads() {
        let store = MemoryStore::open_in_memory().unwrap();
        let m1 = store.remember(mem("preference", "Prefers coffee", "", 3, false)).unwrap();
        let _m2 = store.update_memory(&m1.id, "Prefers tea", None, None, None).unwrap();

        let err = store.update_memory(&m1.id, "Prefers matcha", None, None, None);
        assert!(err.is_err(), "updating an already-superseded ID must fail");

        let active = store.list_active(None, 20, 0).unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].content, "Prefers tea");
    }

    #[test]
    fn regression_duplicate_save_without_tags_preserves_fts5_tags() {
        let store = MemoryStore::open_in_memory().unwrap();
        store
            .remember(mem("preference", "Drinks oat latte", "morning barista", 3, false))
            .unwrap();
        // Save same content with empty tags
        store
            .remember(mem("preference", "Drinks oat latte", "", 3, false))
            .unwrap();

        let hits = store.search("barista", None, 5).unwrap();
        assert_eq!(hits.len(), 1, "existing FTS5 tag 'barista' must be preserved");
    }

    #[test]
    fn regression_oversized_memory_does_not_suppress_subsequent_results() {
        let store = MemoryStore::open_in_memory().unwrap();
        let huge = format!("Travel plan details: {}", "x".repeat(1500));
        store.remember(mem("working", &huge, "travel", 5, false)).unwrap();
        store
            .remember(mem("working", "Travel flight departs at 9am sharp", "travel", 4, false))
            .unwrap();

        let block = store.build_relevant_recall_block("travel", None, 150).unwrap(); // 600 chars budget
        assert!(
            block.contains("9am sharp"),
            "second relevant memory must not be suppressed by oversized first memory: {block}"
        );
        assert!(block.chars().count() <= 600);
    }

    #[test]
    fn core_identity_strictly_respects_token_budget() {
        let store = MemoryStore::open_in_memory().unwrap();
        for i in 0..20 {
            store
                .remember(mem(
                    "identity",
                    &format!("Very detailed core identity fact number {i} with extra descriptive words."),
                    "",
                    5,
                    true,
                ))
                .unwrap();
        }
        let block = store.build_core_identity_block(100);
        assert!(block.chars().count() <= 400, "got {} chars", block.chars().count());
        assert!(!block.is_empty());
    }
}
