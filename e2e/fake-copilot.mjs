#!/usr/bin/env node
// A scripted stand-in for the Copilot CLI's server mode (JSON-RPC over stdio),
// as far as MCP servers and folder trust go. It behaves as the real CLI
// (1.0.117) was seen to: without `enableConfigDiscovery` only the person's own
// servers are there; with it also the built-in one, and the repository's in a
// folder that is trusted. A message is answered with the servers the session
// has. One model offers a long-context tier (shaped as 1.0.119 lists it);
// a session reports the context window of the tier it runs with. Nothing is
// started and no credits are spent.
//
// COPILOT_HOME holds its state: config.json with the trusted folders.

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
const tiers = new Map();
// The windows of `big`: its prompt budgets plus its output budget.
const window = (tier) => (tier === 'long_context' ? 936_000 : 200_000) + 64_000;

const write = (message) => {
  const body = Buffer.from(JSON.stringify({ jsonrpc: '2.0', ...message }));
  process.stdout.write(`Content-Length: ${body.length}\r\n\r\n`);
  process.stdout.write(body);
};
const emit = (sessionId, type, data) => write({ method: 'session.event', params: { sessionId, event: { type, data } } });

function open({ sessionId, workingDirectory, enableConfigDiscovery, contextTier }) {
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

const methods = {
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
      if (!methods[method]) throw new Error(`${method} is not scripted`);
      write({ id, result: methods[method](params) });
    } catch (e) {
      write({ id, error: { code: -32601, message: e.message } });
    }
  }
});
