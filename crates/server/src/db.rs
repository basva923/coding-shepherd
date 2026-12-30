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
//!
//! When the storage itself fails (the disk is full, cannot be written)
//! - Nothing is ever reported as stored that is not. A write someone waits
//!   for (`write`) fails, and so does every later one, at once, until the
//!   storage works again.
//! - A write nobody waits for (`write_behind`) is not dropped: what it holds
//!   is already true in memory and has been shown, so the disk has to catch
//!   up. Those writes stay queued, in their order, and are tried again every
//!   few seconds, for as long as the process lives. Workers are acknowledged
//!   only by such a write having committed, so they keep what was not stored.
//! - `storage()` says whether the database can be written and, when not,
//!   why: whoever takes in new work asks first, so that the queue holds no
//!   more than what was under way when the storage failed.
//! - A small pool of read-only connections serves queries off the async
//!   runtime threads.
//! - Prepared statements are cached per connection.

use rusqlite::{Connection, OpenFlags};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use tokio::sync::{oneshot, watch};

pub type DbResult<T> = Result<T, String>;

/// A queued write.
trait Write: Send {
    /// Do the write inside the batch transaction, in a savepoint of its own.
    /// `Err`: the storage itself refused it (and why), which fails the batch.
    fn run(&mut self, conn: &Connection) -> Result<(), String>;
    /// Nobody waits for it: it is tried again until the storage takes it.
    fn kept(&self) -> bool;
    /// The batch was committed (`true`), or this write is given up (`false`).
    fn done(self: Box<Self>, committed: bool);
}

type Job = Box<dyn Write>;

const NOT_COMMITTED: &str = "the transaction could not be committed";

/// A write someone waits for: run once, and told how it went.
struct Awaited<T, F> {
    work: Option<F>,
    outcome: Option<DbResult<T>>,
    reply: oneshot::Sender<DbResult<T>>,
}

impl<T, F> Write for Awaited<T, F>
where
    T: Send + 'static,
    F: FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
{
    fn run(&mut self, conn: &Connection) -> Result<(), String> {
        let Some(work) = self.work.take() else { return Ok(()) };
        let (outcome, refused) = run_in_savepoint(conn, work);
        self.outcome = Some(outcome);
        refused.map_or(Ok(()), Err)
    }

    fn kept(&self) -> bool {
        false
    }

    fn done(self: Box<Self>, committed: bool) {
        let outcome = if committed { self.outcome } else { None };
        let _ = self.reply.send(outcome.unwrap_or_else(|| Err(NOT_COMMITTED.to_owned())));
    }
}

/// A write nobody waits for: run again until the storage takes it.
struct Behind<F, D> {
    work: F,
    outcome: DbResult<()>,
    done: D,
}

impl<F, D> Write for Behind<F, D>
where
    F: FnMut(&Connection) -> rusqlite::Result<()> + Send + 'static,
    D: FnOnce(DbResult<()>) + Send + 'static,
{
    fn run(&mut self, conn: &Connection) -> Result<(), String> {
        let (outcome, refused) = run_in_savepoint(conn, &mut self.work);
        self.outcome = outcome;
        refused.map_or(Ok(()), Err)
    }

    fn kept(&self) -> bool {
        true
    }

    fn done(self: Box<Self>, committed: bool) {
        (self.done)(if committed { self.outcome } else { Err(NOT_COMMITTED.to_owned()) });
    }
}

