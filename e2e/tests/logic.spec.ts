// The parts of the web UI that only compute — what a slash or an
// exclamation mark at the start of a message means, what a saved prompt
// becomes, how what was spent is put into days, weeks and bars, which
// sessions need you and in what order, which rows a trace has, where the
// lines of a file begin for the highlighter, what the keys of the editor do
// to its lines, what a terminal shows of what is printed — on their
// own: no browser, no server. What the pages do with them is in the specs
// of the features (prompts, shell, spending).
import { expect, test } from '@playwright/test';
import { boardOrder, groups, isNew, needs, nextInQueue, openPermissions, openQuestion, ordered, queue, tabTitle, unread } from '../../web/src/attention';
import type { Session, TraceEvent } from '../../web/src/types';
import { expandPrompt, fillPrompt, kept, summary, takesInput } from '../../web/src/prompts';
import { matching, parseCommand, parseShell, type MenuEntry } from '../../web/src/slash';
import { highlightLine, lineStarts, type Starts } from '../../web/src/highlight';
import { applyLive, buildItems, dropBefore, emptyTrace, gapAfter, keepLatest, mergeEvents, previewsOf } from '../../web/src/trace';
import { indent, indentOf, outdent, toggleComment, type Edit } from '../../web/src/edits';
import { findAll, firstFrom, markTokens, replaceAll } from '../../web/src/find';
import { copyName, movedPath, parentOf, tidyPath, within } from '../../web/src/paths';
import { BOLD, keyInput, MAX_HISTORY, pasteInput, RGB, Screen } from '../../web/src/screen';
import { addDays, ALL, bars, compactCount, dayLabel, formatAmount, measure, metricsWith, niceScale, OTHER, rankSeries, totals, weekStart, type Amount, type SpendReport, type SpendRow } from '../../web/src/spend';

test.describe('what is typed in a message box', () => {
  test('a slash and a word is a command; anything else is a message', () => {
    expect(parseCommand('/model mock-2')).toEqual({ name: 'model', input: 'mock-2' });
    expect(parseCommand('  /Review-PR the cart\nand the tests ')).toEqual({ name: 'review-pr', input: 'the cart\nand the tests' });
    expect(parseCommand('/help')).toEqual({ name: 'help', input: '' });
    for (const message of ['/etc/hosts looks wrong', 'see /help', '/', '/ help', '/9lives', '//comment']) expect(parseCommand(message), message).toBeNull();
  });

  test('the menu offers what starts with what was typed, then what holds it', () => {
    const entry = (name: string): MenuEntry => ({ name, description: '', source: 'app', whileBusy: true });
    const entries = ['rename', 'trace', 'review', 'prompts', 'archive'].map(entry);
    expect(matching(entries, '/re').map((e) => e.name)).toEqual(['rename', 'review']);
    expect(matching(entries, '/RE').map((e) => e.name)).toEqual(['rename', 'review']);
    expect(matching(entries, '/r').map((e) => e.name)).toEqual(['rename', 'review', 'trace', 'prompts', 'archive']);
    expect(matching(entries, '/').length).toBe(5);
    expect(matching(entries, '/zz')).toEqual([]);
  });

  test('an exclamation mark starts a command for the folder, not every sentence', () => {
    expect(parseShell('!ls -la')).toBe('ls -la');
    expect(parseShell('  ! git status  ')).toBe('git status');
    expect(parseShell('!for f in *; do\n  echo $f\ndone')).toBe('for f in *; do\n  echo $f\ndone');
    for (const message of ['!', '!  ', '!! that broke it', '!= is not equal', 'run !ls', 'wow!', '']) expect(parseShell(message), message).toBeNull();
  });
});

