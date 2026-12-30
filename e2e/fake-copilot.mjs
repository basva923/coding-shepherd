#!/usr/bin/env node
// A scripted stand-in for the Copilot CLI's server mode (JSON-RPC over stdio),
// as far as MCP servers and folder trust go. It behaves as the real CLI
// (1.0.117) was seen to: without `enableConfigDiscovery` only the person's own
// servers are there; with it also the built-in one, and the repository's in a
// folder that is trusted. A message is answered with the servers the session
// has. One model offers a long-context tier (shaped as 1.0.119 lists it);
// a session reports the context window of the tier it runs with. `run
// <command>` is a turn that runs a command once that is approved, and that
// can be stopped (as 1.0.121 does it). A command with `stuck` in it is never
// stopped: asked to, the CLI does not answer (about that session; it answers
// everything else). One with `frozen` in it hangs the whole CLI: from then
// on it answers nothing.
// A message with `look up` wants a shell command, as 1.0.121 asks for one:
// a refusal without a reason stops the turn, one with a reason makes it try
// a read-only command instead. `run: <command>` runs it for real, with the
// environment of this process; `show instructions` repeats the instructions it
// was given. Nothing else is started and no credits are spent.
//
// COPILOT_HOME holds its state: config.json with the trusted folders.

import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

if (process.argv.includes('--version')) {
  console.log('GitHub Copilot CLI 1.0.117.');
  process.exit(0);
}

const configFile = path.join(process.env.COPILOT_HOME, 'config.json');
const trusted = () => (fs.existsSync(configFile) ? JSON.parse(fs.readFileSync(configFile, 'utf8')).trustedFolders : []);
const isTrusted = (dir) => trusted().some((root) => dir === root || dir.startsWith(`${root}/`));
const sessions = new Map();
const instructions = new Map();
const tiers = new Map();
// The turn of a session that runs a command: `run <command>`.
const turns = new Map();
// The windows of `big`: its prompt budgets plus its output budget.
const window = (tier) => (tier === 'long_context' ? 936_000 : 200_000) + 64_000;

const write = (message) => {
  const body = Buffer.from(JSON.stringify({ jsonrpc: '2.0', ...message }));
  process.stdout.write(`Content-Length: ${body.length}\r\n\r\n`);
  process.stdout.write(body);
};
const emit = (sessionId, type, data) => write({ method: 'session.event', params: { sessionId, event: { type, data } } });
// Permission requests waiting for an answer: request id -> what follows it.
const pending = new Map();
let forks = 0;
let lookups = 0;

// Ask to run a command; `then` gets the decision.
function askToRun(sessionId, command, commands, then) {
  const [requestId, toolCallId] = [`lookup-perm${++lookups}`, `lookup${lookups}`];
  emit(sessionId, 'assistant.message', { messageId: `lookup-ask${lookups}`, content: '', toolRequests: [{ toolCallId, name: 'bash' }] });
  emit(sessionId, 'tool.execution_start', { toolCallId, toolName: 'bash', arguments: { command } });
  pending.set(requestId, (result) => {
    emit(sessionId, 'permission.completed', { requestId, toolCallId, result });
    then(result);
  });
  const permissionRequest = { kind: 'shell', toolCallId, fullCommandText: command, readOnly: true, hasWriteFileRedirection: false, possibleUrls: [], commands };
  emit(sessionId, 'permission.requested', { requestId, permissionRequest });
}

