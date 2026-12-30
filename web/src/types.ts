// Shapes shared with the server (see crates/protocol and crates/server/src/store.rs).

export type SessionKind = 'coding' | 'orchestrator';
export type SessionState = 'starting' | 'running' | 'waiting' | 'idle' | 'error' | 'closed';
export type PermissionMode = 'auto' | 'ask';
export type Delivery = 'enqueue' | 'steer';
export type DiffMode = 'worktree' | 'session' | 'branch';

export interface SessionSpec {
  kind: SessionKind;
  backend: string;
  cwd: string;
  model?: string;
  effort?: string;
  /** One of the model's `tiers`; absent = the model's own default. */
  context_tier?: string;
  permission_mode: PermissionMode;
  worktree?: { branch?: string; base?: string };
  title?: string;
}

/** A folder on a worker that coding sessions run in. */
export interface Project {
  id: string;
  name: string;
  worker_id: string;
  /** The folder on the worker, absolute. */
  dir: string;
  created_at: number;
}

/** A prompt you keep; with a schedule it starts sessions in projects by itself. */
export interface Routine {
  id: string;
  name: string;
  prompt: string;
  /** Cron: minute, hour, day of the month, month, day of the week — in the owner's time zone. Empty: it does not run by itself. */
  schedule: string;
  /** A run is a session in each of these. Empty: none, which a routine without a schedule may have. */
  project_ids: string[];
  /** What its runs work with; each '' = your default when it runs. */
  agent: string;
  model: string;
  effort: string;
  context_tier: string;
  /** Each run works in a git worktree of its own. */
  worktree: boolean;
  enabled: boolean;
  created_at: number;
  /** When it last came up, what came of that, and the (last) session it started. */
  last_run_at: number | null;
  last_result: string | null;
  last_session_id: string | null;
  /** `null` when it is switched off, or has no schedule. */
  next_run_at: number | null;
  /** Its name as the word typed after a slash to get its prompt; '' when it has none. */
  slash?: string;
}

/** What came of running a routine: a session in each project it started in, and why it did not in the others. */
export interface RoutineRun {
  sessions: Session[];
  missed: { project_id: string; project: string; reason: string }[];
}

export interface Session {
  id: string;
  worker_id: string;
  /** The project a coding session works in; the id stays when the project is removed. */
  project_id: string | null;
  kind: SessionKind;
  parent_id: string | null;
  title: string;
  spec: SessionSpec;
  state: SessionState;
  state_reason: string | null;
  model: string | null;
  preview: string;
  last_seq: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  reasoning_tokens: number;
  model_calls: number;
  cost: number;
  credits_nano: number;
  /** What the session cost in US dollars, for agents that say (Claude Code). */
  cost_usd: number;
  context_tokens: number;
  context_limit: number;
  created_at: number;
  updated_at: number;
  archived_at: number | null;
  /** The routine that started it; the id stays when the routine is removed. */
  routine_id?: string | null;
  /** How far you have read: the last event there was when you last had it in front of you. */
  read_seq: number;
  /** The last event that is news to you: the end of a turn, a question, a failure. Beyond `read_seq`, the session is unread. */
  news_seq: number;
}

export interface TraceEvent {
  seq: number;
  ts: number;
  kind: string;
  // Event payloads are backend-defined JSON; narrowed where they are used.
  data: Record<string, any>;
}

export interface ModelInfo {
  id: string;
  name: string;
  efforts?: string[];
  context?: number;
  cost?: string;
  /** Context windows to choose from, the model's default first; absent when there is one. */
  tiers?: ContextTier[];
}

/** One context window a model can run with. */
export interface ContextTier {
  /** What the agent calls it: 'default', 'long_context'. */
  id: string;
  /** Its size in tokens, when the agent says. */
  context?: number;
}

export interface BackendInfo {
  name: string;
  ready: boolean;
  /** Can be signed in from the UI. */
  can_login?: boolean;
  /** Its CLI can be updated from the UI. */
  can_update?: boolean;
  /** It is being updated right now. */
  updating?: boolean;
  version?: string;
  detail?: string;
  models: ModelInfo[];
}

export interface Worker {
  id: string;
  name: string;
  kind: 'embedded' | 'remote';
  online: boolean;
  info: {
    hostname: string;
    os: string;
    arch: string;
    version: string;
    user: string;
    home: string;
    /** The folders its projects must be in, when the machine's owner limited it. */
    roots?: string[];
    backends: BackendInfo[];
  };
  created_at: number;
  last_seen_at: number | null;
  joined_with_key?: boolean;
}

export interface VoiceStatus {
  available: boolean;
  state: 'off' | 'loading' | 'ready' | 'failed';
  progress?: string;
  error?: string;
  voices?: string[];
  /** The speech recognition model in use (or chosen), and the ones offered. */
  stt?: string;
  stt_models?: { id: string; name: string; download_mb: number }[];
  /** The speech synthesis model in use (or chosen), and the ones offered. */
  tts?: string;
  tts_models?: { id: string; name: string; download_mb: number }[];
}

export interface DiffFile {
  path: string;
  /** Where a renamed file came from. */
  old_path?: string;
  status: string;
  added: number;
  removed: number;
  /** Not known to git yet. */
  untracked?: boolean;
  /** Binary, or too large: there are no line counts. */
  uncounted?: boolean;
  /** Changes whenever the file does. */
  version: string;
}

/** A working copy of a repository: its main checkout or a linked worktree. */
export interface Worktree {
  /** Its folder on the worker. */
  path: string;
  /** Empty when it is on no branch. */
  branch: string;
  head: string;
  /** The one the session works in. */
  current?: boolean;
}