test.describe('the prompt of a routine, used by hand', () => {
  const review = { name: 'review', text: 'Review the changes.\nBe brief.' };
  const explain = { name: 'explain', text: 'Explain $ARGUMENTS to someone new.\n\nKeep $ARGUMENTS in its context.' };

  test('what is typed after the name goes where the prompt says, or after it', () => {
    expect(fillPrompt(review)).toBe(review.text);
    expect(fillPrompt(review, '  the cart ')).toBe('Review the changes.\nBe brief.\n\nthe cart');
    expect(takesInput(explain) && !takesInput(review)).toBe(true);
    expect(fillPrompt(explain, 'the cart')).toBe('Explain the cart to someone new.\n\nKeep the cart in its context.');
    expect(fillPrompt({ text: '$ARGUMENTS' }, '')).toBe('');
  });

  test('a slash and the name of a prompt stands for its text', () => {
    const prompts = [review, explain];
    expect(expandPrompt('/review', prompts)).toBe(review.text);
    expect(expandPrompt('/explain the cart', prompts)).toBe('Explain the cart to someone new.\n\nKeep the cart in its context.');
    expect(expandPrompt('/Review now', prompts)).toBe(`${review.text}\n\nnow`);
    for (const other of ['/model x', 'review', '/revie', '/review-pr']) expect(expandPrompt(other, prompts), other).toBeNull();
  });

  test('every routine with a name that can be typed is a prompt of the message box', () => {
    // The server says what is typed after the slash; a routine without such a word is not offered.
    const routines = [
      { slash: 'review-pr', prompt: 'Review the changes.', schedule: '' },
      { slash: 'nightly', prompt: 'Update the dependencies.', schedule: '0 3 * * *' },
      { slash: '', prompt: 'No word for this one.', schedule: '' },
      { prompt: 'From a server that says nothing of it.', schedule: '' },
    ];
    expect(kept(routines)).toEqual([
      { name: 'nightly', text: 'Update the dependencies.' },
      { name: 'review-pr', text: 'Review the changes.' },
    ]);
    expect(expandPrompt('/nightly and say what changed', kept(routines))).toBe('Update the dependencies.\n\nand say what changed');
    expect(kept([])).toEqual([]);
  });

  test('a prompt is shown by its first words', () => {
    expect(summary('\n  Review the changes.\nBe brief.')).toBe('Review the changes.');
    const long = summary('word '.repeat(60));
    expect(long.length).toBeLessThanOrEqual(90);
    expect(long.endsWith('…')).toBe(true);
    expect(summary('')).toBe('');
  });
});

