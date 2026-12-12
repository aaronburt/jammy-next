use super::env_var;
use rusqlite::Connection;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

const MIGRATIONS: &[&str] = &[
    "CREATE TABLE jobs (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        schedule TEXT NOT NULL,
        timezone TEXT NOT NULL,
        prompt TEXT NOT NULL,
        level TEXT NOT NULL,
        once INTEGER NOT NULL DEFAULT 0,
        enabled INTEGER NOT NULL DEFAULT 1,
        next_run INTEGER,
        created INTEGER NOT NULL,
        last_run INTEGER,
        last_status TEXT,
        last_run_id TEXT
    );
    CREATE TABLE runs (
        id TEXT PRIMARY KEY,
        job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
        started INTEGER NOT NULL,
        finished INTEGER,
        status TEXT NOT NULL,
        content TEXT NOT NULL DEFAULT '',
        error TEXT,
        outputs TEXT
    );
    CREATE INDEX runs_by_job ON runs (job_id, started DESC);",
    "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
    "CREATE TABLE mcp_servers (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        slug TEXT NOT NULL UNIQUE,
        transport TEXT NOT NULL,
        url TEXT NOT NULL DEFAULT '',
        command TEXT NOT NULL DEFAULT '',
        headers TEXT NOT NULL DEFAULT '{}',
        env TEXT NOT NULL DEFAULT '{}',
        approval TEXT NOT NULL DEFAULT 'risky',
        enabled INTEGER NOT NULL DEFAULT 1,
        disabled_tools TEXT NOT NULL DEFAULT '[]',
        tools TEXT,
        checked INTEGER,
        error TEXT,
        created INTEGER NOT NULL
    );",
    "CREATE TABLE sessions (id TEXT PRIMARY KEY, created INTEGER NOT NULL, expires INTEGER NOT NULL);",
    "CREATE TABLE chats (
        id TEXT PRIMARY KEY,
        title TEXT NOT NULL,
        created INTEGER NOT NULL,
        updated INTEGER NOT NULL,
        source TEXT NOT NULL DEFAULT 'jammy',
        pinned INTEGER NOT NULL DEFAULT 0,
        rev INTEGER NOT NULL,
        meta TEXT NOT NULL DEFAULT '{}'
    );
    CREATE INDEX chats_by_rev ON chats (rev);
    CREATE TABLE messages (
        chat_id TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
        seq INTEGER NOT NULL,
        id TEXT NOT NULL,
        role TEXT NOT NULL,
        content TEXT NOT NULL,
        refs TEXT,
        meta TEXT NOT NULL DEFAULT '{}',
        created INTEGER NOT NULL,
        PRIMARY KEY (chat_id, seq)
    );
    CREATE INDEX messages_by_id ON messages (chat_id, id);
    CREATE TABLE attachments (id TEXT PRIMARY KEY, data TEXT NOT NULL, created INTEGER NOT NULL);
    ALTER TABLE jobs ADD COLUMN chat_id TEXT;
    ALTER TABLE runs ADD COLUMN chat_id TEXT;",
    // Each Discord channel, thread or DM the bot answers in is one Jammy chat.
    "CREATE TABLE discord_links (channel_id TEXT PRIMARY KEY, chat_id TEXT NOT NULL);",
    // The shell check's old Auto (rate and ask before risky commands) is now called Approval, and Auto decides by itself.
    // A saved Auto keeps asking.
    "UPDATE settings SET value = 'approval' WHERE key = 'shell_risk' AND value = 'auto';",
    // Routing decisions and effort raises (see routing.rs).
    "CREATE TABLE route_log (
        id INTEGER PRIMARY KEY,
        at INTEGER NOT NULL,
        chat_id TEXT NOT NULL,
        kind TEXT NOT NULL,
        from_value TEXT,
        to_value TEXT,
        reason TEXT NOT NULL DEFAULT ''
    );
    CREATE INDEX route_log_by_at ON route_log (at);",
    // How far each quiet chat has been read for auto-saved memories (see memory.rs).
    "CREATE TABLE memory_digests (
        chat_id TEXT PRIMARY KEY REFERENCES chats(id) ON DELETE CASCADE,
        seq INTEGER NOT NULL DEFAULT 0,
        updated INTEGER NOT NULL,
        at INTEGER NOT NULL,
        saved TEXT NOT NULL DEFAULT '[]',
        note TEXT NOT NULL DEFAULT '',
        model TEXT,
        error TEXT
    );",
    // The privacy shield's details: hidden (with their placeholder label) or allowed, everywhere or in one chat.
    "CREATE TABLE privacy_facts (
        id INTEGER PRIMARY KEY,
        action TEXT NOT NULL,
        label TEXT,
        value TEXT NOT NULL,
        chat_id TEXT REFERENCES chats(id) ON DELETE CASCADE,
        created INTEGER NOT NULL
    );",
    // Secrets for scripts the agent runs in the runner container, and the scripts the user allowed to use them for good
    // (see secrets.rs). Neither the page nor the workspace ever gets a value back.
    "CREATE TABLE secrets (
        name TEXT PRIMARY KEY,
        value TEXT NOT NULL,
        note TEXT NOT NULL DEFAULT '',
        created INTEGER NOT NULL,
        updated INTEGER NOT NULL
    );
    CREATE TABLE trusted_scripts (
        hash TEXT PRIMARY KEY,
        name TEXT NOT NULL DEFAULT '',
        script TEXT NOT NULL,
        secrets TEXT NOT NULL,
        created INTEGER NOT NULL,
        last_run INTEGER
    );",
];

