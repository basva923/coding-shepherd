//! SQLite storage.
//!
//! Performance model
//! - WAL mode: readers never block the writer and vice versa.
//! - One dedicated writer thread owns the only read-write connection. Jobs
//!   queue on a channel and everything that is waiting is committed in a
//!   single transaction (group commit), so a burst of events from many
//!   sessions costs one fsync-free WAL append instead of one per event.
//!   Each job runs in its own savepoint, so a failing job cannot poison the
//!   batch, and callers are only answered after the commit succeeded.
//! - A small pool of read-only connections serves queries off the async
//!   runtime threads.
//! - Prepared statements are cached per connection.

use rusqlite::{Connection, OpenFlags};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use tokio::sync::oneshot;

pub type DbResult<T> = Result<T, String>;

/// A queued write: runs inside the batch transaction and returns the
/// function that reports the outcome once the batch is committed (`true`) or
/// was lost (`false`).
type Job = Box<dyn FnOnce(&Connection) -> Box<dyn FnOnce(bool) + Send> + Send>;

const MAX_BATCH: usize = 512;
const MAX_READERS: usize = 4;

const SCHEMA: &[&str] = &[
    // v1
    "
    CREATE TABLE meta (key TEXT PRIMARY KEY, value BLOB NOT NULL) WITHOUT ROWID;

    CREATE TABLE users (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );

    CREATE TABLE passkeys (
        credential_id BLOB PRIMARY KEY,
        user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        algorithm INTEGER NOT NULL,
        public_key BLOB NOT NULL,
        sign_count INTEGER NOT NULL DEFAULT 0,
        name TEXT NOT NULL DEFAULT '',
        created_at INTEGER NOT NULL,
        last_used_at INTEGER
    );

    -- Browser logins. Only a hash of the cookie value is stored.
    CREATE TABLE logins (
        token_hash BLOB PRIMARY KEY,
        user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        created_at INTEGER NOT NULL,
        expires_at INTEGER NOT NULL,
        last_seen_at INTEGER NOT NULL,
        user_agent TEXT NOT NULL DEFAULT ''
    ) WITHOUT ROWID;

    CREATE TABLE workers (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        kind TEXT NOT NULL DEFAULT 'remote',
        public_key BLOB NOT NULL,
        info TEXT NOT NULL DEFAULT '{}',
        created_at INTEGER NOT NULL,
        last_seen_at INTEGER,
        revoked_at INTEGER
    );

    -- One-time worker enrollment codes; only a hash is stored.
    CREATE TABLE enrollments (
        code_hash BLOB PRIMARY KEY,
        name TEXT NOT NULL DEFAULT '',
        created_at INTEGER NOT NULL,
        expires_at INTEGER NOT NULL,
        used_at INTEGER,
        worker_id TEXT
    ) WITHOUT ROWID;

    CREATE TABLE sessions (
        id TEXT PRIMARY KEY,
        worker_id TEXT NOT NULL,
        kind TEXT NOT NULL,
        parent_id TEXT,
        title TEXT NOT NULL DEFAULT '',
        title_locked INTEGER NOT NULL DEFAULT 0,
        spec TEXT NOT NULL,
        state TEXT NOT NULL DEFAULT 'starting',
        state_reason TEXT,
        model TEXT,
        preview TEXT NOT NULL DEFAULT '',
        last_seq INTEGER NOT NULL DEFAULT 0,
        input_tokens INTEGER NOT NULL DEFAULT 0,
        output_tokens INTEGER NOT NULL DEFAULT 0,
        cache_read_tokens INTEGER NOT NULL DEFAULT 0,
        cache_write_tokens INTEGER NOT NULL DEFAULT 0,
        reasoning_tokens INTEGER NOT NULL DEFAULT 0,
        model_calls INTEGER NOT NULL DEFAULT 0,
        cost REAL NOT NULL DEFAULT 0,
        credits_nano INTEGER NOT NULL DEFAULT 0,
        context_tokens INTEGER NOT NULL DEFAULT 0,
        context_limit INTEGER NOT NULL DEFAULT 0,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        archived_at INTEGER
    );
    CREATE INDEX sessions_by_worker ON sessions(worker_id);

    CREATE TABLE events (
        session_id TEXT NOT NULL,
        seq INTEGER NOT NULL,
        ts INTEGER NOT NULL,
        kind TEXT NOT NULL,
        data TEXT NOT NULL,
        PRIMARY KEY (session_id, seq)
    );

    -- Full-text index over what people and agents said and ran.
    CREATE VIRTUAL TABLE events_fts USING fts5(
        text,
        session_id UNINDEXED,
        seq UNINDEXED,
        kind UNINDEXED,
        tokenize = 'porter unicode61'
    );

    -- Security-relevant actions (sign-ins, enrollments, revocations, …).
    CREATE TABLE audit (
        id INTEGER PRIMARY KEY,
        ts INTEGER NOT NULL,
        actor TEXT NOT NULL,
        action TEXT NOT NULL,
        detail TEXT NOT NULL DEFAULT ''
    );
    ",
    // v2: reusable join keys, for machines that come and go (dev containers).
    "
    CREATE TABLE join_keys (
        id TEXT PRIMARY KEY,
        key_hash BLOB NOT NULL UNIQUE,
        name TEXT NOT NULL DEFAULT '',
        created_at INTEGER NOT NULL,
        last_used_at INTEGER,
        uses INTEGER NOT NULL DEFAULT 0,
        revoked_at INTEGER
    );
    ALTER TABLE workers ADD COLUMN join_key_id TEXT;
    ",
    // v3: skills for the orchestrator. A row is a skill the owner wrote, or
    // their changes to one that ships with the server (NULL = as shipped).
    // The orchestrator's instructions are no longer stored with each session.
    "
    CREATE TABLE skills (
        name TEXT PRIMARY KEY,
        description TEXT,
        body TEXT,
        enabled INTEGER NOT NULL DEFAULT 1,
        updated_at INTEGER NOT NULL
    ) WITHOUT ROWID;
    UPDATE sessions SET spec = json_remove(spec, '$.system_prompt') WHERE kind = 'orchestrator';
    -- A login remembers the passkey it was made with, so removing the
    -- passkey can end it.
    ALTER TABLE logins ADD COLUMN credential_id BLOB;
    ",
    // v4: what a session cost in US dollars, for agents that report it
    // (Claude Code).
    "
    ALTER TABLE sessions ADD COLUMN cost_usd REAL NOT NULL DEFAULT 0;
    ",
    // v5: projects. A project is a folder on a worker, with a name, and every
    // coding session belongs to one. Until now a session only knew its
    // worker and a directory, so the projects that were there in all but
    // name are made from those: the folder a worker was limited to, and
    // every other folder sessions ran in (never a home directory).
    "
    CREATE TABLE projects (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        worker_id TEXT NOT NULL,
        dir TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        UNIQUE (worker_id, dir)
    );
    ALTER TABLE sessions ADD COLUMN project_id TEXT;

    INSERT INTO projects (id, name, worker_id, dir, created_at)
    SELECT 'prj_' || lower(hex(randomblob(10))), name, id, rtrim(json_extract(info, '$.roots[0]'), '/'), created_at
    FROM workers
    WHERE revoked_at IS NULL
      AND json_extract(info, '$.roots[0]') LIKE '/_%'
      AND rtrim(json_extract(info, '$.roots[0]'), '/') <> rtrim(coalesce(json_extract(info, '$.home'), ''), '/');

    INSERT OR IGNORE INTO projects (id, name, worker_id, dir, created_at)
    SELECT 'prj_' || lower(hex(randomblob(10))), replace(s.cwd, rtrim(s.cwd, replace(s.cwd, '/', '')), ''), s.worker_id, s.cwd, min(s.created_at)
    FROM (SELECT worker_id, rtrim(json_extract(spec, '$.cwd'), '/') AS cwd, created_at FROM sessions WHERE kind = 'coding') s
    JOIN workers w ON w.id = s.worker_id AND w.revoked_at IS NULL
    WHERE s.cwd LIKE '/_%'
      AND s.cwd <> rtrim(coalesce(json_extract(w.info, '$.home'), ''), '/')
      AND NOT EXISTS (
          SELECT 1 FROM projects p
          WHERE p.worker_id = s.worker_id AND (s.cwd = p.dir OR substr(s.cwd, 1, length(p.dir) + 1) = p.dir || '/'))
    GROUP BY s.worker_id, s.cwd;

    -- The project a session ran in: the nearest one around its folder.
    UPDATE sessions SET project_id = (
        SELECT p.id FROM projects p
        WHERE p.worker_id = sessions.worker_id
          AND (rtrim(json_extract(sessions.spec, '$.cwd'), '/') = p.dir
               OR substr(json_extract(sessions.spec, '$.cwd'), 1, length(p.dir) + 1) = p.dir || '/')
        ORDER BY length(p.dir) DESC LIMIT 1)
    WHERE kind = 'coding';
    ",
    // v6: routines. A routine is a prompt that starts a session in a project
    // on a schedule; a session remembers the routine that started it.
    "
    CREATE TABLE routines (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        prompt TEXT NOT NULL,
        schedule TEXT NOT NULL,
        project_id TEXT NOT NULL,
        worktree INTEGER NOT NULL DEFAULT 0,
        enabled INTEGER NOT NULL DEFAULT 1,
        created_at INTEGER NOT NULL,
        since INTEGER NOT NULL,
        last_run_at INTEGER,
        last_result TEXT,
        last_session_id TEXT
    );
    ALTER TABLE sessions ADD COLUMN routine_id TEXT;
    ",
    // v7: the pictures of a trace (what an agent was shown), beside the
    // events and in the parts they arrive in. `id` is a hash of the bytes,
    // so a picture a session shows twice is stored once.
    "
    CREATE TABLE images (
        session_id TEXT NOT NULL,
        id TEXT NOT NULL,
        offset INTEGER NOT NULL,
        size INTEGER NOT NULL,
        data BLOB NOT NULL,
        PRIMARY KEY (session_id, id, offset)
    );
    ",
];