test.describe('spending', () => {
  const nothing: Amount = { calls: 0, input: 0, output: 0, cache_read: 0, cache_write: 0, reasoning: 0, premium: 0, credits_nano: 0, usd: 0 };
  const row = (day: string | undefined, project: string, model: string, amount: Partial<Amount>): SpendRow => ({ ...nothing, ...amount, day, project_id: project, backend: 'claude', model });
  // Wednesday the second of December 2026; the report covers the 28 days before it.
  const today = '2026-12-02';
  const days = Array.from({ length: 28 }, (_, i) => addDays(today, i - 27));
  const rows = [
    row('2026-12-02', 'shop', 'sonnet', { usd: 1.5, input: 1000, output: 200, calls: 3 }),
    row('2026-12-02', 'blog', 'haiku', { usd: 0.25, input: 100, output: 50, calls: 1 }),
    row('2026-12-01', 'shop', 'haiku', { usd: 0.5, input: 300, output: 10, calls: 1 }),
    row('2026-11-30', 'shop', 'sonnet', { usd: 2, input: 2000, output: 400, calls: 4 }),
    row('2026-11-29', 'blog', 'haiku', { usd: 4, input: 700, output: 70, calls: 2 }),
    row('2026-11-10', '', 'opus', { usd: 8, input: 90, output: 9, calls: 1 }),
    row('2026-12-01', 'docs', 'haiku', { premium: 2, credits_nano: 1_500_000_000, input: 10, output: 1, calls: 1 }),
  ];
  // What the server adds up over all time holds more than the days it sends.
  const total = [
    row(undefined, 'shop', 'sonnet', { usd: 103.5, input: 300_000, output: 60_000, calls: 70 }),
    row(undefined, 'shop', 'haiku', { usd: 0.5, input: 300, output: 10, calls: 1 }),
    row(undefined, 'blog', 'haiku', { usd: 4.25, input: 800, output: 120, calls: 3 }),
    row(undefined, '', 'opus', { usd: 8, input: 90, output: 9, calls: 1 }),
    row(undefined, 'docs', 'haiku', { premium: 2, credits_nano: 1_500_000_000, input: 10, output: 1, calls: 1 }),
  ];
  const report: SpendReport = { timezone: 'Europe/Brussels', days, rows, total };

  test('days and weeks', () => {
    expect(weekStart('2026-12-02')).toBe('2026-11-30');
    expect(weekStart('2026-11-30')).toBe('2026-11-30');
    expect(weekStart('2026-12-06')).toBe('2026-11-30');
    expect(weekStart('2027-01-01')).toBe('2026-12-28');
    expect(addDays('2026-12-31', 1)).toBe('2027-01-01');
    expect(addDays('2024-03-01', -1)).toBe('2024-02-29');
    expect(dayLabel('2026-12-02')).toBe('Dec 2');
    expect(dayLabel('2025-12-31', '2026')).toBe('Dec 31, 2025');
  });

  test('units are measured apart, and only those something was spent in are offered', () => {
    expect(measure(rows[0]!, 'usd')).toBe(1.5);
    expect(measure(rows[0]!, 'tokens')).toBe(1200);
    expect(measure(rows[6]!, 'credits')).toBe(1.5);
    expect(measure(rows[6]!, 'premium')).toBe(2);
    expect(metricsWith(report)).toEqual(['usd', 'premium', 'credits', 'tokens']);
    expect(metricsWith({ ...report, total: total.slice(0, 2) })).toEqual(['usd', 'tokens']);
    expect(metricsWith({ ...report, rows: [], total: [] })).toEqual([]);
  });

  test('a bar per day: the last days, oldest first, split by project', () => {
    const list = bars(report, 'usd', 'project', 'day', 7);
    expect(list.map((bar) => bar.start)).toEqual(['2026-11-26', '2026-11-27', '2026-11-28', '2026-11-29', '2026-11-30', '2026-12-01', '2026-12-02']);
    expect(list.every((bar) => bar.start === bar.end)).toBe(true);
    expect(list.map((bar) => bar.total)).toEqual([0, 0, 0, 4, 2, 0.5, 1.75]);
    expect(Object.fromEntries(list[6]!.values)).toEqual({ shop: 1.5, blog: 0.25 });
    // What was spent in another unit is no part of these bars.
    expect(bars(report, 'premium', 'project', 'day', 3).map((bar) => bar.total)).toEqual([0, 2, 0]);
    // More bars than there are days: as many as there are.
    expect(bars(report, 'usd', 'project', 'day', 500)).toHaveLength(28);
    expect(bars({ ...report, days: [] }, 'usd', 'project', 'day', 7)).toEqual([]);
  });

  test('a bar per week: from Monday, the last one so far, none for half a first week', () => {
    const list = bars(report, 'usd', 'project', 'week', 14);
    // The report starts on Thursday the fifth of November: that week is not whole.
    expect(list.map((bar) => `${bar.start}..${bar.end}`)).toEqual(['2026-11-09..2026-11-15', '2026-11-16..2026-11-22', '2026-11-23..2026-11-29', '2026-11-30..2026-12-02']);
    expect(list.map((bar) => bar.total)).toEqual([8, 0, 4, 4.25]);
    expect(Object.fromEntries(list[3]!.values)).toEqual({ shop: 4, blog: 0.25 });
    expect(Object.fromEntries(list[0]!.values)).toEqual({ '': 8 });
  });

  test('a series keeps its place whatever is shown; beyond a few they are "other"', () => {
    // By what each ever used, in tokens: every agent counts those.
    expect([...rankSeries(report, 'project')]).toEqual([['shop', 0], ['blog', 1], ['', 2], ['docs', 3]]);
    const two = rankSeries(report, 'project', 2);
    expect([...two.keys()]).toEqual(['shop', 'blog']);
    const list = bars(report, 'usd', 'project', 'week', 14, two);
    expect(Object.fromEntries(list[0]!.values)).toEqual({ [OTHER]: 8 });
    // Split by model: the same model of another agent is another series.
    const models = rankSeries({ ...report, total: [...total, { ...total[1]!, backend: 'copilot' }] }, 'model');
    expect(models.size).toBe(4);
    expect(Object.fromEntries(bars(report, 'usd', 'model', 'day', 1)[0]!.values)).toEqual({ 'claude\u0001sonnet': 1.5, 'claude\u0001haiku': 0.25 });
  });

  test('totals: today, this week, the last thirty days and ever', () => {
    const sums = totals(report, 'usd', 'project');
    expect(sums.get('shop')).toEqual({ today: 1.5, week: 4, month: 4, ever: 104 });
    expect(sums.get('blog')).toEqual({ today: 0.25, week: 0.25, month: 4.25, ever: 4.25 });
    expect(sums.get('')).toEqual({ today: 0, week: 0, month: 8, ever: 8 });
    expect(sums.get(ALL)).toEqual({ today: 1.75, week: 4.25, month: 16.25, ever: 116.25 });
    expect(totals(report, 'premium', 'project').get(ALL)).toEqual({ today: 0, week: 2, month: 2, ever: 2 });
    expect(totals(report, 'tokens', 'model').get('claude\u0001sonnet')).toEqual({ today: 1200, week: 3600, month: 3600, ever: 360_000 });
  });

  test('amounts are written as they are read', () => {
    expect(formatAmount(12.4, 'usd')).toBe('$12.40');
    expect(formatAmount(0.004, 'usd')).toBe('< $0.01');
    expect(formatAmount(0, 'usd')).toBe('$0.00');
    expect(formatAmount(12345.6, 'usd')).toBe('$12,346');
    expect(formatAmount(1, 'premium')).toBe('1 request');
    expect(formatAmount(37, 'premium')).toBe('37 requests');
    expect(formatAmount(2.5, 'premium', false)).toBe('2.5');
    expect(formatAmount(1.5, 'credits')).toBe('1.50 credits');
    expect(formatAmount(2_345_678, 'tokens')).toBe('2.35M tokens');
    expect(['0', '950', '1234', '34567', '999999', '12345678', '2500000000'].map((n) => compactCount(Number(n)))).toEqual(['0', '950', '1.2k', '35k', '1.00M', '12.3M', '2.5B']);
  });

  test('a scale ends on a round number just above the largest value', () => {
    expect(niceScale(0.75)).toEqual({ top: 0.8, ticks: [0, 0.2, 0.4, 0.6, 0.8] });
    expect(niceScale(1.75)).toEqual({ top: 2, ticks: [0, 0.5, 1, 1.5, 2] });
    expect(niceScale(37)).toEqual({ top: 40, ticks: [0, 10, 20, 30, 40] });
    expect(niceScale(100)).toEqual({ top: 100, ticks: [0, 25, 50, 75, 100] });
    expect(niceScale(2_345_678)).toEqual({ top: 3_000_000, ticks: [0, 1_000_000, 2_000_000, 3_000_000] });
    expect(niceScale(0)).toEqual({ top: 1, ticks: [0, 1] });
    for (const max of [0.003, 0.07, 1, 9.99, 1234, 5e9]) {
      const { top, ticks } = niceScale(max);
      expect(top, String(max)).toBeGreaterThanOrEqual(max);
      expect(ticks.length, String(max)).toBeGreaterThanOrEqual(3);
      expect(ticks.length, String(max)).toBeLessThanOrEqual(7);
    }
  });
});