const MAX_BATCH: usize = 512;
/// How long the writer waits before it tries a storage that failed again.
const RETRY: Duration = Duration::from_secs(3);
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
    // v8: what was spent, and saved prompts.
    //
    // `spend` is a ledger beside the traces: tokens, model calls and cost per
    // quarter of an hour (UTC), project, agent and model. It is written with
    // the events it is counted from and outlives the sessions: what was
    // spent stays spent when a session is deleted. A quarter of an hour,
    // because time zones differ by as little as that, and a day is the
    // owner's day (see `spend.rs`).
    //
    // It starts with what the traces hold. Tokens are the sum of the model
    // calls. Cost is reported as a running total per session, which starts
    // over when the agent's process does: what a report adds is the
    // difference with the one before it, or all of it when it is lower.
    "
    CREATE TABLE spend (
        bucket INTEGER NOT NULL,
        project_id TEXT NOT NULL,
        backend TEXT NOT NULL,
        model TEXT NOT NULL,
        calls INTEGER NOT NULL DEFAULT 0,
        input INTEGER NOT NULL DEFAULT 0,
        output INTEGER NOT NULL DEFAULT 0,
        cache_read INTEGER NOT NULL DEFAULT 0,
        cache_write INTEGER NOT NULL DEFAULT 0,
        reasoning INTEGER NOT NULL DEFAULT 0,
        premium REAL NOT NULL DEFAULT 0,
        credits_nano INTEGER NOT NULL DEFAULT 0,
        usd REAL NOT NULL DEFAULT 0,
        PRIMARY KEY (bucket, project_id, backend, model)
    ) WITHOUT ROWID;

    CREATE TEMP TABLE spend_source AS
    SELECT e.session_id, e.seq, max(e.ts, 0) / 900000 AS bucket, e.kind,
           coalesce(s.project_id, '') AS project_id,
           substr(coalesce(json_extract(s.spec, '$.backend'), ''), 1, 40) AS backend,
           substr(coalesce(s.model, json_extract(s.spec, '$.model'), ''), 1, 100) AS model,
           json_extract(e.data, '$.model') AS said,
           json_extract(e.data, '$.input') AS input,
           json_extract(e.data, '$.output') AS output,
           json_extract(e.data, '$.cache_read') AS cache_read,
           json_extract(e.data, '$.cache_write') AS cache_write,
           json_extract(e.data, '$.reasoning') AS reasoning,
           json_extract(e.data, '$.usd') AS usd,
           json_extract(e.data, '$.credits_nano') AS credits_nano,
           json_extract(e.data, '$.premium_requests') AS premium
    FROM events e JOIN sessions s ON s.id = e.session_id
    WHERE e.kind IN ('usage', 'cost') AND json_valid(e.data) AND json_valid(s.spec);

    INSERT INTO spend (bucket, project_id, backend, model, calls, input, output, cache_read, cache_write, reasoning)
    SELECT bucket, project_id, backend, CASE WHEN typeof(said) = 'text' AND said <> '' THEN substr(said, 1, 100) ELSE model END, count(*),
           CAST(total(CASE WHEN typeof(input) = 'integer' THEN min(max(input, 0), 1000000000000) ELSE 0 END) AS INTEGER),
           CAST(total(CASE WHEN typeof(output) = 'integer' THEN min(max(output, 0), 1000000000000) ELSE 0 END) AS INTEGER),
           CAST(total(CASE WHEN typeof(cache_read) = 'integer' THEN min(max(cache_read, 0), 1000000000000) ELSE 0 END) AS INTEGER),
           CAST(total(CASE WHEN typeof(cache_write) = 'integer' THEN min(max(cache_write, 0), 1000000000000) ELSE 0 END) AS INTEGER),
           CAST(total(CASE WHEN typeof(reasoning) = 'integer' THEN min(max(reasoning, 0), 1000000000000) ELSE 0 END) AS INTEGER)
    FROM spend_source WHERE kind = 'usage' GROUP BY 1, 2, 3, 4;

    INSERT INTO spend (bucket, project_id, backend, model, usd)
    SELECT bucket, project_id, backend, model, sum(added) FROM (
        SELECT bucket, project_id, backend, model, usd - CASE WHEN usd >= lag(usd, 1, 0) OVER run THEN lag(usd, 1, 0) OVER run ELSE 0 END AS added
        FROM spend_source WHERE kind = 'cost' AND typeof(usd) IN ('integer', 'real') AND usd >= 0 AND usd < 1e9
        WINDOW run AS (PARTITION BY session_id ORDER BY seq))
    WHERE added > 0 GROUP BY 1, 2, 3, 4
    ON CONFLICT (bucket, project_id, backend, model) DO UPDATE SET usd = usd + excluded.usd;

    INSERT INTO spend (bucket, project_id, backend, model, premium)
    SELECT bucket, project_id, backend, model, sum(added) FROM (
        SELECT bucket, project_id, backend, model, premium - CASE WHEN premium >= lag(premium, 1, 0) OVER run THEN lag(premium, 1, 0) OVER run ELSE 0 END AS added
        FROM spend_source WHERE kind = 'cost' AND typeof(premium) IN ('integer', 'real') AND premium >= 0 AND premium < 1e9
        WINDOW run AS (PARTITION BY session_id ORDER BY seq))
    WHERE added > 0 GROUP BY 1, 2, 3, 4
    ON CONFLICT (bucket, project_id, backend, model) DO UPDATE SET premium = premium + excluded.premium;

    INSERT INTO spend (bucket, project_id, backend, model, credits_nano)
    SELECT bucket, project_id, backend, model, CAST(total(added) AS INTEGER) FROM (
        SELECT bucket, project_id, backend, model,
               credits_nano - CASE WHEN credits_nano >= lag(credits_nano, 1, 0) OVER run THEN lag(credits_nano, 1, 0) OVER run ELSE 0 END AS added
        FROM spend_source WHERE kind = 'cost' AND typeof(credits_nano) = 'integer' AND credits_nano >= 0 AND credits_nano < 1000000000000000
        WINDOW run AS (PARTITION BY session_id ORDER BY seq))
    WHERE added > 0 GROUP BY 1, 2, 3, 4
    ON CONFLICT (bucket, project_id, backend, model) DO UPDATE SET credits_nano = credits_nano + excluded.credits_nano;

    DROP TABLE spend_source;

    -- Prompts the owner saved, to be had in a message box by typing a slash
    -- and their name.
    CREATE TABLE prompts (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL UNIQUE,
        text TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
    ",
    // v9: a saved prompt is a routine without a schedule. For a moment they
    // were a table of their own; what was saved there becomes routines that
    // run in no project and at no time, under the name they had (or that
    // name with "-prompt", where a routine has it already).
    "
    INSERT INTO routines (id, name, prompt, schedule, project_id, worktree, enabled, created_at, since)
    SELECT 'rtn_' || substr(p.id, 5),
           CASE WHEN EXISTS (SELECT 1 FROM routines r WHERE lower(r.name) = lower(p.name)) THEN p.name || '-prompt' ELSE p.name END,
           p.text, '', '', 0, 1, p.created_at, p.created_at
    FROM prompts p;
    DROP TABLE prompts;
    ",
    // v10: what the owner has read. `read_seq` is how far they read a
    // session, `news_seq` the last event that is news to them (a turn that
    // ended, a question, a failure): a session is unread while the second
    // is beyond the first. `spoke`: the agent said something since the last
    // news. Everything that is there counts as read: nobody wants a hundred
    // unread sessions for having updated.
    "
    ALTER TABLE sessions ADD COLUMN read_seq INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE sessions ADD COLUMN news_seq INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE sessions ADD COLUMN spoke INTEGER NOT NULL DEFAULT 0;
    ",
    // v11: port forwarding. A forward is a port of a worker's machine that
    // another machine listens for on its own localhost: another worker, or
    // a forwarder — the forwarding script, known by the hash of its token
    // (and, until it traded it in, by the hash of its one-time code). One
    // port of a machine is listened for once.
    "
    CREATE TABLE forwarders (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        token_hash BLOB,
        code_hash BLOB,
        code_expires_at INTEGER,
        created_at INTEGER NOT NULL,
        last_seen_at INTEGER
    );
    CREATE TABLE forwards (
        id TEXT PRIMARY KEY,
        worker_id TEXT NOT NULL,
        port INTEGER NOT NULL,
        to_kind TEXT NOT NULL,
        to_id TEXT NOT NULL,
        local_port INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        UNIQUE (to_kind, to_id, local_port)
    );
    ",
    // v12: what the runs of a routine work with: the agent, its model,
    // reasoning effort and context window. Empty: the owner's default.
    "
    ALTER TABLE routines ADD COLUMN agent TEXT NOT NULL DEFAULT '';
    ALTER TABLE routines ADD COLUMN model TEXT NOT NULL DEFAULT '';
    ALTER TABLE routines ADD COLUMN effort TEXT NOT NULL DEFAULT '';
    ALTER TABLE routines ADD COLUMN context_tier TEXT NOT NULL DEFAULT '';
    ",
    // v13: a routine runs in any number of projects: their ids, as a JSON
    // list. The one it had becomes a list of one.
    "
    ALTER TABLE routines ADD COLUMN project_ids TEXT NOT NULL DEFAULT '[]';
    UPDATE routines SET project_ids = json_array(project_id) WHERE project_id <> '';
    ALTER TABLE routines DROP COLUMN project_id;
    ",
    // v14: the vault (see `vault.rs`). `vault_keys` holds the vault key
    // sealed for each way to open it: a passkey, or (no credential) the
    // recovery code. `secrets.sealed` is a value sealed with the vault key.
    // Names and notes are not secret: agents are told them.
    "
    CREATE TABLE vault_keys (
        credential_id BLOB UNIQUE REFERENCES passkeys(credential_id) ON DELETE CASCADE,
        salt BLOB NOT NULL,
        sealed BLOB NOT NULL,
        created_at INTEGER NOT NULL
    );
    CREATE UNIQUE INDEX vault_recovery ON vault_keys ((credential_id IS NULL)) WHERE credential_id IS NULL;
    CREATE TABLE secrets (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        note TEXT NOT NULL DEFAULT '',
        sealed BLOB NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        last_used_at INTEGER
    );
    -- With which projects a secret is shared; it goes with either.
    CREATE TABLE secret_projects (
        secret_id TEXT NOT NULL REFERENCES secrets(id) ON DELETE CASCADE,
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        PRIMARY KEY (secret_id, project_id)
    ) WITHOUT ROWID;
    CREATE INDEX secret_projects_by_project ON secret_projects(project_id);
    ",
];