pub struct Db {
    path: PathBuf,
    writer: mpsc::Sender<Job>,
    readers: Arc<Mutex<Vec<Connection>>>,
}

fn configure(conn: &Connection, read_only: bool) -> rusqlite::Result<()> {
    conn.busy_timeout(std::time::Duration::from_secs(10))?;
    conn.set_prepared_statement_cache_capacity(64);
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -16000;
         PRAGMA mmap_size = 268435456;",
    )?;
    if read_only {
        conn.execute_batch("PRAGMA query_only = ON;")?;
    } else {
        // NORMAL in WAL mode never corrupts the database; at worst the very
        // last transactions are lost on power failure, and workers replay
        // anything that was not acknowledged.
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA wal_autocheckpoint = 2000;
             PRAGMA journal_size_limit = 67108864;",
        )?;
    }
    Ok(())
}

fn migrate(conn: &mut Connection) -> rusqlite::Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    for (index, sql) in SCHEMA.iter().enumerate().skip(version.max(0) as usize) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.execute_batch(&format!("PRAGMA user_version = {}", index + 1))?;
        tx.commit()?;
    }
    Ok(())
}

impl Db {
    pub fn open(path: &Path) -> DbResult<Db> {
        let mut conn = Connection::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        configure(&conn, false).map_err(|e| e.to_string())?;
        migrate(&mut conn).map_err(|e| format!("database migration failed: {e}"))?;

        let (writer, jobs) = mpsc::channel::<Job>();
        std::thread::Builder::new().name("db-writer".into()).spawn(move || writer_loop(conn, jobs)).map_err(|e| e.to_string())?;
        Ok(Db { path: path.to_owned(), writer, readers: Arc::new(Mutex::new(Vec::new())) })
    }