test.describe('what needs you', () => {
  let made = 0;
  /** A session as the lists have it; each one made later than the one before. */
  const session = (title: string, change: Partial<Session> = {}): Session =>
    ({ id: `ses_${title}`, title, kind: 'coding', state: 'idle', state_reason: null, project_id: 'prj_a', archived_at: null, read_seq: 0, news_seq: 0, updated_at: ++made, ...change }) as Session;
  const titles = (list: Session[]) => list.map((s) => s.title);

  test('a session needs you when it waits, when it failed, and when it ended unread', () => {
    expect(needs(session('question', { state: 'waiting', state_reason: 'question' }))).toBe('answer');
    expect(needs(session('approval', { state: 'waiting', state_reason: 'permission' }))).toBe('approval');
    expect(needs(session('failed', { state: 'error' }))).toBe('look');
    expect(needs(session('ended', { news_seq: 9, read_seq: 4 }))).toBe('read');
    expect(needs(session('read', { news_seq: 9, read_seq: 9 }))).toBeNull();
    expect(needs(session('never said anything'))).toBeNull();
    // At work it needs nobody, also with something unread in it; put away, neither.
    const working = session('working', { state: 'running', news_seq: 9, read_seq: 4 });
    expect(needs(working)).toBeNull();
    expect(unread(working)).toBe(true);
    expect(needs(session('archived', { state: 'error', archived_at: 1 }))).toBeNull();
    // New: unread and never opened. A session of an older server has no marks at all.
    expect(isNew(session('new', { news_seq: 3 }))).toBe(true);
    expect(isNew(session('opened', { news_seq: 9, read_seq: 3 }))).toBe(false);
    expect(unread({ ...session('old'), read_seq: undefined, news_seq: undefined } as unknown as Session)).toBe(false);
  });

  test('one list, in the order to take it', () => {
    const all = [
      session('read long ago', { news_seq: 2, read_seq: 2 }),
      session('finished first', { news_seq: 5 }),
      session('failed', { state: 'error' }),
      session('asks', { state: 'waiting', state_reason: 'question' }),
      session('busy', { state: 'running' }),
      session('finished last', { news_seq: 5, read_seq: 1 }),
      session('wants approval', { state: 'waiting', state_reason: 'permission' }),
      session('elsewhere', { state: 'waiting', project_id: 'prj_b' }),
      session('put away', { state: 'error', archived_at: 1 }),
      session('Shepherd', { kind: 'orchestrator', project_id: null }),
    ];
    const shown = groups(all, 'prj_a');
    // Who waits for you, then what failed, then what there is to read; each latest first.
    expect(titles(shown.attention)).toEqual(['wants approval', 'asks', 'failed', 'finished last', 'finished first']);
    expect(titles(shown.working)).toEqual(['busy']);
    expect(titles(shown.done)).toEqual(['read long ago']);
    expect(titles(shown.archived)).toEqual(['put away']);
    expect(shown.shepherd?.title).toBe('Shepherd');
    // Every project: the one that waits elsewhere is there too.
    expect(titles(groups(all).attention)).toContain('elsewhere');
    expect(titles(ordered(all, 'prj_a'))).toEqual(['Shepherd', 'wants approval', 'asks', 'failed', 'finished last', 'finished first', 'busy', 'read long ago']);
    // The board is for watching: what is at work comes before what there is to read.
    expect(titles(boardOrder(all, 'prj_a'))).toEqual(['wants approval', 'asks', 'failed', 'busy', 'finished last', 'finished first', 'read long ago']);
    // Shepherd is in the queue when it has something for you, after the sessions that wait.
    expect(titles(queue(all, 'prj_a'))).not.toContain('Shepherd');
    const told = all.map((s) => (s.kind === 'orchestrator' ? { ...s, news_seq: 4 } : s));
    expect(titles(queue(told, 'prj_a')).at(-1)).toBe('Shepherd');
  });

  test('"next" walks the queue and comes round', () => {
    const all = [session('c', { news_seq: 1 }), session('b', { news_seq: 1 }), session('a', { news_seq: 1 }), session('done')];
    expect(titles(queue(all))).toEqual(['a', 'b', 'c']);
    expect(nextInQueue(all, '')?.title).toBe('a');
    expect(nextInQueue(all, 'ses_done')?.title).toBe('a');
    expect(nextInQueue(all, 'ses_a')?.title).toBe('b');
    expect(nextInQueue(all, 'ses_b')?.title).toBe('c');
    expect(nextInQueue(all, 'ses_c')?.title).toBe('a');
    // The only one that needs you has no next; nor has an empty queue.
    expect(nextInQueue([session('only', { news_seq: 1 })], 'ses_only')).toBeUndefined();
    expect(nextInQueue([session('done')], '')).toBeUndefined();
    expect(tabTitle(0)).toBe('Coding Shepherd');
    expect(tabTitle(3)).toBe('(3) Coding Shepherd');
  });

  test('the question a session waits on is the latest one without an answer', () => {
    let seq = 0;
    const event = (kind: string, data: Record<string, unknown> = {}): TraceEvent => ({ seq: ++seq, ts: 0, kind, data });
    const asked = (id: string) => event('question', { id, question: 'Which?' });
    const state = (name: string) => event('state', { state: name });
    expect(openQuestion([])).toBeUndefined();
    expect(openQuestion([state('running'), asked('q1'), state('waiting')])?.data.id).toBe('q1');
    expect(openQuestion([asked('q1'), event('question_done', { id: 'q1', answer: 'A' }), state('running')])).toBeUndefined();
    expect(openQuestion([asked('q1'), event('question_done', { id: 'q1' }), asked('q2'), state('waiting'), event('user', { text: 'a message' })])?.data.id).toBe('q2');
    // A turn that ended took its question with it: what is typed then is a message.
    expect(openQuestion([asked('q1'), state('idle')])).toBeUndefined();
    expect(openQuestion([asked('q1'), state('error'), state('running')])).toBeUndefined();
  });

  test('a tool request can be decided until someone does, or its turn ends', () => {
    let seq = 0;
    const event = (kind: string, data: Record<string, unknown> = {}): TraceEvent => ({ seq: ++seq, ts: 0, kind, data });
    const asked = (id: string) => event('permission', { id, title: 'Run a shell command' });
    const state = (name: string) => event('state', { state: name });
    const open = (events: TraceEvent[]) => [...openPermissions(events)];
    expect(open([])).toEqual([]);
    expect(open([state('running'), asked('p1'), state('waiting'), asked('p2')])).toEqual(['p1', 'p2']);
    expect(open([asked('p1'), asked('p2'), event('permission_done', { id: 'p1', allow: true, by: 'user' }), state('running')])).toEqual(['p2']);
    // A turn that was stopped took its request with it: the next turn's is the only one.
    expect(open([asked('p1'), state('waiting'), state('idle'), state('running'), asked('p2'), state('waiting')])).toEqual(['p2']);
    expect(open([asked('p1'), state('error')])).toEqual([]);
  });
});