pub struct Db {
    path: PathBuf,
    writer: mpsc::Sender<Job>,
    readers: Arc<Mutex<Vec<Connection>>>,
    /// Why the database cannot be written, while it cannot.
    storage: watch::Receiver<Option<String>>,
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
        configure(&conn, false).map_err(|e| format!("cannot write to the database {} ({e}): is the disk full?", path.display()))?;
        migrate(&mut conn).map_err(|e| format!("database migration failed: {e}"))?;

        let (writer, jobs) = mpsc::channel::<Job>();
        let (health, storage) = watch::channel(None);
        std::thread::Builder::new().name("db-writer".into()).spawn(move || writer_loop(conn, jobs, health)).map_err(|e| e.to_string())?;
        Ok(Db { path: path.to_owned(), writer, readers: Arc::new(Mutex::new(Vec::new())), storage })
    }

    /// Whether the database can be written: `None`, or why it cannot. The
    /// receiver sees every change.
    pub fn storage(&self) -> watch::Receiver<Option<String>> {
        self.storage.clone()
    }

    /// Why nothing can be stored right now, when nothing can.
    pub fn failing(&self) -> Option<String> {
        self.storage.borrow().clone()
    }

    /// Run a write. Resolves after the transaction containing it committed;
    /// fails at once while the storage does.
    pub async fn write<T, F>(&self, work: F) -> DbResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    {
        if let Some(reason) = self.failing() {
            return Err(format!("nothing can be stored: {reason}"));
        }
        let (reply, answered) = oneshot::channel();
        let job: Job = Box::new(Awaited { work: Some(work), outcome: None, reply });
        self.writer.send(job).map_err(|_| "database writer stopped".to_owned())?;
        answered.await.map_err(|_| "database writer stopped".to_owned())?
    }

    /// Queue a write without waiting for it; `done` runs after the commit.
    /// While the storage fails the write waits, and is tried again (which
    /// is why `work` can run more than once: all but its last run are
    /// rolled back).
    pub fn write_behind<F, D>(&self, work: F, done: D)
    where
        F: FnMut(&Connection) -> rusqlite::Result<()> + Send + 'static,
        D: FnOnce(DbResult<()>) + Send + 'static,
    {
        let job: Job = Box::new(Behind { work, outcome: Ok(()), done });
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

/// Whether an error says that the storage itself failed, rather than that
/// the statement was wrong: the first is nobody's mistake and passes.
fn storage_refused(error: &rusqlite::Error) -> bool {
    use rusqlite::ErrorCode::{CannotOpen, DiskFull, ReadOnly, SystemIoFailure};
    matches!(error.sqlite_error_code(), Some(DiskFull | SystemIoFailure | ReadOnly | CannotOpen))
}

/// Run one write in a savepoint of its own. Returns how it went and, when
/// the storage itself refused it, why.
fn run_in_savepoint<T>(conn: &Connection, work: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> (DbResult<T>, Option<String>) {
    let refused = |e: &rusqlite::Error| storage_refused(e).then(|| e.to_string());
    if let Err(e) = conn.execute_batch("SAVEPOINT job") {
        return (Err(e.to_string()), refused(&e));
    }
    match work(conn) {
        Ok(value) => match conn.execute_batch("RELEASE job") {
            Ok(()) => (Ok(value), None),
            Err(e) => (Err(e.to_string()), refused(&e)),
        },
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK TO job; RELEASE job");
            (Err(e.to_string()), refused(&e))
        }
    }
}

/// Run a batch in one transaction. `Err`: the storage refused it, and
/// nothing of the batch is stored. `probe`: also write something, so that
/// a batch with nothing in it still tells whether the storage works.
fn attempt(conn: &Connection, batch: &mut [Job], probe: bool) -> Result<(), String> {
    let mut run = || -> Result<(), String> {
        conn.execute_batch("BEGIN IMMEDIATE").map_err(|e| e.to_string())?;
        for job in batch.iter_mut() {
            job.run(conn)?;
        }
        if probe {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64);
            crate::store::meta_set(conn, "storage_probe", &now.to_be_bytes()).map_err(|e| e.to_string())?;
        }
        conn.execute_batch("COMMIT").map_err(|e| e.to_string())
    };
    run().inspect_err(|_| {
        let _ = conn.execute_batch("ROLLBACK");
    })
}