pub struct Store(Mutex<Connection>);

impl Store {
    pub fn from_env() -> Result<Option<Self>, String> {
        let Some(dir) = env_var("JAMMY_DATA_DIR") else {
            return Ok(None);
        };
        std::fs::create_dir_all(&dir).map_err(|e| format!("can't create JAMMY_DATA_DIR {dir}: {e}"))?;
        Self::open(&Path::new(&dir).join("jammy.db")).map(Some)
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        let conn = Connection::open(path).map_err(|e| format!("can't open {}: {e}", path.display()))?;
        Self::migrate(conn)
    }

    #[cfg(test)]
    pub fn memory() -> Self {
        Self::migrate(Connection::open_in_memory().unwrap()).unwrap()
    }

    fn migrate(mut conn: Connection) -> Result<Self, String> {
        let fail = |e: rusqlite::Error| format!("can't prepare the database: {e}");
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;")
            .map_err(fail)?;
        let done: usize = conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0)).map(|v| v as usize).map_err(fail)?;
        if done > MIGRATIONS.len() {
            return Err("the database was written by a newer Jammy".into());
        }
        for (index, sql) in MIGRATIONS.iter().enumerate().skip(done) {
            let tx = conn.transaction().map_err(fail)?;
            tx.execute_batch(sql).map_err(fail)?;
            tx.execute_batch(&format!("PRAGMA user_version = {}", index + 1)).map_err(fail)?;
            tx.commit().map_err(fail)?;
        }
        Ok(Self(Mutex::new(conn)))
    }

    pub fn conn(&self) -> MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_shell_check_from_before_the_three_modes_keeps_asking() {
        let dir = std::env::temp_dir().join(format!("jammy-store-safety-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("jammy.db");
        let _ = std::fs::remove_file(&path);
        {
            let conn = Connection::open(&path).unwrap();
            let before = MIGRATIONS.iter().position(|m| m.contains("key = 'shell_risk'")).unwrap();
            for sql in &MIGRATIONS[..before] {
                conn.execute_batch(sql).unwrap();
            }
            conn.execute_batch(&format!("PRAGMA user_version = {before}")).unwrap();
            conn.execute("INSERT INTO settings (key, value) VALUES ('shell_risk', 'auto')", []).unwrap();
        }
        let store = Store::open(&path).unwrap();
        let mode: String = store.conn().query_row("SELECT value FROM settings WHERE key = 'shell_risk'", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "approval");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migrations_run_once_and_a_reopened_database_keeps_its_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jammy.db");
        {
            let store = Store::open(&path).unwrap();
            store
                .conn()
                .execute(
                    "INSERT INTO jobs (id, name, schedule, timezone, prompt, level, created) VALUES ('a','n','* * * * *','UTC','p','quick',1)",
                    [],
                )
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        let count: i64 = store.conn().query_row("SELECT COUNT(*) FROM jobs", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 1);
        let version: i64 = store.conn().query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version as usize, MIGRATIONS.len());
    }

    #[test]
    fn deleting_a_job_deletes_its_runs() {
        let store = Store::memory();
        let conn = store.conn();
        conn.execute(
            "INSERT INTO jobs (id, name, schedule, timezone, prompt, level, created) VALUES ('a','n','* * * * *','UTC','p','quick',1)",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO runs (id, job_id, started, status) VALUES ('r','a',1,'ok')", []).unwrap();
        conn.execute("DELETE FROM jobs WHERE id = 'a'", []).unwrap();
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM runs", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 0);
    }
}