test.describe('the rows of a trace', () => {
  let seq = 0;
  const event = (kind: string, data: Record<string, unknown>): TraceEvent => ({ seq: ++seq, ts: 1000 * seq, kind, data }) as TraceEvent;
  const step = (id: string) => [event('tool_start', { id, name: 'bash', args: { command: id } }), event('tool_end', { id, ok: true, output: `${id} done` })];
  const rows = (trace: ReturnType<typeof emptyTrace>) => buildItems(trace.events, previewsOf(trace.streaming), false);
  test.beforeEach(() => void (seq = 0));

  test('what did not change is the same row, so only what changed is drawn', () => {
    let trace = mergeEvents(emptyTrace(), [event('user', { id: 'u', text: 'go' }), ...step('a'), ...step('b'), event('assistant', { id: 'm', text: 'Half way.' }), ...step('c')]);
    const before = rows(trace);
    expect(before.map((item) => item.type)).toEqual(['user', 'tools', 'assistant', 'tools']);

    // A word that streams in: every row there was is the very same object.
    trace = applyLive(trace, 'assistant_delta', { id: 'n', text: 'All ' });
    const streaming = rows(trace);
    expect(streaming.map((item) => item.type)).toEqual(['user', 'tools', 'assistant', 'tools', 'preview']);
    before.forEach((item, i) => expect(streaming[i]).toBe(item));
    // The next word does not even ask for new rows.
    const previews = previewsOf(trace.streaming);
    trace = applyLive(trace, 'assistant_delta', { id: 'n', text: 'done.' });
    expect(previewsOf(trace.streaming)).toBe(previews);

    // Another step joins the last run of steps, and leaves the first alone.
    trace = mergeEvents(trace, [event('assistant', { id: 'n', text: 'All done.' }), ...step('d')]);
    trace = mergeEvents(trace, step('e'));
    const after = rows(trace);
    expect(after.map((item) => item.type)).toEqual(['user', 'tools', 'assistant', 'tools', 'assistant', 'tools']);
    before.forEach((item, i) => expect(after[i]).toBe(item));
  });

  test('a step gets its result, and a run of steps knows whether one is still at work', () => {
    const [start, end] = step('a') as [TraceEvent, TraceEvent];
    let trace = mergeEvents(emptyTrace(), [start]);
    const [running] = rows(trace);
    expect(running).toMatchObject({ type: 'tools', running: true });
    trace = mergeEvents(trace, [end]);
    const [done] = rows(trace);
    expect(done).not.toBe(running);
    expect(done).toMatchObject({ type: 'tools', running: false, calls: [{ id: 'a', end: { ok: true, output: 'a done' } }] });
  });

  test('a thought that streams between two steps stays between them', () => {
    let trace = mergeEvents(emptyTrace(), step('a'));
    trace = applyLive(trace, 'reasoning_delta', { id: 'r', text: 'Hm.' });
    trace = mergeEvents(trace, step('b'));
    expect(rows(trace).map((item) => item.type)).toEqual(['tools', 'preview', 'tools']);
    expect(rows(trace)[1]).toMatchObject({ live: false });
  });

  test('a trace is a window: what is let go of is missing at its start, not in it', () => {
    const events = Array.from({ length: 10 }, (_, i) => event('assistant', { id: `m${i}`, text: `${i}` }));
    const trace = mergeEvents(emptyTrace(), events);
    expect(trace.complete).toBe(true);
    const window = dropBefore(trace, 7);
    expect([window.events[0]!.seq, window.events.length, window.complete, gapAfter(window)]).toEqual([7, 4, false, null]);
    expect(keepLatest(trace, 3).events.map((e) => e.seq)).toEqual([8, 9, 10]);
    // Nothing to let go of: the same trace.
    expect(keepLatest(trace, 10)).toBe(trace);
    expect(dropBefore(trace, 1)).toBe(trace);
    // Fetched again, it is what it was.
    expect(mergeEvents(window, events.slice(0, 6))).toMatchObject({ events, complete: true });
  });
});