    /// Run a write. Resolves after the transaction containing it committed.
    pub async fn write<T, F>(&self, work: F) -> DbResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        let job: Job = Box::new(move |conn| {
            let outcome = run_in_savepoint(conn, work);
            Box::new(move |committed| {
                let outcome = if committed { outcome } else { Err("the transaction could not be committed".to_owned()) };
                let _ = tx.send(outcome);
            })
        });
        self.writer.send(job).map_err(|_| "database writer stopped".to_owned())?;
        rx.await.map_err(|_| "database writer stopped".to_owned())?
    }

    /// Queue a write without waiting for it; `done` runs after the commit.
    pub fn write_behind<F, D>(&self, work: F, done: D)
    where
        F: FnOnce(&Connection) -> rusqlite::Result<()> + Send + 'static,
        D: FnOnce(DbResult<()>) + Send + 'static,
    {
        let job: Job = Box::new(move |conn| {
            let outcome = run_in_savepoint(conn, work);
            Box::new(move |committed| done(if committed { outcome } else { Err("the transaction could not be committed".to_owned()) }))
        });
        if self.writer.send(job).is_err() {
            shepherd_protocol::error!("database writer stopped; a write was dropped");
        }
    }

    /// Wait until everything queued so far is committed.
    pub async fn flush(&self) {
        let _ = self.write(|_| Ok(())).await;
    }

    /// Run a read-only query on a pooled connection.
    pub async fn read<T, F>(&self, work: F) -> DbResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    {
        let (pool, path) = (self.readers.clone(), self.path.clone());
        tokio::task::spawn_blocking(move || {
            let pooled = pool.lock().unwrap().pop();
            let conn = match pooled {
                Some(conn) => conn,
                None => {
                    let conn =
                        Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(|e| e.to_string())?;
                    configure(&conn, true).map_err(|e| e.to_string())?;
                    conn
                }
            };
            let result = work(&conn).map_err(|e| e.to_string());
            let mut pool = pool.lock().unwrap();
            if pool.len() < MAX_READERS {
                pool.push(conn);
            }
            result
        })
        .await
        .map_err(|e| format!("database task failed: {e}"))?
    }
}