/** A commit made since the point a diff starts from. */
export interface DiffCommit {
  id: string;
  subject: string;
  author: string;
  time: number;
  /** It came in from elsewhere: it is not part of the session's changes. */
  pulled?: boolean;
  /** Its changes are only what the merge itself changed. */
  merge?: boolean;
}

/** What changed: the files, without their changes (those are `FilePatch`es). */
export interface DiffResult {
  is_git: boolean;
  root: string;
  branch: string;
  head: string;
  base: string;
  /** The commit compared with, for fetching patches. */
  base_id?: string;
  /** The commit this is the change of, when it is of one. */
  commit?: string;
  /** The newest first, and the session's own before those pulled in; absent when there are none. */
  commits?: DiffCommit[];
  /** Of all commits, also when not all are listed. */
  total_commits?: number;
  pulled_commits?: number;
  /** Of all files, also when not all are listed. */
  total_files: number;
  added: number;
  removed: number;
  files: DiffFile[];
  error?: string;
}

/** The changes in one file, or a part of them. */
export interface FilePatch {
  path: string;
  version: string;
  patch: string;
  /** Where the rest starts. */
  next?: number;
  error?: string;
}

export interface DirListing {
  path: string;
  parent?: string;
  is_git: boolean;
  dirs: { name: string; is_git: boolean }[];
}

export interface SearchHit {
  session_id: string;
  seq: number;
  kind: string;
  snippet: string;
  ts: number;
}

/** A slash command of a session's agent. */
export interface AgentCommand {
  name: string;
  description: string;
  hint?: string;
  while_busy: boolean;
}

export interface FsEntry {
  name: string;
  dir: boolean;
  size: number;
  mtime: number;
}

export interface FsListing {
  path: string;
  entries: FsEntry[];
  truncated: boolean;
}

export interface JoinKey {
  id: string;
  name: string;
  created_at: number;
  last_used_at: number | null;
  uses: number;
}

export interface LoginPrompt {
  user_code: string;
  verification_uri: string;
  expires_in: number;
}

export interface UpdateStatus {
  current: string;
  enabled: boolean;
  latest: string | null;
  available: { version: string; notes: string } | null;
  checked_at: number | null;
  error: string | null;
  installing: boolean;
  can_install: boolean;
  command: string;
  changelog: string;
}

/** The model, reasoning effort and context window new conversations start with ('' = the agent's own default). */
export interface Defaults {
  /** The agent new Shepherd conversations and coding sessions run on; '' = the first that is ready. */
  shepherd_agent: string;
  session_agent: string;
  shepherd_model: string;
  shepherd_effort: string;
  shepherd_context_tier: string;
  session_model: string;
  session_effort: string;
  session_context_tier: string;
}

export interface ProxySettings {
  https?: string;
  http?: string;
  no_proxy?: string;
}

/** The settings that live on the server (see crates/server/src/settings.rs). */
export interface ServerSettings extends Defaults {
  shepherd_instructions: string;
  shepherd_context_limit: number;
  shepherd_may_approve: boolean;
  proxy: ProxySettings;
  /** The time zone the schedules of routines are in; '' = not chosen yet (UTC). */
  timezone: string;
}

export interface Skill {
  name: string;
  description: string;
  body: string;
  enabled: boolean;
  /** Ships with the server. */
  builtin: boolean;
  /** A shipped skill whose text was changed. */
  modified: boolean;
}

/** A port of a worker's machine that is `localhost:<local_port>` on another machine. */
export interface Forward {
  id: string;
  /** The worker whose port it is. */
  worker_id: string;
  port: number;
  /** Where it is listened for: another worker, or a computer that runs the forwarding script. */
  to_kind: 'worker' | 'forwarder';
  to_id: string;
  local_port: number;
  created_at: number;
  /** `offline`: the machine that listens is not connected. `error`: it says why it cannot listen. */
  state: 'listening' | 'starting' | 'offline' | 'error';
  error?: string;
}

/** A computer that only forwards ports: it runs the forwarding script instead of a worker. */
export interface Forwarder {
  id: string;
  name: string;
  online: boolean;
  /** Whether the script ever ran with its one-time code (valid until `code_expires_at`). */
  enrolled: boolean;
  code_expires_at: number | null;
  created_at: number;
  last_seen_at: number | null;
}

export interface Forwarding {
  forwards: Forward[];
  forwarders: Forwarder[];
}

/** A secret, without its value (see crates/server/src/vault.rs). */
export interface SecretInfo {
  id: string;
  /** The environment variable it is set as. */
  name: string;
  note: string;
  /** The projects it is shared with, by id. */
  projects: string[];
  updated_at: number;
  last_used_at: number | null;
}

/** The secrets of the projects, and whether they can be read now. */
export interface Vault {
  exists: boolean;
  open: boolean;
  /** When it locks by itself. */
  until: number | null;
  hours: number;
  /** The passkeys that unlock it, by credential id. */
  passkeys: string[];
  secrets: SecretInfo[];
  /** Something had to start without its secrets, because they were locked. */
  wanted: { project_id: string; at: number } | null;
}

export interface Bootstrap {
  vault?: Vault;
  user: { id: string; name: string } | null;
  workers: Worker[];
  projects: Project[];
  forwarding?: Forwarding;
  routines?: Routine[];
  /** The time zone schedules are in. */
  timezone?: string;
  sessions: Session[];
  voice: VoiceStatus;
  version: string;
  public_url: string;
  /** Why the server cannot store anything right now, when it cannot. */
  storage_error?: string | null;
  local_worker: string;
  defaults: Defaults;
}
