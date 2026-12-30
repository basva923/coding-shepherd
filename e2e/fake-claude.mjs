#!/usr/bin/env node
// A scripted stand-in for the Claude Code CLI, for the end-to-end tests: it
// speaks the same stream-JSON protocol (`claude -p --input-format
// stream-json --output-format stream-json`) and the same control requests,
// so the worker's Claude Code backend is tested without an account and
// without spending anything. Shapes follow traffic captured from the real
// CLI. What it does depends on the words of the message, like the scripted
// mock agent:
//
//   permission        asks to run a shell command first (stopped meanwhile, it
//                     withdraws the request; `quietly`: without saying so)
//   question          asks the user a question (AskUserQuestion)
//   slow              works for a while (to steer, queue and stop)
//   deaf              works for ever and does not answer when told to stop
//   show instructions repeats the instructions it was given
//   /context          a slash command with output and no model turn
//   run: <command>    runs it for real, with the environment of this process
//   show version      says which version its process is
//   recall            says what was said to it before, by its transcript
//   (pictures)        a message that comes with pictures is answered with what they are
//   list sessions     (Shepherd) calls the list_sessions tool of the host
//   start: <task>     (Shepherd) starts a session with the scripted mock agent
//
// Conversations are kept as the real CLI keeps them: a transcript per
// conversation under $CLAUDE_CONFIG_DIR/projects/<project>/, in its format,
// and a record of the running process under $CLAUDE_CONFIG_DIR/sessions/.
// So a conversation can be resumed by a new process, and the worker's
// import and sync of transcripts is tested against the same files.
//
// A conversation is forked as the real CLI (2.1.336) was seen to do it:
// a message is filed under the uuid it came with; `--resume <id>
// --fork-session --session-id <new> --resume-session-at <uuid>` is a copy of
// <id> up to that entry, written when the copy gets its first message; and
// the copy goes on counting what the conversation cost where the original
// stood (its last `cost-state`).

import { spawn } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';

const argv = process.argv.slice(2);
const flag = (name) => {
  const at = argv.indexOf(name);
  return at >= 0 ? argv[at + 1] : undefined;
};

const configDir = process.env.CLAUDE_CONFIG_DIR || path.join(process.env.HOME || '/tmp', '.claude');
// The "installed" version. `update` installs the one in `latest`, and fails
// with what is in `update-error`; without either, 9.9.9 is the latest.
const note = (name) => {
  try {
    return fs.readFileSync(path.join(configDir, name), 'utf8').trim();
  } catch {
    return '';
  }
};
const version = note('version') || '9.9.9';
if (argv[0] === '--version') {
  console.log(`${version} (Claude Code)`);
  process.exit(0);
}
if (argv[0] === 'update') {
  console.log(`Current version: ${version}\nChecking for updates to latest version...`);
  setTimeout(() => {
    const latest = note('latest') || version;
    if (note('update-error')) {
      console.error(note('update-error'));
      process.exit(1);
    }
    if (latest === version) console.log(`Claude Code is up to date (${version})`);
    else {
      fs.writeFileSync(path.join(configDir, 'version'), latest);
      console.log(`Successfully updated from ${version} to version ${latest}`);
    }
    process.exit(0);
  }, 2500);
  await new Promise(() => {});
}
if (argv[0] === 'auth') {
  console.log(JSON.stringify({ loggedIn: true, authMethod: 'claude.ai', email: 'tester@example.com', subscriptionType: 'test' }));
  process.exit(0);
}

const projects = path.join(configDir, 'projects');
const resumed = flag('--resume');
// A copy of the conversation that is resumed, under an id of its own.
const copyOf = argv.includes('--fork-session') ? resumed : undefined;
const sessionId = (copyOf ? flag('--session-id') : resumed) || flag('--session-id') || '00000000-0000-4000-8000-000000000000';
const find = (id) => (fs.existsSync(projects) ? fs.readdirSync(projects).map((dir) => path.join(projects, dir, `${id}.jsonl`)).find((file) => fs.existsSync(file)) : undefined);
const transcript = (resumed && !copyOf && find(resumed)) || path.join(projects, process.cwd().replace(/[^a-zA-Z0-9]/g, '-'), `${sessionId}.jsonl`);
const entriesOf = (file) =>
  fs
    .readFileSync(file, 'utf8')
    .split('\n')
    .filter(Boolean)
    .map((line) => JSON.parse(line));
if (copyOf && !find(copyOf)) {
  process.stderr.write(`No conversation found with session ID: ${copyOf}\n`);
  process.exit(1);
}
if (resumed && !copyOf && !fs.existsSync(transcript)) {
  process.stderr.write(`No conversation found with session ID: ${resumed}\n`);
  process.exit(1);
}
let model = flag('--model') || 'fake-sonnet';
let effort = flag('--effort') || '';

