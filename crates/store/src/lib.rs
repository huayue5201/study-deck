//! SQLite 仓储：会话 / 消息 / 卡片 / 账本。
//! 结构变更走 schema_migrations，增量式、可重放。

use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, Row};
use studydeck_core::{
    Anchor, Card, CardId, CardKind, CardTurn, Depth, Encounter, GlossaryEntry, Mastery, Message,
    MessageStatus, Role, ScopeKind, Session, SessionId, SessionSeed, Topic, TopicEdge, TopicEdgeId,
    TopicEdgeKind, TopicId, TopicNode, TopicNodeId, TopicNodeStatus, TurnRole, TurnStatus,
};

const BASE_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS sessions (
    id         TEXT PRIMARY KEY,
    title      TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT
);
CREATE TABLE IF NOT EXISTS ask_sessions (
    cwd        TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS messages (
    id         TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    role       TEXT NOT NULL,
    text       TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_messages_session ON messages(session_id);
CREATE TABLE IF NOT EXISTS cards (
    id         TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    char_start INTEGER NOT NULL,
    char_end   INTEGER NOT NULL,
    quote      TEXT NOT NULL,
    depth      TEXT NOT NULL,
    question   TEXT NOT NULL,
    answer     TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_cards_session ON cards(session_id);
CREATE TABLE IF NOT EXISTS glossary (
    id         TEXT PRIMARY KEY,
    term       TEXT NOT NULL,
    gist       TEXT NOT NULL,
    depth      TEXT NOT NULL,
    message_id TEXT,
    char_start INTEGER,
    char_end   INTEGER,
    quote      TEXT,
    created_at TEXT NOT NULL
);
"#;

const FTS_SCHEMA: &str = r#"
CREATE VIRTUAL TABLE IF NOT EXISTS glossary_fts USING fts5(term, gist, content='glossary', content_rowid='rowid');
CREATE TRIGGER IF NOT EXISTS glossary_ai AFTER INSERT ON glossary BEGIN
  INSERT INTO glossary_fts(rowid, term, gist) VALUES (new.rowid, new.term, new.gist);
END;
CREATE TRIGGER IF NOT EXISTS glossary_ad AFTER DELETE ON glossary BEGIN
  INSERT INTO glossary_fts(glossary_fts, rowid, term, gist) VALUES('delete', old.rowid, old.term, old.gist);
END;
CREATE TRIGGER IF NOT EXISTS glossary_au AFTER UPDATE ON glossary BEGIN
  INSERT INTO glossary_fts(glossary_fts, rowid, term, gist) VALUES('delete', old.rowid, old.term, old.gist);
  INSERT INTO glossary_fts(rowid, term, gist) VALUES (new.rowid, new.term, new.gist);
END;
"#;

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct StorageCounts {
    pub sessions: i64,
    pub messages: i64,
    pub cards: i64,
    pub entries: i64,
    pub encounters: i64,
    pub turn_usage: i64,
    pub topics: i64,
    /// 数据库文件实际字节数（page_count * page_size）
    pub db_bytes: i64,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct MaintenanceReport {
    pub empty_sessions: usize,
    pub orphan_encounters: usize,
    pub dangling_cards: usize,
    pub orphan_links: usize,
    pub old_turn_usage: usize,
    pub reattached_cards: usize,
    pub vacuumed: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct TopicDeleteResult {
    pub sessions_deleted: usize,
    pub sessions_kept: usize,
    pub edges_removed: usize,
    pub nodes_removed: usize,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SessionUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub turns: u64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SessionOriginSummary {
    pub parent_session_id: String,
    pub parent_title: Option<String>,
    pub message_id: String,
    pub card_id: String,
    pub quote: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SessionSummary {
    pub id: String,
    pub title: Option<String>,
    pub updated_at: DateTime<Utc>,
    pub messages: usize,
    pub topic_id: Option<String>,
    pub topic_title: Option<String>,
    pub origin: Option<SessionOriginSummary>,
}

/// 一次“卡片 -> 学习会话”的展开结果。幂等：重复展开同一张卡返回同一个会话。
#[derive(Debug, Clone, serde::Serialize)]
pub struct Promotion {
    pub session_id: String,
    pub topic_id: Option<String>,
    pub topic: Option<Topic>,
    pub seed: SessionSeed,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct MessageHit {
    pub session_id: String,
    pub session_title: Option<String>,
    pub message_id: String,
    pub role: String,
    pub snippet: String,
    pub created_at: DateTime<Utc>,
}

/// 账本条目 = 概念（去重后的 Entry），附带最近一次遭遇的上下文。
const ENTRY_SELECT: &str = "SELECT e.id, e.term, e.summary, e.mastery, e.created_at, e.updated_at,
    (SELECT COUNT(*) FROM encounters c WHERE c.entry_id = e.id) AS encounter_count,
    (SELECT MAX(c.created_at) FROM encounters c WHERE c.entry_id = e.id) AS last_seen,
    (SELECT c.level FROM encounters c WHERE c.entry_id = e.id ORDER BY c.created_at DESC LIMIT 1) AS last_level,
    (SELECT c.profile_id FROM encounters c WHERE c.entry_id = e.id ORDER BY c.created_at DESC LIMIT 1) AS last_profile,
    (SELECT c.message_id FROM encounters c WHERE c.entry_id = e.id ORDER BY c.created_at DESC LIMIT 1) AS last_message_id,
    (SELECT c.char_start FROM encounters c WHERE c.entry_id = e.id ORDER BY c.created_at DESC LIMIT 1) AS last_char_start,
    (SELECT c.char_end FROM encounters c WHERE c.entry_id = e.id ORDER BY c.created_at DESC LIMIT 1) AS last_char_end,
    (SELECT c.quote FROM encounters c WHERE c.entry_id = e.id ORDER BY c.created_at DESC LIMIT 1) AS last_quote,
    (SELECT c.session_id FROM encounters c WHERE c.entry_id = e.id ORDER BY c.created_at DESC LIMIT 1) AS last_session_id,
    (SELECT c.card_id FROM encounters c WHERE c.entry_id = e.id AND c.card_id IS NOT NULL ORDER BY c.created_at DESC LIMIT 1) AS last_card_id,
    e.next_review_at, e.review_count, e.interval_days
    FROM entries e";

pub struct Store {
    conn: Mutex<Connection>,
    path: std::path::PathBuf,
}

fn ensure_column(conn: &Connection, table: &str, column: &str, decl: &str) -> Result<()> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let exists = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .filter_map(|name| name.ok())
        .any(|name| name == column);
    drop(stmt);
    if !exists {
        conn.execute(
            &format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"),
            [],
        )?;
    }
    Ok(())
}

fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL);",
    )?;

    let steps: &[(i64, fn(&Connection) -> Result<()>)] = &[
        (1, |c| c.execute_batch(BASE_SCHEMA).context("base schema")),
        (2, |c| {
            ensure_column(c, "glossary", "mastery", "TEXT NOT NULL DEFAULT 'unknown'")?;
            ensure_column(c, "glossary", "session_id", "TEXT")?;
            ensure_column(c, "glossary", "updated_at", "TEXT")?;
            ensure_column(c, "sessions", "updated_at", "TEXT")?;
            Ok(())
        }),
        (3, |c| {
            c.execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_glossary_term ON glossary(term);
                 CREATE INDEX IF NOT EXISTS idx_sessions_updated ON sessions(updated_at);",
            )?;
            Ok(())
        }),
        (4, |c| {
            ensure_column(c, "messages", "status", "TEXT NOT NULL DEFAULT 'ok'")?;
            ensure_column(c, "messages", "turn_id", "TEXT")?;
            c.execute_batch("CREATE INDEX IF NOT EXISTS idx_messages_turn ON messages(turn_id);")?;
            Ok(())
        }),
        (5, |c| {
            ensure_column(c, "sessions", "topic_id", "TEXT")?;
            ensure_column(c, "cards", "promoted_session_id", "TEXT")?;
            c.execute_batch(
                "CREATE TABLE IF NOT EXISTS topics (
                    id         TEXT PRIMARY KEY,
                    title      TEXT NOT NULL,
                    summary    TEXT NOT NULL DEFAULT '',
                    depth_goal TEXT NOT NULL,
                    mastery    TEXT NOT NULL DEFAULT 'unknown',
                    created_at TEXT NOT NULL,
                    metadata   TEXT NOT NULL DEFAULT '{}'
                );
                CREATE TABLE IF NOT EXISTS session_seeds (
                    session_id         TEXT PRIMARY KEY,
                    topic_id           TEXT NOT NULL,
                    topic_title        TEXT NOT NULL,
                    source_session_id  TEXT NOT NULL,
                    source_title       TEXT,
                    source_message_id  TEXT NOT NULL,
                    card_id            TEXT NOT NULL,
                    quote              TEXT NOT NULL,
                    context            TEXT NOT NULL DEFAULT '',
                    question           TEXT NOT NULL DEFAULT '',
                    answer             TEXT NOT NULL DEFAULT '',
                    depth              TEXT NOT NULL,
                    metadata           TEXT NOT NULL DEFAULT '{}'
                );
                CREATE TABLE IF NOT EXISTS session_links (
                    parent_session_id TEXT NOT NULL,
                    child_session_id  TEXT NOT NULL,
                    card_id           TEXT,
                    kind              TEXT NOT NULL,
                    metadata          TEXT NOT NULL DEFAULT '{}',
                    created_at        TEXT NOT NULL,
                    PRIMARY KEY (parent_session_id, child_session_id, kind)
                );
                CREATE INDEX IF NOT EXISTS idx_topics_created ON topics(created_at);
                CREATE INDEX IF NOT EXISTS idx_session_seeds_source ON session_seeds(source_session_id);
                CREATE INDEX IF NOT EXISTS idx_session_links_parent ON session_links(parent_session_id);",
            )?;
            Ok(())
        }),
        (6, |c| {
            ensure_column(c, "topics", "outline_md", "TEXT NOT NULL DEFAULT ''")?;
            c.execute_batch(
                "CREATE TABLE IF NOT EXISTS topic_edges (
                    id            TEXT PRIMARY KEY,
                    from_topic_id TEXT NOT NULL,
                    to_topic_id   TEXT NOT NULL,
                    kind          TEXT NOT NULL,
                    note          TEXT NOT NULL DEFAULT '',
                    created_at    TEXT NOT NULL,
                    metadata      TEXT NOT NULL DEFAULT '{}',
                    UNIQUE(from_topic_id, to_topic_id, kind)
                );
                CREATE INDEX IF NOT EXISTS idx_topic_edges_from ON topic_edges(from_topic_id);
                CREATE INDEX IF NOT EXISTS idx_topic_edges_to ON topic_edges(to_topic_id);",
            )?;
            Ok(())
        }),
        (9, |c| {
            c.execute_batch(
                "CREATE TABLE IF NOT EXISTS turn_usage (
                    turn_id           TEXT PRIMARY KEY,
                    session_id        TEXT NOT NULL,
                    prompt_tokens     INTEGER NOT NULL DEFAULT 0,
                    completion_tokens INTEGER NOT NULL DEFAULT 0,
                    rounds            INTEGER NOT NULL DEFAULT 0,
                    created_at        TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_turn_usage_session
                    ON turn_usage(session_id);",
            )?;
            Ok(())
        }),
        (8, |c| {
            c.execute_batch(
                "CREATE TABLE IF NOT EXISTS topic_outline_nodes (
                    id         TEXT PRIMARY KEY,
                    topic_id   TEXT NOT NULL,
                    title      TEXT NOT NULL,
                    status     TEXT NOT NULL DEFAULT 'planned',
                    position   INTEGER NOT NULL,
                    note       TEXT NOT NULL DEFAULT '',
                    created_at TEXT NOT NULL,
                    metadata   TEXT NOT NULL DEFAULT '{}'
                );
                CREATE INDEX IF NOT EXISTS idx_topic_nodes_topic
                    ON topic_outline_nodes(topic_id, position);",
            )?;
            Ok(())
        }),
        (11, |c| {
            // 卡片栈：记录父卡与深度
            ensure_column(c, "cards", "parent_card_id", "TEXT")?;
            ensure_column(c, "cards", "stack_depth", "INTEGER NOT NULL DEFAULT 0")?;
            c.execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_cards_parent ON cards(parent_card_id);",
            )?;
            Ok(())
        }),
        (10, |c| {
            // 卡片模板：记下这张卡/这条账本是在哪套范式、哪一档下得到的
            ensure_column(c, "cards", "profile_id", "TEXT")?;
            ensure_column(c, "cards", "level", "TEXT")?;
            ensure_column(c, "glossary", "profile_id", "TEXT")?;
            ensure_column(c, "glossary", "level", "TEXT")?;
            c.execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_glossary_profile ON glossary(profile_id);",
            )?;
            Ok(())
        }),
        (12, |c| {
            c.execute_batch(
                "CREATE TABLE IF NOT EXISTS entries (
                    id         TEXT PRIMARY KEY,
                    term_key   TEXT NOT NULL UNIQUE,
                    term       TEXT NOT NULL,
                    summary    TEXT NOT NULL DEFAULT '',
                    mastery    TEXT NOT NULL DEFAULT 'unknown',
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS encounters (
                    id             TEXT PRIMARY KEY,
                    entry_id       TEXT NOT NULL,
                    gist           TEXT NOT NULL,
                    profile_id     TEXT,
                    level          TEXT,
                    message_id     TEXT,
                    char_start     INTEGER,
                    char_end       INTEGER,
                    quote          TEXT,
                    session_id     TEXT,
                    parent_card_id TEXT,
                    created_at     TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_encounters_entry ON encounters(entry_id);",
            )?;
            // 老账本 → Entry + 1 个 Encounter（按 term 归一合并）
            c.execute_batch(
                "INSERT OR IGNORE INTO entries (id, term_key, term, summary, mastery, created_at, updated_at)
                 SELECT 'e_' || lower(trim(term)),
                        lower(trim(term)),
                        trim(term),
                        (SELECT gist FROM glossary g2 WHERE lower(trim(g2.term)) = lower(trim(g.term)) ORDER BY g2.rowid DESC LIMIT 1),
                        (SELECT COALESCE(mastery, 'unknown') FROM glossary g2 WHERE lower(trim(g2.term)) = lower(trim(g.term)) ORDER BY g2.rowid DESC LIMIT 1),
                        MIN(created_at),
                        MAX(created_at)
                 FROM glossary g
                 WHERE trim(term) <> ''
                 GROUP BY lower(trim(term));
                 INSERT OR IGNORE INTO encounters (id, entry_id, gist, profile_id, level, message_id, char_start, char_end, quote, session_id, created_at)
                 SELECT 'x_' || id, 'e_' || lower(trim(term)), gist, profile_id, level, message_id, char_start, char_end, quote, session_id, created_at
                 FROM glossary
                 WHERE trim(term) <> '';",
            )?;
            Ok(())
        }),
        (13, |c| {
            // 间隔重复 + 卡片来源（用于路径/关系图）
            ensure_column(c, "entries", "next_review_at", "TEXT")?;
            ensure_column(c, "entries", "review_count", "INTEGER NOT NULL DEFAULT 0")?;
            ensure_column(c, "entries", "interval_days", "INTEGER NOT NULL DEFAULT 0")?;
            ensure_column(c, "encounters", "card_id", "TEXT")?;
            c.execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_entries_review ON entries(next_review_at);
                 UPDATE entries SET next_review_at = created_at WHERE next_review_at IS NULL;",
            )?;
            Ok(())
        }),
        (19, |c| {
            ensure_column(c, "session_seeds", "question", "TEXT NOT NULL DEFAULT ''")?;
            Ok(())
        }),
        (18, |c| {
            ensure_column(c, "cards", "kind", "TEXT NOT NULL DEFAULT 'explain'")?;
            Ok(())
        }),
        (17, |c| {
            ensure_column(c, "sessions", "profile_id", "TEXT")?;
            Ok(())
        }),
        (16, |c| {
            // 移除课程模块：清掉旧版遗留的表与 sessions.course_id
            c.execute_batch(
                "DROP TABLE IF EXISTS course_items;
                 DROP TABLE IF EXISTS courses;
                 DROP INDEX IF EXISTS idx_sessions_course;",
            )?;
            let has_course_id = {
                let mut stmt = c.prepare("PRAGMA table_info(sessions)")?;
                let found = stmt
                    .query_map([], |row| row.get::<_, String>(1))?
                    .filter_map(|name| name.ok())
                    .any(|name| name == "course_id");
                found
            };
            if has_course_id {
                c.execute("ALTER TABLE sessions DROP COLUMN course_id", [])?;
            }
            Ok(())
        }),
        (14, |c| {
            // 卡片线程：追问/回答独立成轮，账本恢复时按轮重放
            c.execute_batch(
                "CREATE TABLE IF NOT EXISTS card_turns (
                    id         TEXT PRIMARY KEY,
                    card_id    TEXT NOT NULL,
                    seq        INTEGER NOT NULL,
                    role       TEXT NOT NULL,
                    text       TEXT NOT NULL DEFAULT '',
                    level      TEXT,
                    profile_id TEXT,
                    status     TEXT NOT NULL DEFAULT 'done',
                    created_at TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_card_turns_card ON card_turns(card_id, seq);",
            )?;
            Ok(())
        }),
        (20, |c| {
            // 会话级只读路径授权：用户在聊天里给出的文件/目录，后续轮次继续有效
            c.execute_batch(
                "CREATE TABLE IF NOT EXISTS session_paths (
                    session_id TEXT NOT NULL,
                    path       TEXT NOT NULL,
                    kind       TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    PRIMARY KEY (session_id, path)
                );
                CREATE INDEX IF NOT EXISTS idx_session_paths_session
                    ON session_paths(session_id);",
            )?;
            Ok(())
        }),
        (21, |c| {
            // 卡片扩展能力的产物：目前存 Anki note id，后续可复用给其它能力
            c.execute_batch(
                "CREATE TABLE IF NOT EXISTS card_artifacts (
                    card_id     TEXT NOT NULL,
                    capability  TEXT NOT NULL,
                    external_id TEXT NOT NULL,
                    created_at  TEXT NOT NULL,
                    PRIMARY KEY (card_id, capability)
                );",
            )?;
            Ok(())
        }),
    ];

    // 逐条判断「这条有没有跑过」，而不是只比 MAX(version)：
    // 版本号在数组里不是严格递增的（10/11 排在 8/9 前面），只比水位会永久跳过中间漏掉的迁移。
    for (version, step) in steps {
        let done = conn
            .query_row(
                "SELECT 1 FROM schema_migrations WHERE version = ?1",
                params![version],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if done {
            continue;
        }
        // 每一步 + 记账放在同一个事务里：中途失败不会留下「跑了但没记」的半截状态
        conn.execute_batch("BEGIN")?;
        let result = step(conn).and_then(|_| {
            conn.execute(
                "INSERT OR REPLACE INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
                params![version, Utc::now().to_rfc3339()],
            )?;
            Ok(())
        });
        match result {
            Ok(()) => conn.execute_batch("COMMIT")?,
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(err);
            }
        }
    }
    Ok(())
}