fn writer_loop(conn: Connection, jobs: mpsc::Receiver<Job>, health: watch::Sender<Option<String>>) {
    // What a failed storage did not take, in its order: tried again first.
    let mut waiting: VecDeque<Job> = VecDeque::new();
    let mut failing = false;
    let mut open = true;
    while open || !waiting.is_empty() {
        // While the storage fails there is always something to try: at
        // least whether it works again (the wait is further down).
        if waiting.is_empty() && !failing {
            match jobs.recv() {
                Ok(job) => waiting.push_back(job),
                Err(_) => break,
            }
        }
        while waiting.len() < MAX_BATCH {
            match jobs.try_recv() {
                Ok(job) => waiting.push_back(job),
                Err(_) => break,
            }
        }
        let mut batch: Vec<Job> = waiting.drain(..waiting.len().min(MAX_BATCH)).collect();
        match attempt(&conn, &mut batch, failing) {
            Ok(()) => {
                if std::mem::take(&mut failing) {
                    shepherd_protocol::info!("the database can be written again");
                    health.send_replace(None);
                }
                for job in batch {
                    job.done(true);
                }
            }
            Err(reason) => {
                if !std::mem::replace(&mut failing, true) {
                    shepherd_protocol::error!("the database cannot be written ({reason}); what is under way waits for it");
                }
                health.send_if_modified(|current| {
                    let changed = current.as_deref() != Some(reason.as_str());
                    *current = Some(reason.clone());
                    changed
                });
                // Whoever waits is told. The rest stays in front, in order.
                let mut kept: VecDeque<Job> = VecDeque::new();
                for job in batch {
                    if job.kept() { kept.push_back(job) } else { job.done(false) }
                }
                kept.append(&mut waiting);
                waiting = kept;
                if !open {
                    shepherd_protocol::error!("the database could not be written to the end; {} writes were not stored", waiting.len());
                    break;
                }
                // Try again in a moment. What arrives meanwhile joins the
                // queue, or is told at once that it cannot be stored.
                let again = Instant::now() + RETRY;
                while open {
                    match jobs.recv_timeout(again.saturating_duration_since(Instant::now())) {
                        Ok(job) if job.kept() => waiting.push_back(job),
                        Ok(job) => job.done(false),
                        Err(mpsc::RecvTimeoutError::Timeout) => break,
                        Err(mpsc::RecvTimeoutError::Disconnected) => open = false,
                    }
                }
            }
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

    /// What the traces say was spent before there was a ledger is in it.
    #[test]
    fn the_ledger_starts_with_what_the_traces_hold() {
        let mut conn = Connection::open_in_memory().unwrap();
        for (index, sql) in SCHEMA.iter().take(7).enumerate() {
            conn.execute_batch(sql).unwrap();
            conn.execute_batch(&format!("PRAGMA user_version = {}", index + 1)).unwrap();
        }
        // Quarter 2 starts at 1 800 000 ms.
        conn.execute_batch(
            r#"
            INSERT INTO sessions (id, worker_id, kind, spec, model, project_id, created_at, updated_at) VALUES
                ('c1', 'w', 'coding', '{"backend":"claude","cwd":"/shop"}', 'sonnet', 'prj_shop', 1, 1),
                ('g1', 'w', 'coding', '{"backend":"copilot","cwd":"/blog","model":"auto"}', NULL, 'prj_blog', 1, 1),
                ('o1', 'w', 'orchestrator', '{"backend":"claude","cwd":"/"}', NULL, NULL, 1, 1);
            INSERT INTO events (session_id, seq, ts, kind, data) VALUES
                ('c1', 1, 100, 'user', '{"text":"hi"}'),
                ('c1', 2, 200, 'usage', '{"model":"haiku","input":100,"output":20,"cache_read":50,"cache_write":5,"reasoning":7,"cost":1.0}'),
                ('c1', 3, 300, 'usage', '{"model":"haiku","input":10,"output":5}'),
                ('c1', 4, 400, 'usage', '{"input":1,"output":1}'),
                ('c1', 5, 500, 'cost', '{"usd":0.25}'),
                ('c1', 6, 1800000, 'cost', '{"usd":0.75}'),
                -- The agent's process was started again: its total starts over.
                ('c1', 7, 1800100, 'cost', '{"usd":0.125}'),
                ('c1', 8, 1800200, 'cost', '{"usd":0.375}'),
                -- What is no amount counts for nothing, and does not look like a new start.
                ('c1', 9, 1800300, 'cost', '{"usd":"much"}'),
                ('c1', 10, 1800400, 'cost', '{"usd":-4}'),
                ('c1', 11, 1800500, 'cost', '{"usd":0.5}'),
                ('c1', 12, 1800600, 'usage', '{"model":7,"input":-5,"output":"x","cache_read":99999999999999999}'),
                ('g1', 1, 100, 'cost', '{"credits_nano":500,"premium_requests":2}'),
                ('g1', 2, 200, 'cost', '{"credits_nano":900,"premium_requests":2}'),
                ('g1', 3, 300, 'cost', '{"credits_nano":100,"premium_requests":1}'),
                ('g1', 4, 400, 'usage', '{"input":3}'),
                ('o1', 1, 100, 'usage', '{"model":"opus","input":40,"output":2}'),
                -- A trace whose session is gone, and an event that is no JSON.
                ('gone', 1, 100, 'usage', '{"input":1000}'),
                ('c1', 13, 100, 'usage', 'not json');
            "#,
        )
        .unwrap();
        migrate(&mut conn).unwrap();

        type Row = (i64, String, String, String, i64, i64, i64, i64, f64, i64, f64);
        let rows: Vec<Row> = conn
            .prepare("SELECT bucket, project_id, backend, model, calls, input, output, cache_read, premium, credits_nano, usd FROM spend ORDER BY project_id, bucket, model")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let row = |bucket, project: &str, backend: &str, model: &str, calls, input, output, cache_read, premium, credits, usd| -> Row {
            (bucket, project.into(), backend.into(), model.into(), calls, input, output, cache_read, premium, credits, usd)
        };
        let expected = [
            // Shepherd's own conversations have no project.
            row(0, "", "claude", "opus", 1, 40, 2, 0, 0.0, 0, 0.0),
            // 500, then 400 more, then a new start at 100; 2 requests, then a new start at 1.
            row(0, "prj_blog", "copilot", "auto", 1, 3, 0, 0, 3.0, 1000, 0.0),
            row(0, "prj_shop", "claude", "haiku", 2, 110, 25, 50, 0.0, 0, 0.0),
            // A call that names no model is the session's; so is what it cost.
            row(0, "prj_shop", "claude", "sonnet", 1, 1, 1, 0, 0.0, 0, 0.25),
            // 0.5 more, a new start worth 0.125, 0.25 more, 0.125 more.
            row(2, "prj_shop", "claude", "sonnet", 1, 0, 0, 1_000_000_000_000, 0.0, 0, 1.0),
        ];
        assert_eq!(rows, expected);
        migrate(&mut conn).unwrap();
    }

    /// For one version saved prompts were a table of their own.
    #[test]
    fn saved_prompts_become_routines_without_a_schedule() {
        let mut conn = Connection::open_in_memory().unwrap();
        for (index, sql) in SCHEMA.iter().take(8).enumerate() {
            conn.execute_batch(sql).unwrap();
            conn.execute_batch(&format!("PRAGMA user_version = {}", index + 1)).unwrap();
        }
        conn.execute_batch(
            r#"
            INSERT INTO routines (id, name, prompt, schedule, project_id, created_at, since) VALUES ('rtn_1', 'Nightly', 'Update the dependencies', '0 3 * * *', 'prj_1', 5, 5);
            INSERT INTO prompts (id, name, text, created_at, updated_at) VALUES
                ('pmt_abc', 'review-pr', 'Review the changes.', 10, 20),
                ('pmt_def', 'nightly', 'What ran last night?', 11, 11);
            "#,
        )
        .unwrap();
        migrate(&mut conn).unwrap();
        let routines: Vec<(String, String, String, String, String, bool, i64)> = conn
            .prepare("SELECT id, name, prompt, schedule, project_ids, enabled, since FROM routines ORDER BY created_at")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let row = |id: &str, name: &str, prompt: &str, schedule: &str, projects: &str, since| {
            (id.to_owned(), name.to_owned(), prompt.to_owned(), schedule.to_owned(), projects.to_owned(), true, since)
        };
        assert_eq!(
            routines,
            [
                // The one project a routine had is a list of one now.
                row("rtn_1", "Nightly", "Update the dependencies", "0 3 * * *", r#"["prj_1"]"#, 5),
                row("rtn_abc", "review-pr", "Review the changes.", "", "[]", 10),
                // A routine has that name already: both stay, told apart.
                row("rtn_def", "nightly-prompt", "What ran last night?", "", "[]", 11),
            ]
        );
        assert!(conn.query_row("SELECT count(*) FROM prompts", [], |r| r.get::<_, i64>(0)).is_err(), "the table of their own is gone");
        migrate(&mut conn).unwrap();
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

    /// What SQLite says when the disk is full.
    fn disk_full() -> rusqlite::Error {
        rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL), Some("database or disk is full".into()))
    }

    #[tokio::test]
    async fn a_storage_that_fails_loses_nothing_and_says_so() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let (db, path) = temp_db();
        let mut storage = db.storage();
        assert_eq!(db.failing(), None);
        let full = Arc::new(AtomicBool::new(true));
        let stored = Arc::new(AtomicUsize::new(0));
        // Writes nobody waits for, the first of which meets a full disk.
        for i in 0..3 {
            let (full, stored) = (full.clone(), stored.clone());
            db.write_behind(
                move |c| {
                    if full.load(Ordering::SeqCst) {
                        return Err(disk_full());
                    }
                    c.execute("INSERT INTO audit (ts, actor, action) VALUES (?1, 'test', 'kept')", [i]).map(drop)
                },
                move |result| {
                    assert!(result.is_ok(), "{result:?}");
                    stored.fetch_add(1, Ordering::SeqCst);
                },
            );
        }
        // It is said, with the reason.
        storage.changed().await.unwrap();
        assert_eq!(storage.borrow_and_update().as_deref(), Some("database or disk is full"));
        assert_eq!(stored.load(Ordering::SeqCst), 0, "nothing was reported as stored");
        // Whoever waits is told at once, and nothing of theirs is kept.
        let refused = db.write(|c| c.execute("INSERT INTO audit (ts, actor, action) VALUES (9, 'test', 'awaited')", [])).await;
        assert!(refused.unwrap_err().contains("nothing can be stored"));
        // A mistake is still only that write's own.
        let count = |action: &'static str| db.read(move |c| c.query_row("SELECT count(*) FROM audit WHERE action = ?1", [action], |r| r.get::<_, i64>(0)));
        assert_eq!(count("kept").await.unwrap(), 0);

        // There is room again: what waited is stored, in its order, and it is said.
        full.store(false, Ordering::SeqCst);
        tokio::time::timeout(RETRY * 3, storage.changed()).await.expect("tried again").unwrap();
        assert_eq!(*storage.borrow_and_update(), None);
        db.flush().await;
        assert_eq!(stored.load(Ordering::SeqCst), 3);
        let order: Vec<i64> =
            db.read(|c| c.prepare("SELECT ts FROM audit WHERE action = 'kept' ORDER BY rowid")?.query_map([], |r| r.get(0))?.collect()).await.unwrap();
        assert_eq!(order, [0, 1, 2]);
        assert_eq!(count("awaited").await.unwrap(), 0);
        assert!(db.write(|c| c.execute("INSERT INTO audit (ts, actor, action) VALUES (9, 'test', 'awaited')", [])).await.is_ok());

        // With nothing left to store, it still finds out by itself that there is room again.
        assert!(db.write(|_| Err::<(), _>(disk_full())).await.is_err());
        storage.changed().await.unwrap();
        assert!(storage.borrow_and_update().is_some());
        tokio::time::timeout(RETRY * 3, storage.changed()).await.expect("looked again").unwrap();
        assert_eq!(*storage.borrow_and_update(), None);
        cleanup(&path);
    }

    #[tokio::test]
    async fn a_wrong_statement_is_not_a_failing_storage() {
        let (db, path) = temp_db();
        db.write_behind(|c| c.execute("INSERT INTO no_such_table VALUES (1)", []).map(drop), |result| assert!(result.is_err()));
        db.flush().await;
        assert_eq!(db.failing(), None);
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

    /// What a fork is given of the trace it is forked from (`store::fork_copy`).
    #[test]
    fn a_fork_gets_the_trace_above_the_message_it_is_made_above() {
        use crate::store;
        use serde_json::json;
        use shepherd_protocol::{Event, kind};
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        let event = |seq: u64, kind: &str, data: serde_json::Value| Event { seq, ts: seq as i64 * 10, kind: kind.into(), data };
        let trace = vec![
            event(1, kind::USER, json!({"id": "m1", "text": "paint it red", "source": "user"})),
            event(2, kind::STATE, json!({"state": "running"})),
            event(3, kind::IMAGE, json!({"id": "pic1", "mime": "image/png", "size": 3, "offset": 0, "bytes": 3})),
            event(4, kind::TOOL_START, json!({"id": "c1", "name": "view", "args": {"path": "red.png"}})),
            event(5, kind::TOOL_END, json!({"id": "c1", "ok": true, "output": "", "images": [{"id": "pic1", "mime": "image/png", "size": 3}]})),
            event(6, kind::USAGE, json!({"model": "m", "input": 10, "output": 2})),
            event(7, kind::ASSISTANT, json!({"id": "a1", "text": "Painted red."})),
            event(8, kind::COST, json!({"usd": 0.5})),
            event(9, kind::STATE, json!({"state": "idle"})),
            // Next to the conversation, and not over when the next message came.
            event(10, kind::TOOL_START, json!({"id": "sh_1", "name": "shell", "by": "user", "args": {"command": "sleep 100"}})),
            event(11, kind::TOOL_START, json!({"id": "sh_2", "name": "shell", "by": "user", "args": {"command": "true"}})),
            event(12, kind::TOOL_END, json!({"id": "sh_2", "ok": true, "output": "", "exit_code": 0})),
            event(13, kind::ASIDE, json!({"id": "as_1", "question": "why red?"})),
            event(14, kind::USER, json!({"id": "m2", "text": "now paint it blue", "source": "user"})),
            event(15, kind::IMAGE, json!({"id": "pic2", "mime": "image/png", "size": 4, "offset": 0, "bytes": 4})),
            event(16, kind::ASSISTANT, json!({"id": "a2", "text": "Painted blue."})),
            event(17, kind::USER, json!({"text": "and the door", "source": "user", "mode": "steer"})),
            event(18, kind::USER, json!({"id": "m3", "text": "/compact", "source": "user", "command": true})),
        ];
        store::events_insert(&conn, "ses_a", &trace).unwrap();
        let picture = |id: &str, data: &[u8]| crate::images::Part { id: id.into(), offset: 0, size: data.len() as u64, data: data.to_vec() };
        store::image_parts_insert(&conn, "ses_a", &[picture("pic1", b"red"), picture("pic2", b"blue")]).unwrap();

        let mut told = Vec::new();
        let at = store::fork_copy(&conn, "ses_a", 14, "ses_b", &mut |event| told.push((event.seq, event.kind.clone()))).unwrap();
        assert_eq!(at, Ok("m2".to_owned()));
        let copy = store::events_after(&conn, "ses_b", 0, 100).unwrap();
        // Numbered anew, without what was spent, and with what was still going on ended.
        let kinds: Vec<(u64, &str)> = copy.iter().map(|e| (e.seq, e.kind.as_str())).collect();
        let expected = [
            (1, kind::USER),
            (2, kind::STATE),
            (3, kind::IMAGE),
            (4, kind::TOOL_START),
            (5, kind::TOOL_END),
            (6, kind::ASSISTANT),
            (7, kind::STATE),
            (8, kind::TOOL_START),
            (9, kind::TOOL_START),
            (10, kind::TOOL_END),
            (11, kind::ASIDE),
            (12, kind::TOOL_END),
            (13, kind::ASIDE_DONE),
        ];
        assert_eq!(kinds, expected);
        assert_eq!(told, expected.map(|(seq, kind)| (seq, kind.to_owned())), "the summary is told the same events");
        assert_eq!((copy[11].data["id"].as_str(), copy[11].data["ok"].as_bool()), (Some("sh_1"), Some(false)));
        assert_eq!(copy[12].data["id"], "as_1");
        assert_eq!(copy[0].ts, 10, "when it was said, not when it was copied");
        // The pictures the copy names came along, the later one did not; and it is found by what it says.
        assert_eq!(store::image(&conn, "ses_b", "pic1").unwrap().as_deref(), Some(&b"red"[..]));
        assert_eq!(store::image(&conn, "ses_b", "pic2").unwrap(), None);
        let mut found: Vec<u64> = store::search(&conn, "painted", Some("ses_b"), 10).unwrap().iter().map(|hit| hit.seq).collect();
        found.sort();
        assert_eq!(found, [1, 6], "the message and the reply, under their new numbers");
        // The session it came from is untouched.
        assert_eq!(store::events_after(&conn, "ses_a", 0, 100).unwrap(), trace);

        // Above the first message nothing was said: nothing is copied.
        assert_eq!(store::fork_copy(&conn, "ses_a", 1, "ses_c", &mut |_| panic!("nothing to tell")).unwrap(), Ok("m1".to_owned()));
        assert!(store::events_after(&conn, "ses_c", 0, 100).unwrap().is_empty());
        // Only above a message that began a turn: not one that joined a turn, a command, a reply, or nothing.
        for seq in [17, 18, 16, 99] {
            let refused = store::fork_copy(&conn, "ses_a", seq, "ses_d", &mut |_| {}).unwrap();
            assert!(refused.is_err_and(|why| why.contains("cannot be forked")), "{seq}");
        }
        assert!(store::events_after(&conn, "ses_d", 0, 100).unwrap().is_empty());
    }
}