test('after an edit the highlighter knows how every line begins, as if it had read the whole file', () => {
  // The same edits every run, among lines that open and close what spans lines.
  let seed = 11;
  const random = (below: number) => (seed = (seed * 48271) % 2147483647) % below;
  const some = ['const a = 1;', '/* open', 'still a comment', 'closed */ let b;', 'const t = `a', 'more ${x} text', 'end`;', '', '// a line', '"text"'];
  const line = () => some[random(some.length)]!;
  const fromScratch = (lines: string[]) => {
    let state = '';
    return lines.map((text) => {
      const at = state;
      state = highlightLine('js', text, at).state;
      return at;
    });
  };
  let lines = Array.from({ length: 40 }, line);
  let starts: Starts | null = null;
  for (let edit = 0; edit < 1500; edit++) {
    lines = [...lines];
    lines.splice(random(lines.length + 1), random(4), ...Array.from({ length: random(4) }, line));
    starts = lineStarts('js', lines, starts);
    expect(starts.states, `edit ${edit}`).toEqual(fromScratch(lines));
  }
});

test.describe('the editor', () => {
  const apply = (value: string, edit: Edit | null) => (edit ? value.slice(0, edit.from) + edit.text + value.slice(edit.to) : value);

  test('finds what was typed, not a pattern, and marks it in the coloured line', () => {
    expect(findAll('a.b a+b A.B', 'a.b', false)).toEqual([0, 8]);
    expect(findAll('a.b a+b A.B', 'a.b', true)).toEqual([0]);
    expect(findAll('aaaa', 'aa', true)).toEqual([0, 2]);
    expect([firstFrom([2, 5, 9], 5), firstFrom([2, 5, 9], 6), firstFrom([2, 5, 9], 10)]).toEqual([1, 2, 3]);
    expect(replaceAll('one two one', [0, 8], 3, '$1')).toBe('$1 two $1');
    const marked = markTokens([['t-k', 'let'], ['', ' letter']], [{ from: 2, to: 6, current: true }]);
    expect(marked.map(([, text]) => text)).toEqual(['le', 't', ' le', 'tter']);
    expect(marked.map(([cls]) => cls.includes('found-now'))).toEqual([false, true, true, false]);
  });

  test('indents and comments whole lines, and gives them back', () => {
    const code = 'if (a) {\n    b();\n\n    c();\n}\n';
    expect(indentOf(code)).toBe('    ');
    const inward = apply(code, indent(code, 0, code.length));
    expect(inward).toBe('    if (a) {\n        b();\n\n        c();\n    }\n');
    expect(apply(inward, outdent(inward, 0, inward.length))).toBe(code);
    const off = toggleComment(code, 10, 24, 'js');
    expect(apply(code, off)).toBe('if (a) {\n    // b();\n\n    // c();\n}\n');
    const back = apply(code, off);
    expect(apply(back, toggleComment(back, off!.start, off!.end, 'js'))).toBe(code);
    expect(toggleComment('# text', 0, 0, 'md')).toBeNull();
  });

  test('knows where a path is after a folder moved', () => {
    expect(within('src/a', 'src') && !within('srcs/a', 'src')).toBe(true);
    expect([movedPath('src/a.ts', 'src', 'lib/src'), movedPath('srcs/a.ts', 'src', 'lib')]).toEqual(['lib/src/a.ts', 'srcs/a.ts']);
    expect([tidyPath(' /a//./b/ '), parentOf('a/b/c'), parentOf('a')]).toEqual(['a/b', 'a/b', '']);
    expect(copyName('d/a.b.ts', (name) => name === 'a.b copy.ts')).toBe('d/a.b copy 2.ts');
    expect(copyName('.env', () => false)).toBe('.env copy');
  });
});

