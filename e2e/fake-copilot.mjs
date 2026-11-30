#!/usr/bin/env node
// A scripted stand-in for the Copilot CLI's server mode (JSON-RPC over stdio),
// as far as MCP servers and folder trust go. It behaves as the real CLI
// (1.0.117) was seen to: without `enableConfigDiscovery` only the person's own
// servers are there; with it also the built-in one, and the repository's in a
// folder that is trusted. A message is answered with the servers the session
// has. Nothing is started and no credits are spent.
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

const write = (message) => {
  const body = Buffer.from(JSON.stringify({ jsonrpc: '2.0', ...message }));
  process.stdout.write(`Content-Length: ${body.length}\r\n\r\n`);
  process.stdout.write(body);
};
const emit = (sessionId, type, data) => write({ method: 'session.event', params: { sessionId, event: { type, data } } });

function open({ sessionId, workingDirectory, enableConfigDiscovery }) {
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
  'models.list': () => ({ models: [{ id: 'auto', name: 'Auto' }] }),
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
  'session.send': ({ sessionId, prompt }) => {
    const servers = sessions.get(sessionId);
    if (!servers) throw new Error('unknown session');
    setTimeout(() => {
      emit(sessionId, 'assistant.turn_start', {});
      emit(sessionId, 'assistant.message', { messageId: `m${Date.now()}`, content: `Copilot heard: ${prompt.split('\n')[0]} (servers: ${servers.join(', ')})` });
      emit(sessionId, 'session.idle', {});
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