// A turn that looks something up with git: first in a way that is not
// read-only as a whole, then, when told why that was refused, in one that is.
function lookUp(sessionId, answer) {
  const refused = (result) => {
    if (result.kind !== 'reject' || result.feedback) return false;
    // Refused without a reason: the CLI takes it as the user stopping the turn.
    emit(sessionId, 'abort', { reason: 'user_initiated' });
    emit(sessionId, 'session.idle', { aborted: true });
    return true;
  };
  askToRun(sessionId, 'git rev-list --count HEAD && git log --format=%s', [{ identifier: 'git rev-list', readOnly: false }, { identifier: 'git log', readOnly: true }], (first) => {
    if (refused(first)) return;
    const retried = first.kind === 'reject';
    const run = () => askToRun(sessionId, 'git log --format=%s', [{ identifier: 'git log', readOnly: true }], (second) => {
      if (refused(second)) return;
      const how = second.kind === 'approve-once' ? `looked up with git log${retried ? ' after a refusal' : ''}` : 'not looked up';
      answer(`There are 3 commits (${how}).`);
    });
    retried ? run() : answer('There are 3 commits (looked up at once).');
  });
}

// Not answered: the caller waits until it gives up.
const NO_ANSWER = Symbol('no answer');
let frozen = false;

function open({ sessionId, workingDirectory, enableConfigDiscovery, contextTier, systemMessage }) {
  instructions.set(sessionId, systemMessage?.content ?? '');
  // Whatever turn it had here is over.
  clearTimeout(turns.get(sessionId)?.timer);
  turns.delete(sessionId);
  tiers.set(sessionId, contextTier ?? 'default');
  const servers = ['mine'];
  if (enableConfigDiscovery) servers.push('github-mcp-server');
  const file = path.join(workingDirectory, '.mcp.json');
  if (enableConfigDiscovery && fs.existsSync(file) && isTrusted(workingDirectory)) servers.push(...Object.keys(JSON.parse(fs.readFileSync(file, 'utf8')).mcpServers));
  sessions.set(sessionId, servers);
  for (const serverName of servers) {
    const status = serverName.startsWith('broken') ? { status: 'failed', error: 'spawn nowhere ENOENT' } : { status: 'connected' };
    emit(sessionId, 'session.mcp_server_status_changed', { serverName, ...status });
  }
  return { sessionId };
}

let asked = 0;
/**
 * A turn that runs a command, as the real CLI (1.0.121) was seen to: the
 * tool call starts, then permission is asked for it. Approved, `sleep <n>`
 * runs n seconds and anything else a moment. A command with `by the rules`
 * in it the CLI refuses by itself, without waiting for anybody.
 */
function run(sessionId, command) {
  const turn = { requestId: `perm-${++asked}`, toolCallId: `call-${asked}`, command, settled: false, timer: undefined };
  turns.set(sessionId, turn);
  emit(sessionId, 'tool.execution_start', { toolCallId: turn.toolCallId, toolName: 'bash', toolTitle: 'Running command', arguments: { command } });
  const permissionRequest = { kind: 'shell', toolCallId: turn.toolCallId, fullCommandText: command, intention: 'Run a command' };
  emit(sessionId, 'permission.requested', { requestId: turn.requestId, permissionRequest });
  if (command.includes('by the rules')) turn.timer = setTimeout(() => settle(sessionId, turn, 'denied-by-rules'), 300);
  if (command.includes('frozen')) frozen = true;
}

/** The request of a turn is decided: the command runs, or it does not. */
function settle(sessionId, turn, outcome) {
  turn.settled = true;
  emit(sessionId, 'permission.completed', { requestId: turn.requestId, toolCallId: turn.toolCallId, result: { kind: outcome } });
  const allowed = outcome === 'approved';
  const seconds = Number(/sleep (\d+)/.exec(turn.command)?.[1] ?? 0.2);
  turn.timer = setTimeout(
    () => {
      turns.delete(sessionId);
      emit(sessionId, 'tool.execution_complete', { toolCallId: turn.toolCallId, success: allowed, result: { content: allowed ? 'done' : 'not allowed' } });
      emit(sessionId, 'assistant.message', { messageId: `m${Date.now()}`, content: `Copilot ${allowed ? 'ran' : 'was not allowed to run'}: ${turn.command}` });
      emit(sessionId, 'session.idle', {});
    },
    allowed ? seconds * 1000 : 1500,
  );
}