const out = (message) => process.stdout.write(`${JSON.stringify(message)}\n`);
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
// The entry the next one follows.
let last = resumed && !copyOf ? (entriesOf(transcript).findLast((entry) => entry.uuid)?.uuid ?? null) : null;
// A copy is written with the first thing there is to remember in it.
let copied = !copyOf;
// What the conversation cost before this process: a copy counts on from there.
let costBefore = 0;
if (copyOf) costBefore = entriesOf(find(copyOf)).findLast((entry) => entry.type === 'cost-state')?.totalCostUSD ?? 0;
const remember = (entry, uuid = crypto.randomUUID()) => {
  if (argv.includes('--no-session-persistence')) return;
  fs.mkdirSync(path.dirname(transcript), { recursive: true });
  if (!copied) {
    copied = true;
    const upto = flag('--resume-session-at');
    const source = entriesOf(find(copyOf)).filter((entry) => entry.uuid);
    const kept = upto ? source.slice(0, source.findIndex((entry) => entry.uuid === upto) + 1) : source;
    fs.writeFileSync(transcript, kept.map((entry) => `${JSON.stringify({ ...entry, sessionId })}\n`).join(''));
    last = kept.at(-1)?.uuid ?? null;
  }
  const line = entry.type === 'cost-state' ? { ...entry, sessionId } : { ...entry, isSidechain: false, cwd: process.cwd(), sessionId, timestamp: new Date().toISOString(), uuid, parentUuid: last };
  if (line.uuid) last = line.uuid;
  fs.appendFileSync(transcript, `${JSON.stringify(line)}\n`);
};
// The process says which conversation it has open, as the real CLI does.
if (argv[0] === '-p') {
  const record = path.join(configDir, 'sessions', `${process.pid}.json`);
  fs.mkdirSync(path.dirname(record), { recursive: true });
  fs.writeFileSync(record, JSON.stringify({ pid: process.pid, sessionId, cwd: process.cwd(), kind: 'sdk-cli' }));
  process.on('exit', () => fs.rmSync(record, { force: true }));
}

let instructions = '';
let hostTools = false;
let turns = 0;
let busy = false;
let interrupted = false;
const queue = [];
const waiting = new Map(); // our request id -> resolve
const approvals = new Set(); // the ids of those that ask for a decision
// A stopped turn withdraws what it asked (`quietly`: without saying so, as
// a CLI that only ends the turn).
let quietly = false;
// A turn that hangs: it never ends, and a stop is not answered.
let deaf = false;
let requestCounter = 0;
let messageCounter = 0;

/** Ask the host something and wait for its answer. */
function ask(request) {
  const id = `cli-${++requestCounter}`;
  out({ type: 'control_request', request_id: id, request });
  return new Promise((resolve) => waiting.set(id, resolve));
}

/** Ask for a decision, which a stopped turn no longer waits for. */
function decide(request) {
  const asked = ask(request);
  approvals.add(`cli-${requestCounter}`);
  return asked;
}

const success = (requestId, response) => out({ type: 'control_response', response: { subtype: 'success', request_id: requestId, response } });

async function mcp(message) {
  const answer = await ask({ subtype: 'mcp_message', server_name: 'shepherd', message: { jsonrpc: '2.0', id: ++requestCounter, ...message } });
  return answer.mcp_response;
}

async function say(text) {
  const id = `msg_fake_${++messageCounter}`;
  out({ type: 'stream_event', api_message_id: id, parent_tool_use_id: null, event: { type: 'message_start', message: { id, model, usage: { input_tokens: 3, cache_read_input_tokens: 12000, cache_creation_input_tokens: 500 } } } });
  for (const word of text.split(/(?<= )/)) {
    out({ type: 'stream_event', api_message_id: id, parent_tool_use_id: null, event: { type: 'content_block_delta', index: 0, delta: { type: 'text_delta', text: word } } });
    await sleep(5);
  }
  out({ type: 'assistant', parent_tool_use_id: null, session_id: sessionId, message: { id, model, role: 'assistant', content: [{ type: 'text', text }] } });
  remember({ type: 'assistant', message: { id, model, role: 'assistant', content: [{ type: 'text', text }], usage: { input_tokens: 3, output_tokens: 20 + text.length } } });
  out({ type: 'stream_event', api_message_id: id, parent_tool_use_id: null, event: { type: 'message_delta', usage: { input_tokens: 3, cache_read_input_tokens: 12000, cache_creation_input_tokens: 500, output_tokens: 20 + text.length, output_tokens_details: { thinking_tokens: 7 } } } });
}