fn run_in_savepoint<T>(conn: &Connection, work: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> DbResult<T> {
    conn.execute_batch("SAVEPOINT job").map_err(|e| e.to_string())?;
    match work(conn) {
        Ok(value) => {
            conn.execute_batch("RELEASE job").map_err(|e| e.to_string())?;
            Ok(value)
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK TO job; RELEASE job");
            Err(e.to_string())
        }
    }
}

fn writer_loop(conn: Connection, jobs: mpsc::Receiver<Job>) {
    while let Ok(first) = jobs.recv() {
        let mut batch = vec![first];
        while batch.len() < MAX_BATCH {
            match jobs.try_recv() {
                Ok(job) => batch.push(job),
                Err(_) => break,
            }
        }
        let began = conn.execute_batch("BEGIN IMMEDIATE");
        let reports: Vec<_> = batch.into_iter().map(|job| job(&conn)).collect();
        let committed = began.is_ok() && conn.execute_batch("COMMIT").is_ok();
        if !committed {
            let _ = conn.execute_batch("ROLLBACK");
            shepherd_protocol::error!("database commit failed; {} writes were not stored", reports.len());
        }
        for report in reports {
            report(committed);
        }
    }
    // Leave a compact, fully checkpointed file behind on clean shutdown.
    let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA optimize;");
}

/// Turn free text into a safe FTS5 query: every word becomes a quoted prefix
/// term, all of which must match. User input never reaches the FTS query
/// syntax, so stray quotes or operators cannot cause errors.
pub fn fts_query(input: &str) -> Option<String> {
    let terms: Vec<String> =
        input.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|word| !word.is_empty()).take(12).map(|word| format!("\"{word}\"*")).collect();
    if terms.is_empty() { None } else { Some(terms.join(" ")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db() -> (Db, PathBuf) {
        let path = std::env::temp_dir().join(format!("shepherd-db-test-{}.db", shepherd_protocol::enc::random_b32(8)));
        (Db::open(&path).unwrap(), path)
    }

    fn cleanup(path: &Path) {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    /// The database of the previous release is taken over as it is.
    #[test]
    fn a_database_of_the_previous_release_is_migrated() {
        let mut conn = Connection::open_in_memory().unwrap();
        // What 0.3 left behind: the first two schema versions, with data.
        for (index, sql) in SCHEMA.iter().take(2).enumerate() {
            conn.execute_batch(sql).unwrap();
            conn.execute_batch(&format!("PRAGMA user_version = {}", index + 1)).unwrap();
        }
        conn.execute_batch(
            r#"
            INSERT INTO users (id, name, created_at) VALUES ('u1', 'Owner', 1);
            INSERT INTO logins (token_hash, user_id, created_at, expires_at, last_seen_at) VALUES (x'01', 'u1', 1, 2, 1);
            INSERT INTO sessions (id, worker_id, kind, spec, created_at, updated_at) VALUES
                ('s1', 'w1', 'orchestrator', '{"backend":"copilot","cwd":"/","system_prompt":"You are the orchestrator of old."}', 1, 1),
                ('s2', 'w1', 'coding', '{"backend":"copilot","cwd":"/repo","system_prompt":"Mind the tests."}', 1, 1);
            "#,
        )
        .unwrap();

        migrate(&mut conn).unwrap();
        assert_eq!(conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0)).unwrap(), SCHEMA.len() as i64);
        // Logins made before passkeys were remembered stay valid, tied to none.
        let login: Option<Vec<u8>> = conn.query_row("SELECT credential_id FROM logins WHERE user_id = 'u1'", [], |row| row.get(0)).unwrap();
        assert_eq!(login, None);
        // Shepherd's instructions are no longer part of a conversation; a coding session keeps its own.
        let spec = |id: &str| conn.query_row("SELECT spec FROM sessions WHERE id = ?1", [id], |row| row.get::<_, String>(0)).unwrap();
        assert_eq!(spec("s1"), r#"{"backend":"copilot","cwd":"/"}"#);
        assert!(spec("s2").contains("Mind the tests."));
        assert_eq!(conn.query_row("SELECT count(*) FROM skills", [], |row| row.get::<_, i64>(0)).unwrap(), 0);
        // Migrating again changes nothing.
        migrate(&mut conn).unwrap();
    }

    /// Sessions from before projects existed are sorted into projects made
    /// from where they ran.
    #[test]
    fn folders_that_sessions_ran_in_become_projects() {
        let mut conn = Connection::open_in_memory().unwrap();
        for (index, sql) in SCHEMA.iter().take(4).enumerate() {
            conn.execute_batch(sql).unwrap();
            conn.execute_batch(&format!("PRAGMA user_version = {}", index + 1)).unwrap();
        }
        conn.execute_batch(
            r#"
            INSERT INTO workers (id, name, public_key, info, created_at) VALUES
                ('local', 'This server', x'', '{"home":"/home/ann"}', 1),
                ('w_shop', 'shop', x'01', '{"home":"/home/ann","roots":["/home/ann/code/shop"]}', 2),
                ('w_home', 'old laptop', x'02', '{"home":"/home/bob","roots":["/home/bob/"]}', 3);
            INSERT INTO workers (id, name, public_key, info, created_at, revoked_at) VALUES ('w_gone', 'gone', x'03', '{"roots":["/srv/gone"]}', 4, 5);
            INSERT INTO sessions (id, worker_id, kind, spec, created_at, updated_at) VALUES
                ('o1', 'local', 'orchestrator', '{"backend":"copilot","cwd":"/var/lib/shepherd/orchestrator"}', 1, 1),
                ('a1', 'local', 'coding', '{"backend":"copilot","cwd":"/home/ann/code/blog"}', 10, 10),
                ('a2', 'local', 'coding', '{"backend":"copilot","cwd":"/home/ann/code/blog/"}', 11, 11),
                ('a3', 'local', 'coding', '{"backend":"copilot","cwd":"/home/ann"}', 12, 12),
                ('s1', 'w_shop', 'coding', '{"backend":"claude","cwd":"/home/ann/code/shop"}', 13, 13),
                ('s2', 'w_shop', 'coding', '{"backend":"claude","cwd":"/home/ann/code/shop/api"}', 14, 14),
                ('s3', 'w_shop', 'coding', '{"backend":"claude","cwd":"/home/ann/code/shop-old"}', 15, 15),
                ('g1', 'w_gone', 'coding', '{"backend":"copilot","cwd":"/srv/gone"}', 16, 16),
                ('b1', 'w_home', 'coding', '{"backend":"copilot","cwd":"/home/bob/site"}', 17, 17);
            "#,
        )
        .unwrap();
        migrate(&mut conn).unwrap();

        let mut projects: Vec<(String, String, String)> = conn
            .prepare("SELECT name, worker_id, dir FROM projects ORDER BY dir")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        projects.sort();
        let expected = [
            ("blog", "local", "/home/ann/code/blog"),
            // The folder a worker was limited to carries the worker's name.
            ("shop", "w_shop", "/home/ann/code/shop"),
            ("shop-old", "w_shop", "/home/ann/code/shop-old"),
            ("site", "w_home", "/home/bob/site"),
        ];
        assert_eq!(projects, expected.map(|(name, worker, dir)| (name.to_owned(), worker.to_owned(), dir.to_owned())));

        let project_of = |id: &str| -> Option<String> {
            conn.query_row("SELECT p.name FROM sessions s LEFT JOIN projects p ON p.id = s.project_id WHERE s.id = ?1", [id], |row| row.get(0)).unwrap()
        };
        assert_eq!(project_of("a1").as_deref(), Some("blog"));
        assert_eq!(project_of("a2").as_deref(), Some("blog"), "a trailing slash is the same folder");
        assert_eq!(project_of("s1").as_deref(), Some("shop"));
        assert_eq!(project_of("s2").as_deref(), Some("shop"), "a folder inside a project belongs to it");
        assert_eq!(project_of("s3").as_deref(), Some("shop-old"), "a folder that only starts the same does not");
        assert_eq!(project_of("b1").as_deref(), Some("site"));
        // A home directory is never a project; neither is anything of a removed worker, nor Shepherd's own folder.
        for none in ["a3", "g1", "o1"] {
            assert_eq!(project_of(none), None, "{none}");
        }
    }

    #[tokio::test]
    async fn writes_are_batched_isolated_and_readable() {
        let (db, path) = temp_db();
        // A failing job must not take its neighbours down.
        let bad = db.write(|c| c.execute("INSERT INTO no_such_table VALUES (1)", []));
        let good = db.write(|c| c.execute("INSERT INTO meta (key, value) VALUES ('a', x'01')", []));
        let (bad, good) = tokio::join!(bad, good);
        assert!(bad.is_err());
        assert_eq!(good.unwrap(), 1);

        // A burst of writes all lands; flush makes it visible to readers.
        for i in 0..300 {
            db.write_behind(
                move |c| c.execute("INSERT INTO audit (ts, actor, action) VALUES (?1, 'test', 'burst')", [i]).map(drop),
                |result| assert!(result.is_ok()),
            );
        }
        db.flush().await;
        let count: i64 = db.read(|c| c.query_row("SELECT count(*) FROM audit", [], |r| r.get(0))).await.unwrap();
        assert_eq!(count, 300);

        // Readers cannot write.
        assert!(db.read(|c| c.execute("DELETE FROM audit", [])).await.is_err());

        // Reopening keeps the data and does not re-run migrations.
        drop(db);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let db = Db::open(&path).unwrap();
        let count: i64 = db.read(|c| c.query_row("SELECT count(*) FROM audit", [], |r| r.get(0))).await.unwrap();
        assert_eq!(count, 300);
        cleanup(&path);
    }

    #[tokio::test]
    async fn a_picture_is_stored_in_parts_and_read_whole() {
        use crate::images::Part;
        use crate::store;
        let (db, path) = temp_db();
        let picture: Vec<u8> = (0..2500u32).map(|n| n as u8).collect();
        let part = |id: &str, offset: usize, end: usize| Part {
            id: id.into(),
            offset: offset as u64,
            size: picture.len() as u64,
            data: picture[offset..end].to_vec(),
        };
        let read = |session: &'static str, id: &'static str| db.read(move |c| store::image(c, session, id));
        // Until the last part is there, there is no picture.
        let first = vec![part("aa", 0, 1000), part("aa", 1000, 2000)];
        db.write(move |c| store::image_parts_insert(c, "s1", &first)).await.unwrap();
        assert_eq!(read("s1", "aa").await.unwrap(), None);
        // Parts that come again (a worker replays what was not acknowledged) change nothing.
        let rest = vec![part("aa", 1000, 2000), part("aa", 2000, 2500), part("bb", 1000, 2000)];
        db.write(move |c| store::image_parts_insert(c, "s1", &rest)).await.unwrap();
        assert_eq!(read("s1", "aa").await.unwrap().as_deref(), Some(picture.as_slice()));
        // A picture with a hole, one of another session, one that never was.
        assert_eq!(read("s1", "bb").await.unwrap(), None);
        assert_eq!(read("s2", "aa").await.unwrap(), None);
        assert_eq!(read("s1", "cc").await.unwrap(), None);
        // It goes with its session.
        db.write(|c| store::session_delete(c, "s1")).await.unwrap();
        assert_eq!(read("s1", "aa").await.unwrap(), None);
        cleanup(&path);
    }

    #[tokio::test]
    async fn full_text_search_finds_prefixes_and_survives_odd_input() {
        let (db, path) = temp_db();
        db.write(|c| {
            c.execute("INSERT INTO events_fts (text, session_id, seq, kind) VALUES ('Refactoring the authentication middleware', 's1', 1, 'assistant')", [])?;
            c.execute("INSERT INTO events_fts (text, session_id, seq, kind) VALUES ('cargo test --workspace', 's2', 4, 'tool_start')", [])
        })
        .await
        .unwrap();
        let search = |text: &'static str| {
            let query = fts_query(text);
            db.read(move |c| {
                let Some(query) = query else { return Ok(Vec::new()) };
                let mut stmt = c.prepare("SELECT session_id FROM events_fts WHERE events_fts MATCH ?1 ORDER BY rank")?;
                stmt.query_map([query], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()
            })
        };
        assert_eq!(search("authent middle").await.unwrap(), vec!["s1"]);
        assert_eq!(search("refactor").await.unwrap(), vec!["s1"], "porter stemming");
        assert_eq!(search("\"cargo\" (test* NEAR").await.unwrap(), Vec::<String>::new(), "operators are plain words, and all words must match");
        assert_eq!(search("\"cargo\" -(test*").await.unwrap(), vec!["s2"], "query syntax is neutralised");
        assert!(search("  ''  ").await.unwrap().is_empty());
        assert_eq!(fts_query("a-b c"), Some("\"a\"* \"b\"* \"c\"*".into()));
        cleanup(&path);
    }
}