const methods = {
  'session.permissions.handlePendingPermissionRequest': ({ sessionId, requestId, result }) => {
    // A request of a turn that looks something up (`look up`).
    const then = pending.get(requestId);
    if (then) {
      pending.delete(requestId);
      setTimeout(() => then(result), 10);
      return { success: true };
    }
    const turn = turns.get(sessionId);
    // Settled already, or of a turn that is over: nothing is applied.
    if (!turn || turn.requestId !== requestId || turn.settled) return { success: false };
    clearTimeout(turn.timer);
    settle(sessionId, turn, result.kind === 'approve-once' ? 'approved' : 'denied-interactively-by-user');
    return { success: true };
  },
  // Stopping a turn ends it at once, with the command it runs. A request
  // nobody decided is reported as cancelled: after the session is idle, or
  // before (both were seen; a command with `early` in it gets the latter).
  'session.abort': ({ sessionId }) => {
    const turn = turns.get(sessionId);
    if (!turn) return { success: true };
    if (turn.command.includes('unstoppable')) return { success: false, error: 'the command does not let go' };
    if (turn.command.includes('stuck')) return NO_ANSWER;
    clearTimeout(turn.timer);
    turns.delete(sessionId);
    const cancelled = () => turn.settled || emit(sessionId, 'permission.completed', { requestId: turn.requestId, toolCallId: turn.toolCallId, result: { kind: 'cancelled', reason: 'Session aborted' } });
    const early = turn.command.includes('early');
    if (early) cancelled();
    emit(sessionId, 'abort', { reason: 'user_initiated' });
    emit(sessionId, 'session.idle', { aborted: true });
    if (!early) cancelled();
    return { success: true };
  },
  'status.get': () => ({ version: '1.0.117', protocolVersion: 4 }),
  'auth.getStatus': () => ({ isAuthenticated: true, login: 'tester' }),
  'models.list': () => ({
    models: [
      { id: 'auto', name: 'Auto' },
      {
        id: 'big',
        name: 'Big',
        capabilities: { limits: { max_context_window_tokens: 264_000, max_output_tokens: 64_000 } },
        billing: { multiplier: 3, tokenPrices: { maxPromptTokens: 200_000, longContext: { maxPromptTokens: 936_000 } } },
      },
    ],
  }),
  'session.model.switchTo': ({ sessionId, modelId, contextTier }) => {
    // Left out, the tier goes back to the model's default.
    tiers.set(sessionId, contextTier ?? 'default');
    emit(sessionId, 'session.model_change', { newModel: modelId });
    return {};
  },
  'session.create': open,
  'session.resume': open,
  'session.destroy': ({ sessionId }) => ({ success: sessions.delete(sessionId) }),
  'session.detach': () => ({}),
  'session.delete': () => ({}),
  'sessions.fork': ({ sessionId }) => {
    if (!sessions.has(sessionId)) throw new Error('unknown session');
    return { sessionId: `${sessionId}-fork${++forks}` };
  },
  'session.commands.list': () => ({ commands: [] }),
  'session.permissions.folderTrust.isTrusted': (params) => ({ trusted: isTrusted(params.path) }),
  'session.permissions.folderTrust.addTrusted': (params) => {
    fs.mkdirSync(path.dirname(configFile), { recursive: true });
    fs.writeFileSync(configFile, JSON.stringify({ trustedFolders: [...trusted(), params.path] }));
    return { success: true };
  },
  'session.send': ({ sessionId, prompt, attachments = [] }) => {
    const servers = sessions.get(sessionId);
    if (!servers) throw new Error('unknown session');
    // Pictures pasted into a message arrive as blobs; what came is said in words.
    const blobs = attachments.filter((a) => a.type === 'blob').map((a) => `${a.displayName}: ${a.mimeType}, ${Buffer.from(a.data ?? '', 'base64').length} bytes`);
    const seen = blobs.length ? ` [with ${blobs.length} attachment${blobs.length === 1 ? '' : 's'}: ${blobs.join('; ')}]` : '';
    const reply = () => {
      emit(sessionId, 'session.usage_info', { currentTokens: 5000, tokenLimit: window(tiers.get(sessionId)) });
      emit(sessionId, 'assistant.message', { messageId: `m${Date.now()}`, content: `Copilot heard: ${prompt.split('\n')[0]}${seen} (servers: ${servers.join(', ')})` });
      emit(sessionId, 'session.idle', {});
    };
    setTimeout(() => {
      emit(sessionId, 'assistant.turn_start', {});
      const command = /^run (.+)/.exec(prompt.split('\n')[0]);
      if (command) return run(sessionId, command[1]);
      const real = /^run: (.+)/.exec(prompt);
      if (real) {
        const toolCallId = `real${Date.now()}`;
        emit(sessionId, 'assistant.message', { messageId: `ask-${toolCallId}`, content: '', toolRequests: [{ toolCallId, name: 'bash' }] });
        emit(sessionId, 'tool.execution_start', { toolCallId, toolName: 'bash', arguments: { command: real[1] } });
        const child = spawn('sh', ['-c', real[1]], { stdio: ['ignore', 'pipe', 'ignore'], detached: true });
        let printed = '';
        child.stdout.on('data', (chunk) => (printed += chunk));
        child.on('close', (code) => {
          emit(sessionId, 'tool.execution_complete', { toolCallId, success: code === 0, result: { content: printed } });
          reply();
        });
        return;
      }
      if (prompt === 'show instructions') {
        emit(sessionId, 'assistant.message', { messageId: `m${Date.now()}`, content: `Instructions: ${instructions.get(sessionId)}` });
        return emit(sessionId, 'session.idle', {});
      }
      if (prompt.includes('look up')) {
        return lookUp(sessionId, (content) => {
          emit(sessionId, 'assistant.message', { messageId: `m${Date.now()}`, content });
          emit(sessionId, 'session.idle', {});
        });
      }
      if (!prompt.includes('think')) return reply();
      // Thoughts between tool calls, as the CLI sends them: streamed under
      // the thought's own id, then whole with the message that asks for the
      // tool, then once more as an event of their own.
      ['list', 'read'].forEach((step, index) => {
        const [reasoningId, messageId, toolCallId] = [`r${index}`, `think${index}`, `call${index}`];
        const thought = `I should ${step} the files first.`;
        for (const word of thought.split(/(?<= )/)) emit(sessionId, 'assistant.reasoning_delta', { reasoningId, deltaContent: word });
        emit(sessionId, 'assistant.message', { messageId, content: '', reasoningText: thought, toolRequests: [{ toolCallId, name: 'bash' }] });
        emit(sessionId, 'assistant.reasoning', { reasoningId, content: thought });
        emit(sessionId, 'tool.execution_start', { toolCallId, toolName: 'bash', arguments: { command: `${step} files` } });
        emit(sessionId, 'tool.execution_complete', { toolCallId, success: true, result: { content: 'ok' } });
      });
      // The turn stays open for a while: what is on screen meanwhile is the test.
      setTimeout(reply, 4000);
    }, 50);
    return { messageId: 'm' };
  },
};

let buffer = Buffer.alloc(0);
process.stdin.on('end', () => process.exit(0));
process.stdin.on('data', (data) => {
  buffer = Buffer.concat([buffer, data]);
  for (;;) {
    const end = buffer.indexOf('\r\n\r\n');
    if (end < 0) return;
    const length = Number(/Content-Length: (\d+)/i.exec(buffer.subarray(0, end).toString())[1]);
    if (buffer.length < end + 4 + length) return;
    const { id, method, params } = JSON.parse(buffer.subarray(end + 4, end + 4 + length).toString());
    buffer = buffer.subarray(end + 4 + length);
    if (id === undefined || !method) continue;
    try {
      if (frozen) continue;
      if (!methods[method]) throw new Error(`${method} is not scripted`);
      const result = methods[method](params);
      if (result !== NO_ANSWER) write({ id, result });
    } catch (e) {
      write({ id, error: { code: -32601, message: e.message } });
    }
  }
});