async function tool(name, input, output, ok = true) {
  const id = `toolu_fake_${++messageCounter}`;
  out({ type: 'assistant', parent_tool_use_id: null, session_id: sessionId, message: { id: `msg_fake_${++messageCounter}`, model, role: 'assistant', content: [{ type: 'tool_use', id, name, input }] } });
  const decision = name.startsWith('mcp__shepherd__') ? { behavior: 'allow', updatedInput: input } : await decide({ subtype: 'can_use_tool', tool_name: name, input, tool_use_id: id, description: input.description });
  const allowed = decision.behavior === 'allow';
  out({
    type: 'user',
    session_id: sessionId,
    message: { role: 'user', content: [{ type: 'tool_result', tool_use_id: id, content: allowed ? output : decision.message || 'denied', is_error: !allowed || !ok }] },
  });
  return allowed;
}

async function turn(text, uuid) {
  busy = true;
  interrupted = false;
  turns += 1;
  remember({ type: 'user', message: { role: 'user', content: text } }, uuid);
  const lower = text.toLowerCase();
  quietly = lower.includes('quietly');
  deaf = lower.includes('deaf');
  let failed = '';
  try {
    if (text.startsWith('/context')) {
      out({ type: 'user', session_id: sessionId, message: { role: 'user', content: '<local-command-stdout>Context: 12.5k of 200k tokens</local-command-stdout>' } });
    } else if (hostTools) {
      // Shepherd: the host's tools are an MCP server reached over the control channel.
      if (turns === 1 || !globalThis.listed) {
        await mcp({ method: 'initialize', params: { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'fake-claude' } } });
        const tools = await mcp({ method: 'tools/list' });
        globalThis.listed = tools.result.tools.map((t) => t.name);
      }
      if (lower.includes('show instructions')) {
        await say(`Instructions: ${instructions}`);
      } else if (lower.includes('list sessions') || lower.includes('start:')) {
        // `in <project> start: <task>` starts a session with the scripted mock agent.
        const at = lower.indexOf('start:');
        const project = at >= 0 ? /\bin (\S+)/.exec(text.slice(0, at))?.[1] : undefined;
        const [name, args] = at >= 0 ? ['start_session', { prompt: text.slice(at + 6).trim(), agent: 'mock', ...(project && { project }) }] : ['list_sessions', {}];
        const id = `toolu_fake_${++messageCounter}`;
        out({ type: 'assistant', parent_tool_use_id: null, session_id: sessionId, message: { id: `msg_fake_${++messageCounter}`, model, content: [{ type: 'tool_use', id, name: `mcp__shepherd__${name}`, input: args }] } });
        const result = await mcp({ method: 'tools/call', params: { name, arguments: args } });
        const said = result.result.content.map((c) => c.text).join('\n');
        out({ type: 'user', session_id: sessionId, message: { role: 'user', content: [{ type: 'tool_result', tool_use_id: id, content: [{ type: 'text', text: said }] }] } });
        await say(`Shepherd on Claude: ${said}`);
      } else {
        await say(`Shepherd on Claude heard: ${text} (tools: ${globalThis.listed.length})`);
      }
    } else {
      if (text.startsWith('run: ')) {
        const command = text.slice(5);
        const child = spawn('sh', ['-c', command], { stdio: ['ignore', 'pipe', 'ignore'], detached: true });
        let printed = '';
        child.stdout.on('data', (chunk) => (printed += chunk));
        await new Promise((resolve) => child.on('close', resolve));
        await tool('Bash', { command }, printed);
      }
      if (lower.includes('show instructions')) await say(`Instructions: ${instructions}`);
      if (lower.includes('show version')) await say(`Running ${version}. `);
      if (lower.includes('permission')) await tool('Bash', { command: 'rm -rf build', description: 'Clean the build directory' }, '');
      // Reading an image file: the result is the picture itself.
      if (lower.includes('picture')) {
        const data = 'iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAFElEQVR4nGP8z8Dwn4GBgYGJAQoAHxcCAr7cO2QAAAAASUVORK5CYII=';
        await tool('Read', { file_path: 'logo.png' }, [{ type: 'image', source: { type: 'base64', media_type: 'image/png', data } }]);
      }
      if (lower.includes('question')) {
        const input = { questions: [{ question: 'Which approach do you prefer?', header: 'Approach', options: [{ label: 'Quick fix', description: 'small' }, { label: 'Proper refactor', description: 'big' }], multiSelect: false }] };
        const decision = await tool('AskUserQuestion', input, 'answered');
        const answers = decision ? Object.values(lastAnswers ?? {}) : [];
        await say(`Going with: ${answers[0] ?? 'nothing'}. `);
      }
      if (deaf) await new Promise(() => {});
      if (lower.includes('slow')) {
        for (let step = 1; step <= 30 && !interrupted; step++) {
          out({ type: 'system', subtype: 'thinking_tokens', estimated_tokens: step * 10, session_id: sessionId });
          await sleep(250);
        }
      }
      if (lower.includes('recall')) {
        const earlier = entriesOf(transcript)
          .filter((entry) => entry.type === 'user' && typeof entry.message?.content === 'string')
          .slice(0, -1)
          .map((entry) => `“${entry.message.content}”`);
        await say(earlier.length ? `Before this you said: ${earlier.join(', ')}.` : 'Nothing was said before this.');
      } else if (!interrupted) await say(`Claude heard: ${text}`);
    }
  } catch (error) {
    failed = String(error);
  }
  const cost = costBefore + 0.0123 * turns;
  remember({ type: 'cost-state', totalCostUSD: cost });
  out({
    type: 'result',
    subtype: interrupted ? 'error_during_execution' : failed ? 'error_during_execution' : 'success',
    is_error: interrupted || !!failed,
    result: failed,
    session_id: sessionId,
    total_cost_usd: cost,
    num_turns: 1,
    modelUsage: { [model]: { contextWindow: 200000, costUSD: cost } },
  });
  busy = false;
  const next = queue.shift();
  if (next) void turn(next.text, next.uuid);
}