/// 会话级只读授权路径。
#[derive(Debug, Clone)]
pub struct SessionPath {
    pub path: PathBuf,
    pub kind: ScopeKind,
}

impl Store {
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self> {
        if let Some(parent) = path.as_ref().parent() {
            std::fs::create_dir_all(parent).ok();
        }
        let path = path.as_ref().to_path_buf();
        let conn = Connection::open(&path).context("open sqlite")?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
        migrate(&conn)?;
        // FTS 只服务旧的 glossary 全文索引；建不出来（无 fts5）不影响功能
        let _ = conn.execute_batch(FTS_SCHEMA);
        Ok(Self {
            conn: Mutex::new(conn),
            path,
        })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().expect("sqlite mutex poisoned")
    }

    // ---------- sessions ----------

    pub fn create_session(&self) -> Result<Session> {
        let session = Session::new();
        self.conn().execute(
            "INSERT INTO sessions (id, title, created_at) VALUES (?1, ?2, ?3)",
            params![
                session.id.as_str(),
                session.title,
                session.created_at.to_rfc3339()
            ],
        )?;
        Ok(session)
    }

    pub fn get_session(&self, id: &str) -> Result<Option<Session>> {
        let row = self
            .conn()
            .query_row(
                "SELECT id, title, profile_id, created_at FROM sessions WHERE id = ?1",
                params![id],
                |row| {
                    Ok(Session {
                        id: row.get::<_, String>(0)?.into(),
                        title: row.get(1)?,
                        profile_id: row.get(2)?,
                        created_at: parse_dt(&row.get::<_, String>(3)?),
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn set_session_profile(&self, id: &str, profile_id: Option<&str>) -> Result<()> {
        let value = profile_id.map(str::trim).filter(|value| !value.is_empty());
        self.conn().execute(
            "UPDATE sessions SET profile_id = ?2 WHERE id = ?1",
            params![id, value],
        )?;
        Ok(())
    }

    pub fn session_profile(&self, id: &str) -> Result<Option<String>> {
        let value = self
            .conn()
            .query_row(
                "SELECT profile_id FROM sessions WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        Ok(value)
    }

    pub fn rename_session(&self, id: &str, title: &str) -> Result<()> {
        let title = title.trim();
        let value = if title.is_empty() { None } else { Some(title) };
        self.conn().execute(
            "UPDATE sessions SET title = ?2 WHERE id = ?1",
            params![id, value],
        )?;
        Ok(())
    }

    /// 删会话连同它的消息、卡片、展开链接和 cwd 绑定。
    /// 账本条目保留（那是知识，不是会话）；专题只在没有其它会话时清理。
    /// 删一个会话的所有子行（消息/卡片/遭遇/用量/链接/seeds）；返回它所属专题。
    /// `delete_session` 和 `delete_topic` 共用这一份，避免两处漏表。
    fn delete_session_rows(tx: &rusqlite::Transaction<'_>, id: &str) -> Result<Option<String>> {
        let topic_id: Option<String> = tx
            .query_row(
                "SELECT topic_id FROM sessions WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        tx.execute("DELETE FROM messages WHERE session_id = ?1", params![id])?;
        tx.execute(
            "DELETE FROM card_artifacts WHERE card_id IN (SELECT id FROM cards WHERE session_id = ?1)",
            params![id],
        )?;
        tx.execute("DELETE FROM cards WHERE session_id = ?1", params![id])?;
        tx.execute(
            "UPDATE cards SET promoted_session_id = NULL WHERE promoted_session_id = ?1",
            params![id],
        )?;
        tx.execute(
            "DELETE FROM ask_sessions WHERE session_id = ?1",
            params![id],
        )?;
        tx.execute(
            "DELETE FROM session_seeds WHERE session_id = ?1",
            params![id],
        )?;
        // 账本条目本身保留（那是知识），但这张卡在账本里的「遭遇记录」属于会话，跟着删
        tx.execute("DELETE FROM encounters WHERE session_id = ?1", params![id])?;
        tx.execute("DELETE FROM turn_usage WHERE session_id = ?1", params![id])?;
        tx.execute(
            "DELETE FROM session_links WHERE parent_session_id = ?1 OR child_session_id = ?1",
            params![id],
        )?;
        tx.execute(
            "DELETE FROM session_paths WHERE session_id = ?1",
            params![id],
        )?;
        tx.execute("DELETE FROM sessions WHERE id = ?1", params![id])?;
        Ok(topic_id)
    }

    pub fn add_session_path(&self, session_id: &str, path: &Path, kind: ScopeKind) -> Result<()> {
        let kind = match kind {
            ScopeKind::File => "file",
            ScopeKind::Dir => "dir",
        };
        self.conn().execute(
            "INSERT OR IGNORE INTO session_paths (session_id, path, kind, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                session_id,
                path.to_string_lossy(),
                kind,
                Utc::now().to_rfc3339()
            ],
        )?;
        Ok(())
    }

    pub fn session_paths(&self, session_id: &str) -> Result<Vec<SessionPath>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT path, kind FROM session_paths WHERE session_id = ?1 ORDER BY created_at ASC, rowid ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |row| {
            let path: String = row.get(0)?;
            let kind: String = row.get(1)?;
            Ok((path, kind))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (path, kind) = row?;
            let kind = match kind.as_str() {
                "dir" => ScopeKind::Dir,
                "file" => ScopeKind::File,
                _ => continue,
            };
            out.push(SessionPath {
                path: PathBuf::from(path),
                kind,
            });
        }
        Ok(out)
    }

    pub fn remove_session_path(&self, session_id: &str, path: &str) -> Result<()> {
        self.conn().execute(
            "DELETE FROM session_paths WHERE session_id = ?1 AND path = ?2",
            params![session_id, path],
        )?;
        Ok(())
    }

    pub fn delete_session(&self, id: &str) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let topic_id = Self::delete_session_rows(&tx, id)?;
        if let Some(topic_id) = topic_id {
            let remaining: i64 = tx.query_row(
                "SELECT COUNT(*) FROM sessions WHERE topic_id = ?1",
                params![topic_id],
                |row| row.get(0),
            )?;
            if remaining == 0 {
                tx.execute("DELETE FROM topics WHERE id = ?1", params![topic_id])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// 第一条用户消息自动成为标题，侧边栏才不会全是“未命名”。
    pub fn maybe_title_session(&self, id: &str, text: &str) -> Result<()> {
        let title = clean_title(text);
        if title.is_empty() {
            return Ok(());
        }
        self.conn().execute(
            "UPDATE sessions SET title = ?2
             WHERE id = ?1 AND (title IS NULL OR trim(title) = '')",
            params![id, title],
        )?;
        Ok(())
    }

    // ---------- messages ----------

    pub fn add_message(&self, message: &Message) -> Result<()> {
        insert_message(&self.conn(), message)?;
        let _ = self.conn().execute(
            "UPDATE sessions SET updated_at = ?2 WHERE id = ?1",
            params![message.session_id.as_str(), message.created_at.to_rfc3339()],
        );
        Ok(())
    }

    /// 只解析 cwd 已绑定的会话，不创建新会话。给编辑器/插件做归属判断用。
    pub fn resolve_cwd(&self, cwd: &str) -> Result<Option<Session>> {
        self.existing_ask_session(cwd)
    }

    /// 按 cwd 复用会话：同一仓库的提问挂在同一条时间线上。
    pub fn session_for_cwd(&self, cwd: &str) -> Result<Session> {
        if let Some(existing) = self.existing_ask_session(cwd)? {
            return Ok(existing);
        }
        let session = Session::new();
        let title = cwd
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .filter(|part| !part.is_empty())
            .unwrap_or("inbox")
            .to_string();
        let titled = Session {
            title: Some(title),
            ..session
        };
        self.conn().execute(
            "INSERT INTO sessions (id, title, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)",
            params![
                titled.id.as_str(),
                titled.title,
                titled.created_at.to_rfc3339()
            ],
        )?;
        self.conn().execute(
            "INSERT OR REPLACE INTO ask_sessions (cwd, session_id, updated_at) VALUES (?1, ?2, ?3)",
            params![cwd, titled.id.as_str(), titled.created_at.to_rfc3339()],
        )?;
        Ok(titled)
    }

    pub fn add_turn_usage(
        &self,
        turn_id: &str,
        session_id: &str,
        prompt_tokens: u32,
        completion_tokens: u32,
        rounds: u32,
    ) -> Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO turn_usage
             (turn_id, session_id, prompt_tokens, completion_tokens, rounds, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                turn_id,
                session_id,
                prompt_tokens as i64,
                completion_tokens as i64,
                rounds as i64,
                Utc::now().to_rfc3339()
            ],
        )?;
        Ok(())
    }

    pub fn session_usage(&self, session_id: &str) -> Result<SessionUsage> {
        let (prompt, completion, turns): (i64, i64, i64) = self.conn().query_row(
            "SELECT COALESCE(SUM(prompt_tokens), 0),
                    COALESCE(SUM(completion_tokens), 0),
                    COUNT(*)
             FROM turn_usage WHERE session_id = ?1",
            params![session_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        Ok(SessionUsage {
            prompt_tokens: prompt as u64,
            completion_tokens: completion as u64,
            total_tokens: (prompt + completion) as u64,
            turns: turns as u64,
        })
    }

    /// 会话绑定的项目根目录（来自 /api/ask 的 cwd），没有则 None。
    pub fn session_project_root(&self, session_id: &str) -> Result<Option<String>> {
        let cwd: Option<String> = self
            .conn()
            .query_row(
                "SELECT cwd FROM ask_sessions WHERE session_id = ?1 LIMIT 1",
                params![session_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(cwd.filter(|value| !value.trim().is_empty() && value != "inbox"))
    }

    fn existing_ask_session(&self, cwd: &str) -> Result<Option<Session>> {
        let row = self
            .conn()
            .query_row(
                "SELECT s.id, s.title, s.profile_id, s.created_at
                 FROM ask_sessions a JOIN sessions s ON s.id = a.session_id
                 WHERE a.cwd = ?1",
                params![cwd],
                |row| {
                    Ok(Session {
                        id: row.get::<_, String>(0)?.into(),
                        title: row.get(1)?,
                        profile_id: row.get(2)?,
                        created_at: parse_dt(&row.get::<_, String>(3)?),
                    })
                },
            )
            .optional()?;
        if row.is_some() {
            let _ = self.conn().execute(
                "UPDATE ask_sessions SET updated_at = ?2 WHERE cwd = ?1",
                params![cwd, Utc::now().to_rfc3339()],
            );
        }
        Ok(row)
    }

    /// 最近活跃的会话，供侧边栏切换。带专题和来源摘要，避免前端 N+1。
    pub fn recent_sessions(&self, limit: usize) -> Result<Vec<SessionSummary>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT s.id, s.title, s.created_at, COALESCE(s.updated_at, s.created_at) AS ts,
                    (SELECT COUNT(*) FROM messages m WHERE m.session_id = s.id) AS n,
                    s.topic_id, t.title,
                    seed.source_session_id, seed.source_title, seed.source_message_id,
                    seed.card_id, seed.quote
             FROM sessions s
             LEFT JOIN topics t ON t.id = s.topic_id
             LEFT JOIN session_seeds seed ON seed.session_id = s.id
             ORDER BY ts DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |row| {
            let source_session_id: Option<String> = row.get(7)?;
            let origin = source_session_id.map(|parent_session_id| SessionOriginSummary {
                parent_session_id,
                parent_title: row.get(8).ok().flatten(),
                message_id: row
                    .get::<_, Option<String>>(9)
                    .ok()
                    .flatten()
                    .unwrap_or_default(),
                card_id: row
                    .get::<_, Option<String>>(10)
                    .ok()
                    .flatten()
                    .unwrap_or_default(),
                quote: row
                    .get::<_, Option<String>>(11)
                    .ok()
                    .flatten()
                    .unwrap_or_default(),
            });
            Ok(SessionSummary {
                id: row.get::<_, String>(0)?.into(),
                title: row.get(1)?,
                updated_at: parse_dt(&row.get::<_, String>(3)?),
                messages: row.get::<_, i64>(4)? as usize,
                topic_id: row.get(5)?,
                topic_title: row.get(6)?,
                origin,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn messages(&self, session_id: &str) -> Result<Vec<Message>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, role, text, created_at, status, turn_id
             FROM messages WHERE session_id = ?1 ORDER BY rowid ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |row| {
            Ok(Message {
                id: row.get::<_, String>(0)?.into(),
                session_id: row.get::<_, String>(1)?.into(),
                role: Role::parse(&row.get::<_, String>(2)?),
                text: row.get(3)?,
                created_at: parse_dt(&row.get::<_, String>(4)?),
                status: MessageStatus::parse(
                    &row.get::<_, String>(5).unwrap_or_else(|_| "ok".into()),
                ),
                turn_id: row.get(6).ok(),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// 终态：ok / error / cancelled。崩溃后靠它区分"空回答"和"失败的回答"。
    pub fn set_message_status(
        &self,
        id: &str,
        status: MessageStatus,
        text: Option<&str>,
    ) -> Result<()> {
        match text {
            Some(text) => self.conn().execute(
                "UPDATE messages SET status = ?2, text = ?3 WHERE id = ?1",
                params![id, status.as_str(), text],
            )?,
            None => self.conn().execute(
                "UPDATE messages SET status = ?2 WHERE id = ?1",
                params![id, status.as_str()],
            )?,
        };
        Ok(())
    }

    /// 启动时把上次崩溃留下的 running 行收敛成 error，避免 UI 里永远转圈。
    pub fn fail_orphan_running(&self) -> Result<usize> {
        let changed = self.conn().execute(
            "UPDATE messages SET status = 'error' WHERE status = 'running'",
            [],
        )?;
        Ok(changed)
    }

    pub fn update_message_text(&self, id: &str, text: &str) -> Result<()> {
        self.conn().execute(
            "UPDATE messages SET text = ?2 WHERE id = ?1",
            params![id, text],
        )?;
        Ok(())
    }

    /// 全库搜消息正文（账本之外的第二个人口）。
    pub fn search_messages(&self, query: &str, limit: usize) -> Result<Vec<MessageHit>> {
        let pattern = format!("%{}%", query.trim());
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT m.id, m.session_id, s.title, m.role, m.created_at,
                    substr(m.text, max(1, instr(lower(m.text), lower(?1)) - 40), 180)
             FROM messages m LEFT JOIN sessions s ON s.id = m.session_id
             WHERE lower(m.text) LIKE lower(?2)
             ORDER BY m.created_at DESC LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![query.trim(), pattern, limit as i64], |row| {
            Ok(MessageHit {
                message_id: row.get::<_, String>(0)?,
                session_id: row.get::<_, String>(1)?,
                session_title: row.get(2)?,
                role: row.get::<_, String>(3)?,
                snippet: row.get::<_, String>(5)?,
                created_at: parse_dt(&row.get::<_, String>(4)?),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    // ---------- cards ----------

    pub fn add_card(&self, card: &Card) -> Result<()> {
        self.conn().execute(
            "INSERT INTO cards (id, session_id, message_id, char_start, char_end, quote, depth, kind, question, answer, created_at, profile_id, level, parent_card_id, stack_depth)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                card.id.as_str(),
                card.session_id.as_str(),
                card.anchor.message_id.as_str(),
                card.anchor.char_start as i64,
                card.anchor.char_end as i64,
                card.anchor.quote,
                card.depth.as_str(),
                card.kind.as_str(),
                card.question,
                card.answer,
                card.created_at.to_rfc3339(),
                card.profile_id,
                card.level,
                card.parent_card_id.as_ref().map(|id| id.to_string()),
                card.stack_depth as i64
            ],
        )?;
        Ok(())
    }

    pub fn update_card(&self, id: &str, answer: &str, question: &str) -> Result<()> {
        self.conn().execute(
            "UPDATE cards SET answer = ?2, question = ?3 WHERE id = ?1",
            params![id, answer, question],
        )?;
        Ok(())
    }

    pub fn card_by_id(&self, id: &str) -> Result<Option<Card>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT id, session_id, message_id, char_start, char_end, quote, depth, kind, question,
                        answer, created_at, promoted_session_id, profile_id, level, parent_card_id, stack_depth
                 FROM cards WHERE id = ?1",
                params![id],
                map_card,
            )
            .optional()?)
    }

    // ---------- 卡片线程（追问轮次） ----------

    pub fn card_turns(&self, card_id: &str) -> Result<Vec<CardTurn>> {
        load_card_turns(&self.conn(), card_id)
    }

    pub fn add_card_turn(&self, turn: &CardTurn) -> Result<()> {
        insert_card_turn(&self.conn(), turn)
    }

    pub fn next_turn_seq(&self, card_id: &str) -> Result<u32> {
        let next: i64 = self.conn().query_row(
            "SELECT COALESCE(MAX(seq), -1) + 1 FROM card_turns WHERE card_id = ?1",
            params![card_id],
            |row| row.get(0),
        )?;
        Ok(next.max(0) as u32)
    }

    pub fn card_artifact(&self, card_id: &str, capability: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT external_id FROM card_artifacts WHERE card_id = ?1 AND capability = ?2",
                params![card_id, capability],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn set_card_artifact(
        &self,
        card_id: &str,
        capability: &str,
        external_id: &str,
    ) -> Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO card_artifacts (card_id, capability, external_id, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![card_id, capability, external_id, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn update_card_turn(&self, id: &str, text: &str, status: &str) -> Result<()> {
        self.conn().execute(
            "UPDATE card_turns SET text = ?2, status = ?3 WHERE id = ?1",
            params![id, text, status],
        )?;
        Ok(())
    }

    /// 老卡片没有 card_turns：按旧的 answer 分隔符懒解析回填，保证账本恢复能拿到线程。
    pub fn ensure_card_turns(&self, card: &Card) -> Result<Vec<CardTurn>> {
        load_or_backfill_card_turns(&self.conn(), card)
    }

    /// 删除一张卡片连同它的所有后代；账本里的遭遇记录保留，但不再指向已删卡片。
    pub fn delete_card_tree(&self, id: &str) -> Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut doomed = vec![id.to_string()];
        // visited 用 HashSet：深链/环不会退化成 O(n²)
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        seen.insert(id.to_string());
        let mut cursor = 0;
        while cursor < doomed.len() {
            let parent = doomed[cursor].clone();
            cursor += 1;
            let mut stmt = tx.prepare("SELECT id FROM cards WHERE parent_card_id = ?1")?;
            let children = stmt
                .query_map(params![parent], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            drop(stmt);
            for child in children {
                if seen.insert(child.clone()) {
                    doomed.push(child);
                }
            }
        }
        for card_id in &doomed {
            // 账本条目保留（知识），只把「指向这张卡」的引用清掉，别留悬空 id
            tx.execute(
                "UPDATE encounters SET card_id = NULL WHERE card_id = ?1",
                params![card_id],
            )?;
            tx.execute(
                "UPDATE encounters SET parent_card_id = NULL WHERE parent_card_id = ?1",
                params![card_id],
            )?;
            tx.execute(
                "UPDATE session_links SET card_id = NULL WHERE card_id = ?1",
                params![card_id],
            )?;
            // session_seeds.card_id 是 NOT NULL：用空串表示来源卡已删（seed 内容还在）
            tx.execute(
                "UPDATE session_seeds SET card_id = '' WHERE card_id = ?1",
                params![card_id],
            )?;
            tx.execute(
                "DELETE FROM card_turns WHERE card_id = ?1",
                params![card_id],
            )?;
            tx.execute(
                "DELETE FROM card_artifacts WHERE card_id = ?1",
                params![card_id],
            )?;
            tx.execute("DELETE FROM cards WHERE id = ?1", params![card_id])?;
        }
        tx.commit()?;
        Ok(doomed.len())
    }

    /// 存储概览：各表行数 + 数据库实际占用
    pub fn storage_counts(&self) -> Result<StorageCounts> {
        let conn = self.conn();
        let count = |table: &str| -> i64 {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap_or(0)
        };
        let page_count: i64 = conn
            .query_row("PRAGMA page_count", [], |row| row.get(0))
            .unwrap_or(0);
        let page_size: i64 = conn
            .query_row("PRAGMA page_size", [], |row| row.get(0))
            .unwrap_or(0);
        // WAL 里的内容还没并回主库，只看 page_count 会明显偏小
        let wal_bytes = std::fs::metadata(format!("{}-wal", self.path.display()))
            .map(|meta| meta.len() as i64)
            .unwrap_or(0);
        Ok(StorageCounts {
            sessions: count("sessions"),
            messages: count("messages"),
            cards: count("cards"),
            entries: count("entries"),
            encounters: count("encounters"),
            turn_usage: count("turn_usage"),
            topics: count("topics"),
            db_bytes: page_count * page_size + wal_bytes,
        })
    }

    /// 清理孤儿数据。`vacuum` = 顺带压缩文件（启动时只清理，不压缩）。
    ///
    /// 规则（都可重复执行）：
    /// - 空会话（一条消息都没有）超过 7 天 → 删
    /// - 遭遇记录指向已删会话 → 删；指向已删卡片 → 置空（保留知识）
    /// - 会话链接指向已删会话 → 删
    /// - 卡片指向已删会话 → 连子树一起删（否则永远不出现在任何界面里）
    /// - 孤儿记录（指向已删卡片的 seeds/links/encounters.parent_card_id）→ 清掉引用
    /// - token 用量：只删孤儿（活会话的用量是账，不自动过期）
    pub fn maintain(&self, vacuum: bool) -> Result<MaintenanceReport> {
        let conn = self.conn();
        let mut report = MaintenanceReport::default();

        report.empty_sessions = conn.execute(
            "DELETE FROM sessions
              WHERE id NOT IN (SELECT DISTINCT session_id FROM messages)
                AND julianday(created_at) < julianday('now', '-7 days')",
            [],
        )?;
        // 会话已删的卡：子树一起清，避免孤儿卡（先记数，再按根删）
        let orphan_card_roots: Vec<String> = {
            let mut stmt = conn.prepare(
                "SELECT id FROM cards
                  WHERE session_id NOT IN (SELECT id FROM sessions)
                    AND (parent_card_id IS NULL OR parent_card_id NOT IN (SELECT id FROM cards))",
            )?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for root in &orphan_card_roots {
            report.dangling_cards += conn.execute(
                "DELETE FROM cards
                  WHERE session_id NOT IN (SELECT id FROM sessions) AND id = ?1",
                params![root],
            )?;
        }
        // 剩下的是「整棵子树都孤儿」的情况，一并扫掉
        report.dangling_cards += conn.execute(
            "DELETE FROM cards WHERE session_id NOT IN (SELECT id FROM sessions)",
            [],
        )?;

        report.orphan_encounters = conn.execute(
            "DELETE FROM encounters
              WHERE session_id IS NOT NULL
                AND session_id NOT IN (SELECT id FROM sessions)",
            [],
        )?;
        // 引用已删卡的记录：清掉指针，保留记录本身（账本是知识，不该跟着卡消失）
        report.dangling_cards += conn.execute(
            "UPDATE encounters SET card_id = NULL
              WHERE card_id IS NOT NULL
                AND card_id NOT IN (SELECT id FROM cards)",
            [],
        )?;
        report.dangling_cards += conn.execute(
            "UPDATE encounters SET parent_card_id = NULL
              WHERE parent_card_id IS NOT NULL
                AND parent_card_id NOT IN (SELECT id FROM cards)",
            [],
        )?;
        report.dangling_cards += conn.execute(
            "UPDATE session_links SET card_id = NULL
              WHERE card_id IS NOT NULL
                AND card_id NOT IN (SELECT id FROM cards)",
            [],
        )?;
        report.dangling_cards += conn.execute(
            "UPDATE session_seeds SET card_id = ''
              WHERE card_id != '' AND card_id NOT IN (SELECT id FROM cards)",
            [],
        )?;
        report.orphan_links = conn.execute(
            "DELETE FROM session_links
              WHERE parent_session_id NOT IN (SELECT id FROM sessions)
                 OR child_session_id NOT IN (SELECT id FROM sessions)",
            [],
        )?;
        report.old_turn_usage = conn.execute(
            "DELETE FROM turn_usage WHERE session_id NOT IN (SELECT id FROM sessions)",
            [],
        )?;
        // 展开链断掉的卡片：父卡没了，子卡跟着变成根（不然永远藏在树里）
        report.reattached_cards = conn.execute(
            "UPDATE cards SET parent_card_id = NULL
              WHERE parent_card_id IS NOT NULL
                AND parent_card_id NOT IN (SELECT id FROM cards)",
            [],
        )?;

        if vacuum {
            // VACUUM 不能开事务；先把 WAL 并回主库，再重写文件
            let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
            conn.execute_batch("VACUUM;")?;
            report.vacuumed = true;
        }
        drop(conn);
        let _ = self.fail_orphan_running();
        Ok(report)
    }

    pub fn cards(&self, session_id: &str) -> Result<Vec<Card>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, message_id, char_start, char_end, quote, depth, kind, question, answer,
                    created_at, promoted_session_id
             , profile_id, level, parent_card_id, stack_depth
             FROM cards WHERE session_id = ?1 ORDER BY rowid ASC",
        )?;
        let rows = stmt.query_map(params![session_id], map_card)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    // ---------- 账本：Entry（概念）× Encounter（每次遇到） ----------

    fn key_of(term: &str) -> String {
        term.trim().to_lowercase()
    }

    /// 记一次「遇到」：同一个词只会有一个 Entry，每次展开都是它的一个 Encounter。
    pub fn record_encounter(
        &self,
        term: &str,
        gist: &str,
        profile_id: Option<&str>,
        level: Option<&str>,
        anchor: Option<&Anchor>,
        session_id: Option<&SessionId>,
        parent_card_id: Option<&str>,
        card_id: Option<&str>,
    ) -> Result<()> {
        let key = Self::key_of(term);
        if key.is_empty() {
            return Ok(());
        }
        let now = Utc::now().to_rfc3339();
        let mut conn = self.conn();
        let tx = conn.transaction()?;

        let entry_id: String = match tx
            .query_row(
                "SELECT id FROM entries WHERE term_key = ?1",
                params![key],
                |row| row.get::<_, String>(0),
            )
            .optional()?
        {
            Some(id) => {
                tx.execute(
                    "UPDATE entries SET summary = ?2, updated_at = ?3 WHERE id = ?1",
                    params![id, gist, now],
                )?;
                id
            }
            None => {
                let id = format!("e_{}", uuid::Uuid::new_v4().simple());
                tx.execute(
                    "INSERT INTO entries (id, term_key, term, summary, mastery, created_at, updated_at, next_review_at)
                     VALUES (?1, ?2, ?3, ?4, 'unknown', ?5, ?5, ?6)",
                    params![id, key, term.trim(), gist, now, review_at(1)],
                )?;
                id
            }
        };

        tx.execute(
            "INSERT INTO encounters (id, entry_id, gist, profile_id, level, message_id, char_start, char_end, quote, session_id, parent_card_id, card_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                uuid::Uuid::new_v4().simple().to_string(),
                entry_id,
                gist,
                profile_id,
                level,
                anchor.map(|a| a.message_id.to_string()),
                anchor.map(|a| a.char_start as i64),
                anchor.map(|a| a.char_end as i64),
                anchor.map(|a| a.quote.clone()),
                session_id.map(|s| s.to_string()),
                parent_card_id,
                card_id,
                now
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// 兼容老调用：把一条 GlossaryEntry 当成「一次遭遇」写进去。
    pub fn insert_entry(&self, entry: &GlossaryEntry) -> Result<()> {
        self.record_encounter(
            &entry.term,
            &entry.gist,
            entry.profile_id.as_deref(),
            entry.level.as_deref(),
            entry.source_anchor.as_ref(),
            entry.session_id.as_ref(),
            None,
            None,
        )
    }

    pub fn update_entry(
        &self,
        id: &str,
        gist: Option<&str>,
        _depth: Option<Depth>,
        mastery: Option<Mastery>,
    ) -> Result<()> {
        let conn = self.conn();
        if let Some(gist) = gist {
            conn.execute(
                "UPDATE entries SET summary = ?2, updated_at = ?3 WHERE id = ?1",
                params![id, gist, Utc::now().to_rfc3339()],
            )?;
        }
        if let Some(mastery) = mastery {
            conn.execute(
                "UPDATE entries SET mastery = ?2, updated_at = ?3 WHERE id = ?1",
                params![id, mastery.as_str(), Utc::now().to_rfc3339()],
            )?;
        }
        Ok(())
    }

    pub fn delete_entry(&self, id: &str) -> Result<()> {
        let conn = self.conn();
        conn.execute("DELETE FROM encounters WHERE entry_id = ?1", params![id])?;
        conn.execute("DELETE FROM entries WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// 合并：结论并进 target，source 的所有遭遇也归到 target，再删掉 source。
    pub fn merge_entries(&self, target: &str, sources: &[String]) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut summary: String = tx
            .query_row(
                "SELECT summary FROM entries WHERE id = ?1",
                params![target],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or_default();

        for source in sources {
            if source == target {
                continue;
            }
            if let Some(extra) = tx
                .query_row(
                    "SELECT summary FROM entries WHERE id = ?1",
                    params![source],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
            {
                if !extra.trim().is_empty() && !summary.contains(extra.trim()) {
                    summary.push_str(" ｜ ");
                    summary.push_str(extra.trim());
                }
            }
            tx.execute(
                "UPDATE encounters SET entry_id = ?2 WHERE entry_id = ?1",
                params![source, target],
            )?;
            tx.execute("DELETE FROM entries WHERE id = ?1", params![source])?;
        }

        tx.execute(
            "UPDATE entries SET summary = ?2, updated_at = ?3 WHERE id = ?1",
            params![target, summary, Utc::now().to_rfc3339()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// 命中优先：按 term_key 精确匹配，再退化为包含匹配。
    pub fn match_entry(&self, term: &str) -> Result<Option<GlossaryEntry>> {
        let key = Self::key_of(term);
        if key.is_empty() {
            return Ok(None);
        }
        let exact = self
            .conn()
            .query_row(
                &format!("{ENTRY_SELECT} WHERE e.term_key = ?1 LIMIT 1"),
                params![key],
                map_entry,
            )
            .optional()?;
        if exact.is_some() {
            return Ok(exact);
        }
        let fuzzy = self
            .conn()
            .query_row(
                &format!("{ENTRY_SELECT} WHERE lower(e.term) LIKE ?1 ORDER BY length(e.term) ASC, e.updated_at DESC LIMIT 1"),
                params![format!("%{}%", key)],
                map_entry,
            )
            .optional()?;
        Ok(fuzzy)
    }

    pub fn all_entries(&self) -> Result<Vec<GlossaryEntry>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!("{ENTRY_SELECT} ORDER BY e.updated_at DESC"))?;
        let rows = stmt.query_map([], map_entry)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn search_entries(&self, query: Option<&str>, limit: usize) -> Result<Vec<GlossaryEntry>> {
        let conn = self.conn();
        let q = query.map(str::trim).filter(|value| !value.is_empty());
        let mut stmt = conn.prepare(&format!(
            "{ENTRY_SELECT}
             WHERE (?1 IS NULL OR e.term LIKE ?1 OR e.summary LIKE ?1)
             ORDER BY e.updated_at DESC LIMIT ?2"
        ))?;
        let rows = stmt.query_map(
            params![q.map(|value| format!("%{}%", value)), limit as i64],
            map_entry,
        )?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// 今天该复习的条目：到点且还没标成已掌握。
    pub fn due_entries(&self, limit: usize) -> Result<Vec<GlossaryEntry>> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "{ENTRY_SELECT} WHERE e.mastery <> 'mastered' AND COALESCE(e.next_review_at, e.created_at) <= ?1
             ORDER BY COALESCE(e.next_review_at, e.created_at) ASC LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![now, limit as i64], map_entry)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// 复习一次：记得 → 间隔 ×2.2（封顶 60 天）；忘了 → 回到 1 天。
    pub fn review_entry(&self, id: &str, remembered: bool) -> Result<Option<GlossaryEntry>> {
        let conn = self.conn();
        let current: Option<(i64, i64)> = conn
            .query_row(
                "SELECT COALESCE(interval_days, 0), COALESCE(review_count, 0) FROM entries WHERE id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((interval, count)) = current else {
            return Ok(None);
        };
        let next_interval = if remembered {
            ((interval.max(1) as f64 * 2.2).round() as i64).min(60)
        } else {
            1
        };
        conn.execute(
            "UPDATE entries
                SET interval_days = ?2,
                    review_count = ?3,
                    next_review_at = ?4,
                    updated_at = ?5
              WHERE id = ?1",
            params![
                id,
                next_interval,
                count + 1,
                review_at(next_interval),
                Utc::now().to_rfc3339()
            ],
        )?;
        // 注意：conn 还持着锁，这里必须复用同一个 guard，不能再 self.conn()
        Ok(conn
            .query_row(
                &format!("{ENTRY_SELECT} WHERE e.id = ?1"),
                params![id],
                map_entry,
            )
            .optional()?)
    }

    /// 这条概念最近一次展开的卡片链（根 → 叶），用于「路径」。
    /// 一张卡及其全部祖先，根在前。节点被删掉时链自然截断。
    pub fn card_path(&self, card_id: &str) -> Result<Vec<Card>> {
        let mut current = Some(card_id.to_string());
        let mut seen = std::collections::HashSet::new();
        let mut chain = Vec::new();
        while let Some(id) = current {
            if !seen.insert(id.clone()) {
                break;
            }
            let Some(card) = self.card_by_id(&id)? else {
                break;
            };
            current = card.parent_card_id.as_ref().map(|value| value.to_string());
            chain.push(card);
        }
        chain.reverse();
        Ok(chain)
    }

    pub fn entry_path(&self, entry_id: &str) -> Result<Vec<Card>> {
        let card_id: Option<String> = self
            .conn()
            .query_row(
                "SELECT card_id FROM encounters WHERE entry_id = ?1 AND card_id IS NOT NULL
                 ORDER BY created_at DESC LIMIT 1",
                params![entry_id],
                |row| row.get(0),
            )
            .optional()?;
        match card_id {
            Some(id) => self.card_path(&id),
            None => Ok(Vec::new()),
        }
    }

    /// 依赖关系：这条概念是从哪些概念展开来的 / 又催生了哪些概念。
    pub fn entry_relations(&self, entry_id: &str) -> Result<(Vec<String>, Vec<String>)> {
        let conn = self.conn();
        let mut parents = Vec::new();
        let mut stmt = conn.prepare(
            "SELECT DISTINCT x.entry_id FROM encounters c
             JOIN encounters x ON x.card_id = c.parent_card_id
             WHERE c.entry_id = ?1 AND x.entry_id <> ?1",
        )?;
        for row in stmt.query_map(params![entry_id], |row| row.get::<_, String>(0))? {
            parents.push(row?);
        }
        let mut children = Vec::new();
        let mut stmt = conn.prepare(
            "SELECT DISTINCT c.entry_id FROM encounters own
             JOIN encounters c ON c.parent_card_id = own.card_id
             WHERE own.entry_id = ?1 AND c.entry_id <> ?1",
        )?;
        for row in stmt.query_map(params![entry_id], |row| row.get::<_, String>(0))? {
            children.push(row?);
        }
        Ok((parents, children))
    }

    /// 一条概念的全部「遇到」记录（时间线 / 路径）。
    pub fn entry_encounters(&self, entry_id: &str) -> Result<Vec<Encounter>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, entry_id, gist, profile_id, level, session_id, parent_card_id, card_id, created_at
             FROM encounters WHERE entry_id = ?1 ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![entry_id], |row| {
            Ok(Encounter {
                id: row.get(0)?,
                entry_id: row.get::<_, String>(1)?.into(),
                gist: row.get(2)?,
                profile_id: row.get(3)?,
                level: row.get(4)?,
                session_id: row.get::<_, Option<String>>(5)?.map(SessionId::from),
                parent_card_id: row.get(6)?,
                card_id: row.get(7)?,
                created_at: parse_dt(&row.get::<_, String>(8)?),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    // ---------- 专题 / 展开 ----------

    pub fn topic(&self, id: &str) -> Result<Option<Topic>> {
        load_topic(&self.conn(), id)
    }

    pub fn topic_for_session(&self, session_id: &str) -> Result<Option<Topic>> {
        load_topic_for_session(&self.conn(), session_id)
    }

    pub fn all_topics(&self) -> Result<Vec<Topic>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, title, summary, depth_goal, mastery, created_at, metadata, outline_md
             FROM topics ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], map_topic)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn create_topic(&self, topic: &Topic) -> Result<()> {
        let metadata = serde_json::to_string(&topic.metadata).unwrap_or_else(|_| "{}".into());
        self.conn().execute(
            "INSERT INTO topics (id, title, summary, depth_goal, mastery, created_at, metadata, outline_md)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                topic.id.as_str(),
                topic.title,
                topic.summary,
                topic.depth_goal.as_str(),
                topic.mastery.as_str(),
                topic.created_at.to_rfc3339(),
                metadata,
                topic.outline_md
            ],
        )?;
        Ok(())
    }

    pub fn update_topic(
        &self,
        id: &str,
        title: Option<&str>,
        summary: Option<&str>,
        depth: Option<Depth>,
        mastery: Option<Mastery>,
        outline_md: Option<&str>,
    ) -> Result<Option<Topic>> {
        let conn = self.conn();
        if let Some(value) = title {
            let value = clean_title(value);
            if !value.is_empty() {
                conn.execute(
                    "UPDATE topics SET title = ?2 WHERE id = ?1",
                    params![id, value],
                )?;
            }
        }
        if let Some(value) = summary {
            conn.execute(
                "UPDATE topics SET summary = ?2 WHERE id = ?1",
                params![id, value],
            )?;
        }
        if let Some(value) = depth {
            conn.execute(
                "UPDATE topics SET depth_goal = ?2 WHERE id = ?1",
                params![id, value.as_str()],
            )?;
        }
        if let Some(value) = mastery {
            conn.execute(
                "UPDATE topics SET mastery = ?2 WHERE id = ?1",
                params![id, value.as_str()],
            )?;
        }
        if let Some(value) = outline_md {
            conn.execute(
                "UPDATE topics SET outline_md = ?2 WHERE id = ?1",
                params![id, value],
            )?;
        }
        drop(conn);
        self.topic(id)
    }

    pub fn sessions_for_topic(&self, topic_id: &str) -> Result<Vec<SessionSummary>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT s.id, s.title, s.created_at, COALESCE(s.updated_at, s.created_at) AS ts,
                    (SELECT COUNT(*) FROM messages m WHERE m.session_id = s.id) AS n,
                    s.topic_id, t.title,
                    seed.source_session_id, seed.source_title, seed.source_message_id,
                    seed.card_id, seed.quote
             FROM sessions s
             LEFT JOIN topics t ON t.id = s.topic_id
             LEFT JOIN session_seeds seed ON seed.session_id = s.id
             WHERE s.topic_id = ?1
             ORDER BY ts DESC",
        )?;
        let rows = stmt.query_map(params![topic_id], |row| {
            let source_session_id: Option<String> = row.get(7)?;
            let origin = source_session_id.map(|parent_session_id| SessionOriginSummary {
                parent_session_id,
                parent_title: row.get(8).ok().flatten(),
                message_id: row
                    .get::<_, Option<String>>(9)
                    .ok()
                    .flatten()
                    .unwrap_or_default(),
                card_id: row
                    .get::<_, Option<String>>(10)
                    .ok()
                    .flatten()
                    .unwrap_or_default(),
                quote: row
                    .get::<_, Option<String>>(11)
                    .ok()
                    .flatten()
                    .unwrap_or_default(),
            });
            Ok(SessionSummary {
                id: row.get::<_, String>(0)?,
                title: row.get(1)?,
                updated_at: parse_dt(&row.get::<_, String>(3)?),
                messages: row.get::<_, i64>(4)? as usize,
                topic_id: row.get(5)?,
                topic_title: row.get(6)?,
                origin,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn create_session_in_topic(&self, topic_id: &str) -> Result<Session> {
        let topic = self
            .topic(topic_id)?
            .with_context(|| format!("topic not found: {topic_id}"))?;
        let session = Session {
            title: Some(topic.title),
            ..Session::new()
        };
        self.conn().execute(
            "INSERT INTO sessions (id, title, created_at, updated_at, topic_id)
             VALUES (?1, ?2, ?3, ?3, ?4)",
            params![
                session.id.as_str(),
                session.title,
                session.created_at.to_rfc3339(),
                topic_id
            ],
        )?;
        Ok(session)
    }

    pub fn set_session_topic(&self, session_id: &str, topic_id: Option<&str>) -> Result<()> {
        if let Some(topic_id) = topic_id {
            if self.topic(topic_id)?.is_none() {
                bail!("topic not found: {topic_id}");
            }
        }
        self.conn().execute(
            "UPDATE sessions SET topic_id = ?2 WHERE id = ?1",
            params![session_id, topic_id],
        )?;
        Ok(())
    }

    pub fn topic_seed(&self, topic_id: &str) -> Result<Option<SessionSeed>> {
        let conn = self.conn();
        let session_id: Option<String> = conn
            .query_row(
                "SELECT seed.session_id
                 FROM session_seeds seed JOIN sessions s ON s.id = seed.session_id
                 WHERE s.topic_id = ?1 ORDER BY seed.rowid LIMIT 1",
                params![topic_id],
                |row| row.get(0),
            )
            .optional()?;
        match session_id {
            Some(session_id) => load_seed(&conn, &session_id),
            None => Ok(None),
        }
    }

    pub fn edges_for_topic(&self, topic_id: &str) -> Result<Vec<TopicEdge>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, from_topic_id, to_topic_id, kind, note, created_at, metadata
             FROM topic_edges WHERE from_topic_id = ?1 OR to_topic_id = ?1
             ORDER BY rowid ASC",
        )?;
        let rows = stmt.query_map(params![topic_id], map_topic_edge)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// 添加专题关系。`from` 是前置，`to` 是依赖方；prerequisite 会做环检测。
    pub fn add_topic_edge(
        &self,
        from_topic_id: &str,
        to_topic_id: &str,
        kind: TopicEdgeKind,
        note: &str,
        metadata: Option<serde_json::Value>,
    ) -> Result<TopicEdge> {
        if from_topic_id == to_topic_id {
            bail!("topic cannot relate to itself");
        }
        if self.topic(from_topic_id)?.is_none() {
            bail!("topic not found: {from_topic_id}");
        }
        if self.topic(to_topic_id)?.is_none() {
            bail!("topic not found: {to_topic_id}");
        }
        if kind == TopicEdgeKind::Prerequisite {
            let conn = self.conn();
            if prereq_reaches(&conn, to_topic_id, from_topic_id)? {
                bail!("prerequisite cycle detected");
            }
        }

        let existing: Option<TopicEdge> = self
            .conn()
            .query_row(
                "SELECT id, from_topic_id, to_topic_id, kind, note, created_at, metadata
                 FROM topic_edges WHERE from_topic_id = ?1 AND to_topic_id = ?2 AND kind = ?3",
                params![from_topic_id, to_topic_id, kind.as_str()],
                map_topic_edge,
            )
            .optional()?;
        if let Some(existing) = existing {
            return Ok(existing);
        }

        let edge = TopicEdge {
            id: TopicEdgeId::new(),
            from_topic_id: from_topic_id.into(),
            to_topic_id: to_topic_id.into(),
            kind,
            note: note.trim().to_string(),
            created_at: Utc::now(),
            metadata: metadata.unwrap_or_else(|| serde_json::json!({})),
        };
        let metadata = serde_json::to_string(&edge.metadata).unwrap_or_else(|_| "{}".into());
        self.conn().execute(
            "INSERT INTO topic_edges (id, from_topic_id, to_topic_id, kind, note, created_at, metadata)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                edge.id.as_str(),
                edge.from_topic_id.as_str(),
                edge.to_topic_id.as_str(),
                edge.kind.as_str(),
                edge.note,
                edge.created_at.to_rfc3339(),
                metadata
            ],
        )?;
        Ok(edge)
    }

    pub fn delete_topic_edge(&self, id: &str) -> Result<()> {
        self.conn()
            .execute("DELETE FROM topic_edges WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// 删除专题。默认保留会话（转为普通会话）；`delete_sessions=true` 时连同会话删除。
    pub fn delete_topic(&self, topic_id: &str, delete_sessions: bool) -> Result<TopicDeleteResult> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if tx
            .query_row(
                "SELECT 1 FROM topics WHERE id = ?1",
                params![topic_id],
                |_| Ok(()),
            )
            .optional()?
            .is_none()
        {
            bail!("topic not found: {topic_id}");
        }

        let session_ids: Vec<String> = {
            let mut stmt = tx.prepare("SELECT id FROM sessions WHERE topic_id = ?1")?;
            let rows = stmt.query_map(params![topic_id], |row| row.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let edges_removed = tx.execute(
            "DELETE FROM topic_edges WHERE from_topic_id = ?1 OR to_topic_id = ?1",
            params![topic_id],
        )?;
        let nodes_removed = tx.execute(
            "DELETE FROM topic_outline_nodes WHERE topic_id = ?1",
            params![topic_id],
        )?;

        if delete_sessions {
            tx.execute(
                "UPDATE cards SET promoted_session_id = NULL
                 WHERE promoted_session_id IN (SELECT id FROM sessions WHERE topic_id = ?1)",
                params![topic_id],
            )?;
            for session_id in &session_ids {
                Self::delete_session_rows(&tx, session_id)?;
            }
        } else {
            tx.execute(
                "UPDATE sessions SET topic_id = NULL WHERE topic_id = ?1",
                params![topic_id],
            )?;
        }
        tx.execute("DELETE FROM topics WHERE id = ?1", params![topic_id])?;
        tx.commit()?;
        Ok(TopicDeleteResult {
            sessions_deleted: if delete_sessions {
                session_ids.len()
            } else {
                0
            },
            sessions_kept: if delete_sessions {
                0
            } else {
                session_ids.len()
            },
            edges_removed,
            nodes_removed,
        })
    }

    pub fn topic_nodes(&self, topic_id: &str) -> Result<Vec<TopicNode>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, topic_id, title, status, position, note, created_at, metadata
             FROM topic_outline_nodes WHERE topic_id = ?1 ORDER BY position ASC, rowid ASC",
        )?;
        let rows = stmt.query_map(params![topic_id], map_topic_node)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// 用 Markdown 解析结果同步节点：
    /// - 自动节点按新大纲重建，同名节点保留状态；
    /// - `metadata.source == "manual"` 的手工节点保留，不会被解析结果冲掉。
    pub fn replace_topic_nodes(&self, topic_id: &str, titles: &[String]) -> Result<Vec<TopicNode>> {
        let existing = self.topic_nodes(topic_id)?;
        let mut status_by_title: std::collections::HashMap<String, TopicNodeStatus> = existing
            .iter()
            .map(|node| (node.title.to_lowercase(), node.status))
            .collect();
        let manual: Vec<TopicNode> = existing
            .iter()
            .filter(|node| {
                node.metadata.get("source").and_then(|value| value.as_str()) == Some("manual")
            })
            .cloned()
            .collect();
        let manual_titles: std::collections::HashSet<String> = manual
            .iter()
            .map(|node| node.title.to_lowercase())
            .collect();

        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for node in existing.iter().filter(|node| {
            node.metadata.get("source").and_then(|value| value.as_str()) != Some("manual")
        }) {
            tx.execute(
                "DELETE FROM topic_outline_nodes WHERE topic_id = ?1 AND id = ?2",
                params![topic_id, node.id.as_str()],
            )?;
        }
        let now = Utc::now().to_rfc3339();
        let mut position = 0i64;
        for title in titles {
            if manual_titles.contains(&title.to_lowercase()) {
                continue;
            }
            let status = status_by_title
                .remove(&title.to_lowercase())
                .unwrap_or_default();
            tx.execute(
                "INSERT INTO topic_outline_nodes
                    (id, topic_id, title, status, position, note, created_at, metadata)
                 VALUES (?1, ?2, ?3, ?4, ?5, '', ?6, '{\"source\":\"outline\"}')",
                params![
                    TopicNodeId::new().as_str(),
                    topic_id,
                    title,
                    status.as_str(),
                    position,
                    now
                ],
            )?;
            position += 1;
        }
        for node in &manual {
            tx.execute(
                "UPDATE topic_outline_nodes SET position = ?3
                 WHERE topic_id = ?1 AND id = ?2",
                params![topic_id, node.id.as_str(), position],
            )?;
            position += 1;
        }
        tx.commit()?;
        drop(conn);
        self.topic_nodes(topic_id)
    }

    pub fn add_topic_node(&self, topic_id: &str, title: &str) -> Result<TopicNode> {
        if self.topic(topic_id)?.is_none() {
            bail!("topic not found: {topic_id}");
        }
        let position: i64 = self.conn().query_row(
            "SELECT COALESCE(MAX(position), -1) + 1 FROM topic_outline_nodes WHERE topic_id = ?1",
            params![topic_id],
            |row| row.get(0),
        )?;
        let node = TopicNode {
            id: TopicNodeId::new(),
            topic_id: topic_id.into(),
            title: title.trim().to_string(),
            status: TopicNodeStatus::Planned,
            position,
            note: String::new(),
            created_at: Utc::now(),
            metadata: serde_json::json!({ "source": "manual" }),
        };
        let metadata = serde_json::to_string(&node.metadata).unwrap_or_else(|_| "{}".into());
        self.conn().execute(
            "INSERT INTO topic_outline_nodes
                (id, topic_id, title, status, position, note, created_at, metadata)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                node.id.as_str(),
                node.topic_id.as_str(),
                node.title,
                node.status.as_str(),
                node.position,
                node.note,
                node.created_at.to_rfc3339(),
                metadata
            ],
        )?;
        Ok(node)
    }

    pub fn update_topic_node(
        &self,
        topic_id: &str,
        node_id: &str,
        title: Option<&str>,
        status: Option<TopicNodeStatus>,
        note: Option<&str>,
        position: Option<i64>,
    ) -> Result<Option<TopicNode>> {
        let conn = self.conn();
        if let Some(value) = title {
            let value = clean_title(value);
            if !value.is_empty() {
                conn.execute(
                    "UPDATE topic_outline_nodes SET title = ?3
                     WHERE topic_id = ?1 AND id = ?2",
                    params![topic_id, node_id, value],
                )?;
            }
        }
        if let Some(value) = status {
            conn.execute(
                "UPDATE topic_outline_nodes SET status = ?3
                 WHERE topic_id = ?1 AND id = ?2",
                params![topic_id, node_id, value.as_str()],
            )?;
        }
        if let Some(value) = note {
            conn.execute(
                "UPDATE topic_outline_nodes SET note = ?3
                 WHERE topic_id = ?1 AND id = ?2",
                params![topic_id, node_id, value],
            )?;
        }
        if let Some(value) = position {
            conn.execute(
                "UPDATE topic_outline_nodes SET position = ?3
                 WHERE topic_id = ?1 AND id = ?2",
                params![topic_id, node_id, value],
            )?;
        }
        drop(conn);
        Ok(self
            .topic_nodes(topic_id)?
            .into_iter()
            .find(|node| node.id.as_str() == node_id))
    }

    pub fn delete_topic_node(&self, topic_id: &str, node_id: &str) -> Result<()> {
        self.conn().execute(
            "DELETE FROM topic_outline_nodes WHERE topic_id = ?1 AND id = ?2",
            params![topic_id, node_id],
        )?;
        Ok(())
    }

    pub fn session_seed(&self, session_id: &str) -> Result<Option<SessionSeed>> {
        load_seed(&self.conn(), session_id)
    }

    /// 把一张卡片展开成“独立学习会话”，并保存来源链（只带当前卡）。
    /// 不创建专题；幂等：同一张卡重复调用返回同一个会话。
    pub fn promote_card(
        &self,
        session_id: &str,
        card_id: &str,
        title: Option<&str>,
        depth_goal: Option<Depth>,
        metadata: Option<serde_json::Value>,
    ) -> Result<Promotion> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;

        let card =
            load_card(&tx, card_id)?.with_context(|| format!("card not found: {card_id}"))?;
        if card.session_id.as_str() != session_id {
            bail!("card {card_id} does not belong to session {session_id}");
        }

        if let Some(existing) = card.promoted_session_id.as_ref() {
            let topic = load_topic_for_session(&tx, existing.as_str())?;
            let seed = load_seed(&tx, existing.as_str())?
                .with_context(|| format!("promoted seed missing for session {existing}"))?;
            tx.commit()?;
            return Ok(Promotion {
                session_id: existing.to_string(),
                topic_id: topic.as_ref().map(|topic| topic.id.to_string()),
                topic,
                seed,
            });
        }

        let parent_title: Option<String> = tx
            .query_row(
                "SELECT title FROM sessions WHERE id = ?1",
                params![session_id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        let source_text: Option<String> = tx
            .query_row(
                "SELECT text FROM messages WHERE id = ?1",
                params![card.anchor.message_id.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        let context = source_text
            .as_deref()
            .map(|text| card.anchor.context_window(text, 240))
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| card.anchor.quote.clone());

        let depth = depth_goal.unwrap_or(card.depth);
        let title = clean_title(title.unwrap_or(&card.anchor.quote));
        let title = if title.is_empty() {
            "新会话".to_string()
        } else {
            title
        };

        let new_session = SessionId::new();
        let now = Utc::now().to_rfc3339();

        // 专题会话带的是卡片原始首答 + 之后的讨论，不能把追问再混回首答里。
        let turns = load_or_backfill_card_turns(&tx, &card)?;
        let first_answer = turns
            .iter()
            .find(|turn| turn.role == TurnRole::Assistant)
            .map(|turn| turn.text.clone())
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| card.answer.clone());
        let discussion_start = turns
            .iter()
            .position(|turn| turn.role == TurnRole::Assistant)
            .map(|index| index + 1)
            .unwrap_or(turns.len());

        tx.execute(
            "INSERT INTO sessions (id, title, created_at, updated_at, topic_id, profile_id)
             VALUES (?1, ?2, ?3, ?3, NULL,
                     (SELECT profile_id FROM sessions WHERE id = ?4))",
            params![new_session.as_str(), title, now, session_id],
        )?;

        let seed = SessionSeed {
            session_id: new_session.clone(),
            topic_id: TopicId::from(""),
            topic_title: title.clone(),
            source_session_id: card.session_id.clone(),
            source_title: parent_title,
            source_message_id: card.anchor.message_id.clone(),
            card_id: card.id.clone(),
            quote: card.anchor.quote.clone(),
            context,
            question: card.question.clone(),
            answer: first_answer,
            depth,
            metadata: metadata.unwrap_or_else(|| serde_json::json!({})),
        };
        tx.execute(
            "INSERT INTO session_seeds
                (session_id, topic_id, topic_title, source_session_id, source_title,
                 source_message_id, card_id, quote, context, question, answer, depth, metadata)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                seed.session_id.as_str(),
                seed.topic_id.as_str(),
                seed.topic_title,
                seed.source_session_id.as_str(),
                seed.source_title,
                seed.source_message_id.as_str(),
                seed.card_id.as_str(),
                seed.quote,
                seed.context,
                seed.question,
                seed.answer,
                seed.depth.as_str(),
                serde_json::to_string(&seed.metadata).unwrap_or_else(|_| "{}".into())
            ],
        )?;
        // 专题会话要带着这张卡里的讨论一起长：把首答之后的轮次落成普通消息，
        // 这样新会话的 history 和 UI 都能直接看到追问上下文。首答本身已经在 seed 里。
        for turn in &turns[discussion_start..] {
            if turn.text.trim().is_empty() {
                continue;
            }
            let mut message = match turn.role {
                TurnRole::User => Message::user(&new_session, turn.text.clone()),
                TurnRole::Assistant => Message::assistant(&new_session, turn.text.clone()),
            };
            message.created_at = turn.created_at;
            message.status = MessageStatus::Ok;
            insert_message(&tx, &message)?;
        }

        tx.execute(
            "INSERT OR REPLACE INTO session_links
                (parent_session_id, child_session_id, card_id, kind, metadata, created_at)
             VALUES (?1, ?2, ?3, 'promoted_from', ?4, ?5)",
            params![
                session_id,
                new_session.as_str(),
                card.id.as_str(),
                "{}",
                now
            ],
        )?;
        tx.execute(
            "UPDATE cards SET promoted_session_id = ?2 WHERE id = ?1",
            params![card.id.as_str(), new_session.as_str()],
        )?;

        tx.commit()?;
        Ok(Promotion {
            session_id: new_session.to_string(),
            topic_id: None,
            topic: None,
            seed,
        })
    }
}

fn map_topic_node(row: &Row<'_>) -> rusqlite::Result<TopicNode> {
    let metadata: String = row.get(7)?;
    Ok(TopicNode {
        id: row.get::<_, String>(0)?.into(),
        topic_id: row.get::<_, String>(1)?.into(),
        title: row.get(2)?,
        status: TopicNodeStatus::parse(&row.get::<_, String>(3)?).unwrap_or_default(),
        position: row.get(4)?,
        note: row.get(5)?,
        created_at: parse_dt(&row.get::<_, String>(6)?),
        metadata: serde_json::from_str(&metadata).unwrap_or_else(|_| serde_json::json!({})),
    })
}

fn map_topic_edge(row: &Row<'_>) -> rusqlite::Result<TopicEdge> {
    let metadata: String = row.get(6)?;
    Ok(TopicEdge {
        id: row.get::<_, String>(0)?.into(),
        from_topic_id: row.get::<_, String>(1)?.into(),
        to_topic_id: row.get::<_, String>(2)?.into(),
        kind: TopicEdgeKind::parse(&row.get::<_, String>(3)?).unwrap_or(TopicEdgeKind::Related),
        note: row.get(4)?,
        created_at: parse_dt(&row.get::<_, String>(5)?),
        metadata: serde_json::from_str(&metadata).unwrap_or_else(|_| serde_json::json!({})),
    })
}

fn prereq_reaches(conn: &Connection, start: &str, target: &str) -> Result<bool> {
    use std::collections::{HashSet, VecDeque};
    let mut queue = VecDeque::from([start.to_string()]);
    let mut seen = HashSet::new();
    while let Some(current) = queue.pop_front() {
        if current == target {
            return Ok(true);
        }
        if !seen.insert(current.clone()) {
            continue;
        }
        let mut stmt = conn.prepare(
            "SELECT to_topic_id FROM topic_edges
             WHERE from_topic_id = ?1 AND kind = 'prerequisite'",
        )?;
        let rows = stmt.query_map(params![current], |row| row.get::<_, String>(0))?;
        for row in rows {
            queue.push_back(row?);
        }
    }
    Ok(false)
}

fn map_card(row: &Row<'_>) -> rusqlite::Result<Card> {
    Ok(Card {
        id: row.get::<_, String>(0)?.into(),
        session_id: row.get::<_, String>(1)?.into(),
        anchor: Anchor {
            message_id: row.get::<_, String>(2)?.into(),
            char_start: row.get::<_, i64>(3)? as usize,
            char_end: row.get::<_, i64>(4)? as usize,
            quote: row.get(5)?,
        },
        depth: Depth::parse(&row.get::<_, String>(6)?).unwrap_or_default(),
        kind: row
            .get::<_, Option<String>>("kind")
            .ok()
            .flatten()
            .and_then(|value| CardKind::parse(&value))
            .unwrap_or_default(),
        question: row.get(8)?,
        answer: row.get(9)?,
        created_at: parse_dt(&row.get::<_, String>(10)?),
        promoted_session_id: row.get::<_, Option<String>>(11)?.map(SessionId::from),
        profile_id: row.get::<_, Option<String>>("profile_id").ok().flatten(),
        level: row.get::<_, Option<String>>("level").ok().flatten(),
        parent_card_id: row
            .get::<_, Option<String>>("parent_card_id")
            .ok()
            .flatten()
            .map(CardId::from),
        stack_depth: row
            .get::<_, Option<i64>>("stack_depth")
            .ok()
            .flatten()
            .unwrap_or(0) as u32,
    })
}

fn load_card_turns(conn: &Connection, card_id: &str) -> Result<Vec<CardTurn>> {
    let mut stmt = conn.prepare(
        "SELECT id, card_id, seq, role, text, level, profile_id, status, created_at
         FROM card_turns WHERE card_id = ?1 ORDER BY seq ASC, rowid ASC",
    )?;
    let rows = stmt.query_map(params![card_id], map_turn)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn insert_card_turn(conn: &Connection, turn: &CardTurn) -> Result<()> {
    conn.execute(
        "INSERT INTO card_turns (id, card_id, seq, role, text, level, profile_id, status, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            turn.id,
            turn.card_id.as_str(),
            turn.seq as i64,
            turn.role.as_str(),
            turn.text,
            turn.level,
            turn.profile_id,
            turn.status.as_str(),
            turn.created_at.to_rfc3339()
        ],
    )?;
    Ok(())
}

fn insert_message(conn: &Connection, message: &Message) -> Result<()> {
    conn.execute(
        "INSERT INTO messages (id, session_id, role, text, created_at, status, turn_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            message.id.as_str(),
            message.session_id.as_str(),
            message.role.as_str(),
            message.text,
            message.created_at.to_rfc3339(),
            message.status.as_str(),
            message.turn_id
        ],
    )?;
    Ok(())
}

/// 老卡片没有 card_turns：按旧 answer 的分隔符解析回填，只回填 card_turns，不改 cards.answer。
fn load_or_backfill_card_turns(conn: &Connection, card: &Card) -> Result<Vec<CardTurn>> {
    let existing = load_card_turns(conn, card.id.as_str())?;
    if !existing.is_empty() || card.answer.trim().is_empty() {
        return Ok(existing);
    }
    const SEP: &str = "\n\n---\n\n**追问：** ";
    let now = card.created_at;
    let mut turns: Vec<CardTurn> = Vec::new();
    let mut seq = 0u32;
    let mut push = |role: TurnRole, text: String| {
        turns.push(CardTurn {
            id: uuid::Uuid::new_v4().simple().to_string(),
            card_id: card.id.clone(),
            seq,
            role,
            text,
            level: card.level.clone(),
            profile_id: card.profile_id.clone(),
            status: TurnStatus::Done,
            created_at: now,
        });
        seq += 1;
    };

    let mut parts = card.answer.split(SEP);
    let first = parts.next().unwrap_or_default().trim_end().to_string();
    push(TurnRole::Assistant, first);
    for part in parts {
        let (question, answer) = match part.split_once("\n\n") {
            Some((q, a)) => (q.trim().to_string(), a.trim_end().to_string()),
            None => (part.trim().to_string(), String::new()),
        };
        push(TurnRole::User, question);
        push(TurnRole::Assistant, answer);
    }
    for turn in &turns {
        insert_card_turn(conn, turn)?;
    }
    Ok(turns)
}

fn load_card(conn: &Connection, id: &str) -> Result<Option<Card>> {
    Ok(conn
        .query_row(
            "SELECT id, session_id, message_id, char_start, char_end, quote, depth, kind, question,
                    answer, created_at, promoted_session_id
             FROM cards WHERE id = ?1",
            params![id],
            map_card,
        )
        .optional()?)
}

fn map_topic(row: &Row<'_>) -> rusqlite::Result<Topic> {
    let metadata: String = row.get(6)?;
    Ok(Topic {
        id: row.get::<_, String>(0)?.into(),
        title: row.get(1)?,
        summary: row.get(2)?,
        depth_goal: Depth::parse(&row.get::<_, String>(3)?).unwrap_or_default(),
        mastery: Mastery::parse(&row.get::<_, String>(4)?).unwrap_or_default(),
        created_at: parse_dt(&row.get::<_, String>(5)?),
        outline_md: row.get::<_, String>(7).unwrap_or_default(),
        metadata: serde_json::from_str(&metadata).unwrap_or_else(|_| serde_json::json!({})),
    })
}

fn load_topic(conn: &Connection, id: &str) -> Result<Option<Topic>> {
    Ok(conn
        .query_row(
            "SELECT id, title, summary, depth_goal, mastery, created_at, metadata, outline_md
             FROM topics WHERE id = ?1",
            params![id],
            map_topic,
        )
        .optional()?)
}

fn load_topic_for_session(conn: &Connection, session_id: &str) -> Result<Option<Topic>> {
    Ok(conn
        .query_row(
            "SELECT t.id, t.title, t.summary, t.depth_goal, t.mastery, t.created_at, t.metadata, t.outline_md
             FROM sessions s JOIN topics t ON t.id = s.topic_id
             WHERE s.id = ?1",
            params![session_id],
            map_topic,
        )
        .optional()?)
}

fn load_seed(conn: &Connection, session_id: &str) -> Result<Option<SessionSeed>> {
    Ok(conn
        .query_row(
            "SELECT session_id, topic_id, topic_title, source_session_id, source_title,
                    source_message_id, card_id, quote, context, question, answer, depth, metadata
             FROM session_seeds WHERE session_id = ?1",
            params![session_id],
            |row| {
                let metadata: String = row.get(12)?;
                Ok(SessionSeed {
                    session_id: row.get::<_, String>(0)?.into(),
                    topic_id: row.get::<_, String>(1)?.into(),
                    topic_title: row.get(2)?,
                    source_session_id: row.get::<_, String>(3)?.into(),
                    source_title: row.get(4)?,
                    source_message_id: row.get::<_, String>(5)?.into(),
                    card_id: row.get::<_, String>(6)?.into(),
                    quote: row.get(7)?,
                    context: row.get(8)?,
                    question: row.get(9)?,
                    answer: row.get(10)?,
                    depth: Depth::parse(&row.get::<_, String>(11)?).unwrap_or_default(),
                    metadata: serde_json::from_str(&metadata)
                        .unwrap_or_else(|_| serde_json::json!({})),
                })
            },
        )
        .optional()?)
}

fn clean_title(text: &str) -> String {
    text.lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(60)
        .collect()
}

fn map_turn(row: &Row<'_>) -> rusqlite::Result<CardTurn> {
    Ok(CardTurn {
        id: row.get(0)?,
        card_id: row.get::<_, String>(1)?.into(),
        seq: row.get::<_, i64>(2)? as u32,
        role: TurnRole::parse(&row.get::<_, String>(3)?).unwrap_or(TurnRole::Assistant),
        text: row.get(4)?,
        level: row.get(5)?,
        profile_id: row.get(6)?,
        status: TurnStatus::parse(&row.get::<_, String>(7)?).unwrap_or(TurnStatus::Done),
        created_at: parse_dt(&row.get::<_, String>(8)?),
    })
}

fn map_entry(row: &Row<'_>) -> rusqlite::Result<GlossaryEntry> {
    let message_id: Option<String> = row
        .get::<_, Option<String>>("last_message_id")
        .ok()
        .flatten();
    let anchor = message_id.map(|id| Anchor {
        message_id: id.into(),
        char_start: row
            .get::<_, Option<i64>>("last_char_start")
            .ok()
            .flatten()
            .unwrap_or(0) as usize,
        char_end: row
            .get::<_, Option<i64>>("last_char_end")
            .ok()
            .flatten()
            .unwrap_or(0) as usize,
        quote: row
            .get::<_, Option<String>>("last_quote")
            .ok()
            .flatten()
            .unwrap_or_default(),
    });
    let level: Option<String> = row.get::<_, Option<String>>("last_level").ok().flatten();
    Ok(GlossaryEntry {
        id: row.get::<_, String>(0)?.into(),
        term: row.get(1)?,
        gist: row.get(2)?,
        depth: Depth::parse(level.as_deref().unwrap_or("can_tune")).unwrap_or_default(),
        profile_id: row.get::<_, Option<String>>("last_profile").ok().flatten(),
        level,
        mastery: Mastery::parse(&row.get::<_, String>(3)?).unwrap_or_default(),
        source_anchor: anchor,
        session_id: row
            .get::<_, Option<String>>("last_session_id")
            .ok()
            .flatten()
            .map(SessionId::from),
        created_at: parse_dt(&row.get::<_, String>(4)?),
        updated_at: row
            .get::<_, Option<String>>(5)
            .ok()
            .flatten()
            .map(|value| parse_dt(&value)),
        encounter_count: row.get::<_, i64>("encounter_count").unwrap_or(0) as u32,
        last_seen: row
            .get::<_, Option<String>>("last_seen")
            .ok()
            .flatten()
            .map(|value| parse_dt(&value)),
        next_review_at: row
            .get::<_, Option<String>>("next_review_at")
            .ok()
            .flatten()
            .map(|value| parse_dt(&value)),
        last_card_id: row.get::<_, Option<String>>("last_card_id").ok().flatten(),
        review_count: row
            .get::<_, Option<i64>>("review_count")
            .ok()
            .flatten()
            .unwrap_or(0) as u32,
        interval_days: row
            .get::<_, Option<i64>>("interval_days")
            .ok()
            .flatten()
            .unwrap_or(0) as u32,
    })
}

fn review_at(days: i64) -> String {
    (Utc::now() + chrono::Duration::days(days)).to_rfc3339()
}

fn parse_dt(value: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(value)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use studydeck_core::{
        Anchor, Card, CardId, CardKind, CardTurn, Depth, Message, Topic, TurnRole, TurnStatus,
    };

    #[test]
    fn maintain_cleans_orphans_but_keeps_live_usage() {
        let path = std::env::temp_dir().join(format!(
            "studydeck-maintain-{}-{}.db",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let store = Store::open(&path).expect("open store");

        // 活会话 + 一条很旧的用量：不能被当成垃圾删掉
        let live = store.create_session().expect("session");
        let message = Message::assistant(&live.id, "一句话定义。");
        store.add_message(&message).expect("message");
        store
            .conn()
            .execute(
                "INSERT INTO turn_usage (turn_id, session_id, prompt_tokens, completion_tokens, created_at)
                 VALUES ('u-old', ?1, 1, 1, '2020-01-01T00:00:00+00:00')",
                params![live.id.as_str()],
            )
            .expect("usage");

        // 会话已经不存在的孤儿卡 + 指向它的遭遇记录
        store
            .conn()
            .execute(
                "INSERT INTO cards (id, session_id, message_id, char_start, char_end, quote, depth, question, answer, created_at)
                 VALUES ('orphan-card', 'gone', 'm', 0, 1, 'q', 'can_use', 'q', 'a', '2020-01-01T00:00:00+00:00')",
                [],
            )
            .expect("orphan card");
        store
            .conn()
            .execute(
                "INSERT INTO encounters (id, entry_id, gist, session_id, card_id, parent_card_id, message_id, char_start, char_end, quote, created_at)
                 VALUES ('enc1', 'entry-x', 'g', ?1, 'orphan-card', 'orphan-card', 'm', 0, 1, 'q', '2020-01-01T00:00:00+00:00')",
                params![live.id.as_str()],
            )
            .expect("encounter");

        let report = store.maintain(false).expect("maintain");
        assert!(report.dangling_cards >= 1, "orphan card should be removed");
        let usage: i64 = store
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM turn_usage WHERE turn_id = 'u-old'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(usage, 1, "live session usage must survive");
        let cards: i64 = store
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM cards WHERE id = 'orphan-card'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(cards, 0);
        let link: Option<String> = store
            .conn()
            .query_row(
                "SELECT card_id FROM encounters WHERE id = 'enc1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            link, None,
            "encounter is knowledge: keep the row, drop the card link"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn promote_card_creates_standalone_session_and_is_idempotent() {
        let path = std::env::temp_dir().join(format!(
            "studydeck-promote-{}-{}.db",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let store = Store::open(&path).expect("open store");

        let session = store.create_session().expect("session");
        let assistant = Message::assistant(&session.id, "采样率决定离散化的下界。");
        store.add_message(&assistant).expect("message");
        let anchor = Anchor::new(assistant.id.clone(), 0, 3, "采样率");
        let card = Card {
            id: CardId::new(),
            session_id: session.id.clone(),
            anchor,
            depth: Depth::CanDerive,
            kind: CardKind::Explain,
            question: "请解释这段内容。".into(),
            answer: "**一句话定义**：采样率是每秒样本数。".into(),
            promoted_session_id: None,
            profile_id: None,
            level: None,
            parent_card_id: None,
            stack_depth: 0,
            created_at: Utc::now(),
        };
        store.add_card(&card).expect("card");
        store
            .add_card_turn(&CardTurn {
                id: "turn-0".into(),
                card_id: card.id.clone(),
                seq: 0,
                role: TurnRole::Assistant,
                text: card.answer.clone(),
                level: None,
                profile_id: None,
                status: TurnStatus::Done,
                created_at: Utc::now(),
            })
            .expect("initial answer turn");
        store
            .add_card_turn(&CardTurn {
                id: "turn-1".into(),
                card_id: card.id.clone(),
                seq: 2,
                role: TurnRole::User,
                text: "为什么会混叠？".into(),
                level: None,
                profile_id: None,
                status: TurnStatus::Done,
                created_at: Utc::now(),
            })
            .expect("user turn");
        store
            .add_card_turn(&CardTurn {
                id: "turn-2".into(),
                card_id: card.id.clone(),
                seq: 3,
                role: TurnRole::Assistant,
                text: "因为高于奈奎斯特频率的分量会折回基带。".into(),
                level: None,
                profile_id: None,
                status: TurnStatus::Done,
                created_at: Utc::now(),
            })
            .expect("assistant turn");

        let promotion = store
            .promote_card(
                session.id.as_str(),
                card.id.as_str(),
                Some("采样率"),
                Some(Depth::CanDerive),
                None,
            )
            .expect("promote");
        assert!(promotion.topic.is_none());
        assert!(promotion.topic_id.is_none());
        assert!(store
            .topic_for_session(&promotion.session_id)
            .unwrap()
            .is_none());
        assert_eq!(promotion.seed.quote, "采样率");
        assert_eq!(promotion.seed.question, "请解释这段内容。");
        assert!(promotion.seed.source_session_id.as_str() == session.id.as_str());
        // 专题会话要携带卡片里的讨论，而不是只带一张静态首答
        let promoted_messages = store
            .messages(&promotion.session_id)
            .expect("promoted messages");
        assert_eq!(promoted_messages.len(), 2);
        assert_eq!(promoted_messages[0].role, Role::User);
        assert_eq!(promoted_messages[0].text, "为什么会混叠？");
        assert_eq!(promoted_messages[1].role, Role::Assistant);
        assert!(promoted_messages[1].text.contains("奈奎斯特频率"));
        let again = store
            .promote_card(session.id.as_str(), card.id.as_str(), None, None, None)
            .expect("idempotent promote");
        assert_eq!(again.session_id, promotion.session_id);
        assert!(again.topic.is_none());

        store
            .delete_session(&promotion.session_id)
            .expect("delete promoted session");
        let recreated = store
            .promote_card(session.id.as_str(), card.id.as_str(), None, None, None)
            .expect("re-promote after delete");
        assert_ne!(recreated.session_id, promotion.session_id);

        drop(store);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn promote_card_splits_legacy_merged_answer() {
        let path = std::env::temp_dir().join(format!(
            "studydeck-promote-legacy-{}-{}.db",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let store = Store::open(&path).expect("open store");

        let session = store.create_session().expect("session");
        let assistant = Message::assistant(&session.id, "采样率决定离散化的下界。");
        store.add_message(&assistant).expect("message");
        let merged = concat!(
            "采样率是每秒样本数。\n\n---\n\n**追问：** 为什么会混叠？\n\n",
            "高于奈奎斯特频率的分量会折回基带。"
        );
        let card = Card {
            id: CardId::new(),
            session_id: session.id.clone(),
            anchor: Anchor::new(assistant.id.clone(), 0, 3, "采样率"),
            depth: Depth::CanDerive,
            kind: CardKind::Explain,
            question: "请解释这段内容。".into(),
            answer: merged.into(),
            promoted_session_id: None,
            profile_id: None,
            level: None,
            parent_card_id: None,
            stack_depth: 0,
            created_at: Utc::now(),
        };
        store.add_card(&card).expect("card");

        let promotion = store
            .promote_card(session.id.as_str(), card.id.as_str(), None, None, None)
            .expect("promote");
        assert_eq!(promotion.seed.answer, "采样率是每秒样本数。");
        let promoted_messages = store
            .messages(&promotion.session_id)
            .expect("promoted messages");
        assert_eq!(promoted_messages.len(), 2);
        assert_eq!(promoted_messages[0].role, Role::User);
        assert_eq!(promoted_messages[0].text, "为什么会混叠？");
        assert_eq!(promoted_messages[1].role, Role::Assistant);
        assert!(promoted_messages[1].text.contains("奈奎斯特频率"));
        // 回填只写 card_turns，不改原始 cards.answer
        let stored = store.card_by_id(card.id.as_str()).unwrap().unwrap();
        assert_eq!(stored.answer, merged);

        drop(store);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn delete_topic_can_keep_or_delete_sessions() {
        let path = std::env::temp_dir().join(format!(
            "studydeck-delete-topic-{}-{}.db",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let store = Store::open(&path).expect("open store");

        let topic = Topic::new("采样定理", "", Depth::CanTune);
        let other = Topic::new("奈奎斯特频率", "", Depth::CanTune);
        store.create_topic(&topic).expect("topic");
        store.create_topic(&other).expect("topic other");
        let session = store
            .create_session_in_topic(topic.id.as_str())
            .expect("session");
        store
            .add_message(&Message::user(&session.id, "hello"))
            .expect("message");
        store
            .add_topic_node(topic.id.as_str(), "节点")
            .expect("node");
        store
            .add_topic_edge(
                other.id.as_str(),
                topic.id.as_str(),
                TopicEdgeKind::Prerequisite,
                "",
                None,
            )
            .expect("edge");
        let kept = store
            .delete_topic(topic.id.as_str(), false)
            .expect("delete keep");
        assert_eq!(kept.sessions_kept, 1);
        assert!(store.get_session(session.id.as_str()).unwrap().is_some());
        assert!(store
            .topic_for_session(session.id.as_str())
            .unwrap()
            .is_none());
        assert!(store.topic(topic.id.as_str()).unwrap().is_none());
        assert!(store.edges_for_topic(topic.id.as_str()).unwrap().is_empty());

        let topic2 = Topic::new("混叠", "", Depth::CanTune);
        store.create_topic(&topic2).expect("topic2");
        let session2 = store
            .create_session_in_topic(topic2.id.as_str())
            .expect("session2");
        store
            .add_message(&Message::user(&session2.id, "hello"))
            .expect("message2");
        let deleted = store
            .delete_topic(topic2.id.as_str(), true)
            .expect("delete sessions");
        assert_eq!(deleted.sessions_deleted, 1);
        assert!(store.get_session(session2.id.as_str()).unwrap().is_none());
        assert!(store.messages(session2.id.as_str()).unwrap().is_empty());

        drop(store);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn outline_parse_preserves_manual_nodes() {
        let path = std::env::temp_dir().join(format!(
            "studydeck-nodes-{}-{}.db",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let store = Store::open(&path).expect("open store");
        let topic = Topic::new("采样定理", "", Depth::CanTune);
        store.create_topic(&topic).expect("topic");
        let manual = store
            .add_topic_node(topic.id.as_str(), "手工节点")
            .expect("manual node");
        store
            .update_topic_node(
                topic.id.as_str(),
                manual.id.as_str(),
                None,
                Some(TopicNodeStatus::Done),
                None,
                None,
            )
            .expect("status");

        let nodes = store
            .replace_topic_nodes(topic.id.as_str(), &["采样率".into(), "混叠".into()])
            .expect("parse");
        assert_eq!(nodes.len(), 3);
        let manual_after = nodes
            .iter()
            .find(|node| node.title == "手工节点")
            .expect("manual kept");
        assert_eq!(manual_after.status, TopicNodeStatus::Done);
        assert!(nodes.iter().any(|node| node.title == "采样率"));

        drop(store);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn usage_totals_are_aggregated_per_session() {
        let path = std::env::temp_dir().join(format!(
            "studydeck-usage-{}-{}.db",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let store = Store::open(&path).expect("open store");
        let session = store.create_session().expect("session");
        store
            .add_turn_usage("t1", session.id.as_str(), 120, 30, 1)
            .expect("usage");
        store
            .add_turn_usage("t2", session.id.as_str(), 80, 20, 2)
            .expect("usage");
        let usage = store.session_usage(session.id.as_str()).expect("totals");
        assert_eq!(usage.prompt_tokens, 200);
        assert_eq!(usage.completion_tokens, 50);
        assert_eq!(usage.total_tokens, 250);
        assert_eq!(usage.turns, 2);
        drop(store);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn session_profile_can_be_selected() {
        let path = std::env::temp_dir().join(format!(
            "studydeck-session-profile-{}-{}.db",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let store = Store::open(&path).expect("open store");
        let session = store.create_session().expect("session");
        assert_eq!(store.session_profile(session.id.as_str()).unwrap(), None);
        store
            .set_session_profile(session.id.as_str(), Some("translation"))
            .expect("set profile");
        assert_eq!(
            store
                .session_profile(session.id.as_str())
                .unwrap()
                .as_deref(),
            Some("translation")
        );
        assert_eq!(
            store
                .get_session(session.id.as_str())
                .unwrap()
                .unwrap()
                .profile_id
                .as_deref(),
            Some("translation")
        );
        store
            .set_session_profile(session.id.as_str(), None)
            .expect("clear profile");
        assert_eq!(store.session_profile(session.id.as_str()).unwrap(), None);
        drop(store);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn card_turns_backfill_and_ledger_pointer() {
        let path = std::env::temp_dir().join(format!(
            "studydeck-turns-{}-{}.db",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let store = Store::open(&path).expect("open store");
        let session = store.create_session().expect("session");
        let anchor = Anchor::new(studydeck_core::MessageId("m1".into()), 0, 2, "采样");
        let card = Card {
            id: CardId::new(),
            session_id: session.id.clone(),
            anchor: anchor.clone(),
            depth: Depth::CanTune,
            kind: CardKind::Explain,
            question: "请解释这段内容。".into(),
            answer: "首答\n\n---\n\n**追问：** 为什么？\n\n因为采样定理。".into(),
            promoted_session_id: None,
            profile_id: None,
            level: None,
            parent_card_id: None,
            stack_depth: 0,
            created_at: Utc::now(),
        };
        store.add_card(&card).expect("card");

        // 老卡懒回填：首答 + 一轮追问，重复调用不重复插
        let turns = store.ensure_card_turns(&card).expect("turns");
        assert_eq!(turns.len(), 3);
        assert!(matches!(turns[0].role, TurnRole::Assistant));
        assert!(matches!(turns[1].role, TurnRole::User));
        assert_eq!(turns[1].text, "为什么？");
        assert!(matches!(turns[2].role, TurnRole::Assistant));
        assert_eq!(store.ensure_card_turns(&card).expect("again").len(), 3);

        // 账本指针：最近一次遭遇的 card_id
        store
            .record_encounter(
                "采样定理",
                "首答",
                None,
                None,
                Some(&anchor),
                Some(&session.id),
                None,
                Some(card.id.as_str()),
            )
            .expect("encounter");
        let entry = store
            .match_entry("采样定理")
            .expect("match")
            .expect("entry");
        assert_eq!(entry.last_card_id.as_deref(), Some(card.id.as_str()));
        let detail = store
            .entry_encounters(entry.id.as_str())
            .expect("encounters");
        assert_eq!(detail.len(), 1);
        assert_eq!(detail[0].card_id.as_deref(), Some(card.id.as_str()));

        // 删卡级联删线程
        store.delete_card_tree(card.id.as_str()).expect("delete");
        assert!(store
            .card_turns(card.id.as_str())
            .expect("turns")
            .is_empty());
        drop(store);
        let _ = std::fs::remove_file(path);
    }
}