test.describe('the screen of a terminal', () => {
  const shown = (screen: Screen) => screen.rows.map((row) => row.spans().map((span) => span.text).join(''));
  const print = (text: string, cols = 10, rows = 4) => {
    const answers: string[] = [];
    const screen = new Screen(cols, rows, (answer) => answers.push(answer));
    screen.write(text);
    return { screen, answers, lines: shown(screen) };
  };

  test('text, wrapping, scrolling and colours', () => {
    expect(print('one\r\ntwo\rT\b\bx').lines.slice(0, 2)).toEqual(['one', 'xwo']);
    expect(print('0123456789ab').lines.slice(0, 2)).toEqual(['0123456789', 'ab']);
    const { screen, lines } = print('1\r\n2\r\n3\r\n4\r\n5');
    expect(lines).toEqual(['2', '3', '4', '5']);
    expect(screen.history.map((spans) => spans.map((span) => span.text).join(''))).toEqual(['1']);
    const [span] = print('\x1b[1;38;2;1;2;3mx').screen.rows[0]!.spans();
    expect(span).toEqual({ text: 'x', fg: RGB + 0x010203, bg: 0, flags: BOLD });
    expect(print('\x1b[38:2::1:2:3mx').screen.rows[0]!.spans()[0]!.fg).toBe(RGB + 0x010203);
    expect(print('漢字e\u0301!').lines[0]).toBe('漢字e\u0301!');
  });

  test('a sequence cut anywhere is the same sequence', () => {
    const text = 'a\x1b[31mb\x1b]0;title\x1b\\c\x1b[2;3Hd\u{1f600}e';
    const whole = print(text).lines;
    for (let cut = 1; cut < text.length; cut++) {
      const { screen } = print(text.slice(0, cut));
      screen.write(text.slice(cut));
      expect(shown(screen), `cut at ${cut}`).toEqual(whole);
    }
  });

  test('full-screen programs: the second screen, erasing, regions', () => {
    const { screen } = print('shell\x1b[?1049h\x1b[2J\x1b[Heditor');
    expect(shown(screen)[0]).toBe('editor');
    screen.write('\x1b[?1049l');
    expect(shown(screen)[0]).toBe('shell');
    expect(print('a\r\nb\r\nc\r\nd\x1b[2;3r\x1b[3;1H\nx').lines).toEqual(['a', 'c', 'x', 'd']);
    expect(print('abcdef\x1b[1;3H\x1b[2P\x1b[1@').lines[0]).toBe('ab ef');
    expect(print('abc\x1b[1;2H\x1b[K').lines[0]).toBe('a');
  });

  test('a program can put characters on it and nothing else', () => {
    const hostile = print('\x1b]52;c;aGk=\x07\x1b[21t\x1bP$qm\x1b\\\x1b[>q\x1b]10;?\x07\x1b[?6n\x05safe\u202e\u200b', 20);
    expect(hostile.answers).toEqual([]);
    expect(hostile.lines[0]).toBe('safe');
    // What it does get an answer to has no text of its own in it.
    expect(print('evil\x1b[6n\x1b[5n\x1b[c').answers).toEqual(['\x1b[1;5R', '\x1b[0n', '\x1b[?6c']);
    // Numbers are bounded, and so is the work they cause.
    const started = Date.now();
    const { screen } = print('x\x1b[999999999999b\x1b[99999S\x1b[99999L\x1b[99999@\x1b[99999;99999H\x1b[99999Z'.repeat(200), 200, 60);
    expect(Date.now() - started).toBeLessThan(3000);
    expect(screen.rows.length).toBe(60);
    screen.write('line\r\n'.repeat(10_000));
    expect(screen.history.length).toBeLessThanOrEqual(MAX_HISTORY + 500);
    expect(print('e' + '\u0301'.repeat(1000)).lines[0]!.length).toBeLessThan(10);
  });

  test('whatever is printed, the grid keeps its shape', () => {
    let seed = 7;
    const random = (below: number) => (seed = (seed * 48271) % 2147483647) % below;
    const parts = ['\x1b[', '\x1b]', '\x1b', '\x07', '?', ';', 'm', 'H', 'J', 'K', 'L', 'M', 'P', '@', 'X', 'r', 'h', 'l', 'S', 'T', 'b', '1', '7', '25', '1049', '漢', '\u0301', 'x', '\r', '\n', '\t', '\b', '\u{1f600}', '\ud83d', '7', '8', 'c'];
    const screen = new Screen(12, 5);
    for (let step = 0; step < 20_000; step++) {
      screen.write(parts[random(parts.length)]!);
      if (step % 50 === 0) screen.resize(2 + random(20), 1 + random(9));
      expect(screen.rows.length === screen.height && screen.rows.every((row) => row.chars.length === screen.cols) && screen.y < screen.height && screen.x < screen.cols && screen.x >= 0, `step ${step}`).toBe(true);
    }
  });

  test('keys and pastes type what a terminal expects', () => {
    const key = (name: string, mods: Partial<{ ctrlKey: boolean; altKey: boolean; shiftKey: boolean; metaKey: boolean }> = {}, app = false) => keyInput({ key: name, ctrlKey: false, altKey: false, shiftKey: false, metaKey: false, ...mods }, app);
    expect([key('a'), key('c', { ctrlKey: true }), key('ArrowUp'), key('ArrowUp', {}, true), key('ArrowLeft', { ctrlKey: true }), key('Tab', { shiftKey: true })]).toEqual(['a', '\x03', '\x1b[A', '\x1bOA', '\x1b[1;5D', '\x1b[Z']);
    expect([key('b', { altKey: true }), key('@', { ctrlKey: true, altKey: true }), key('k', { metaKey: true }), key('Shift')]).toEqual(['\x1bb', '@', null, null]);
    expect(pasteInput('a\nb\x1b[201~c', true)).toBe('\x1b[200~a\rb[201~c\x1b[201~');
  });
});