let lastAnswers = null;

const lines = readline.createInterface({ input: process.stdin });
lines.on('line', (line) => {
  let message;
  try {
    message = JSON.parse(line);
  } catch {
    return;
  }
  if (message.type === 'control_response') {
    const { request_id: id, response } = message.response;
    const resolve = waiting.get(id);
    waiting.delete(id);
    approvals.delete(id);
    if (response?.updatedInput?.answers) lastAnswers = response.updatedInput.answers;
    resolve?.(response ?? {});
    return;
  }
  if (message.type === 'control_request') {
    const { request_id: id, request } = message;
    switch (request.subtype) {
      case 'initialize':
        instructions = request.systemPrompt ? request.systemPrompt.join('\n') : request.appendSystemPrompt || '';
        hostTools = (request.sdkMcpServers || []).includes('shepherd');
        success(id, {
          commands: [
            { name: 'compact', description: 'Clear the conversation history but keep a summary in context', argumentHint: '<optional instructions>' },
            { name: 'context', description: 'Show current context usage', argumentHint: '' },
            { name: 'add-dir', description: 'Add a new working directory', argumentHint: '<path>' },
          ],
          models: [
            { value: 'fake-sonnet', displayName: 'Fake Sonnet', supportedEffortLevels: ['low', 'medium', 'high'] },
            { value: 'fake-haiku', displayName: 'Fake Haiku', supportedEffortLevels: ['low', 'high'] },
          ],
          account: { email: 'tester@example.com', subscriptionType: 'test' },
          claude_code_version: '9.9.9',
        });
        return;
      case 'interrupt':
        if (deaf) return;
        interrupted = true;
        queue.length = 0;
        for (const asked of approvals) {
          if (!quietly) out({ type: 'control_cancel_request', request_id: asked });
          waiting.get(asked)?.({ behavior: 'deny', message: 'interrupted' });
          waiting.delete(asked);
        }
        approvals.clear();
        success(id, {});
        return;
      case 'set_model':
        model = request.model;
        success(id, {});
        return;
      case 'apply_flag_settings':
        effort = request.settings?.effortLevel ?? effort;
        success(id, {});
        return;
      case 'side_question':
        success(id, { response: `Side answer (not remembered): ${request.question}`, synthetic: false });
        return;
      default:
        out({ type: 'control_response', response: { subtype: 'error', request_id: id, error: `unknown request ${request.subtype}` } });
        return;
    }
  }
  if (message.type === 'user') {
    // A message with pictures comes as blocks; what was shown is said in words.
    const content = message.message.content;
    const blocks = Array.isArray(content) ? content : [{ type: 'text', text: typeof content === 'string' ? content : '' }];
    const images = blocks.filter((block) => block.type === 'image').map((block) => `${block.source?.media_type}, ${Buffer.from(block.source?.data ?? '', 'base64').length} bytes`);
    const said = blocks
      .filter((block) => block.type === 'text')
      .map((block) => block.text)
      .join('\n');
    const text = images.length ? `${said} [with ${images.length} image${images.length === 1 ? '' : 's'}: ${images.join('; ')}]`.trim() : said;
    // A message during a turn is folded into it by the real CLI; here it waits.
    if (busy) queue.push({ text, uuid: message.uuid });
    else void turn(text, message.uuid);
  }
});
lines.on('close', () => process.exit(0));
void effort;
