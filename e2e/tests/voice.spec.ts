// Voice: speech synthesis, dictation and a hands-free conversation with the
// server's own models.
//
// The models are large, so these tests only run where they are available:
// set SHEPHERD_VOICE_MODELS to a directory that holds them (CI caches one).
import { chromium, expect, test, type Browser, type Page } from '@playwright/test';
import fs from 'node:fs';
import path from 'node:path';
import { BASE_URL, STATE_FILE, TMP } from '../playwright.config';
import { composer, makeRepo, navigation, replies, startSession, waitForState } from '../support';

const models = process.env.SHEPHERD_VOICE_MODELS;

/** What the tests say: recordings made with the server's own voice. */
const LINES = {
  cart: 'Please run the tests for the shopping cart.',
  story: 'Tell me a story.',
  slowStory: 'Tell me a slow story.',
  linter: 'Wait, what about the linter?',
  stop: 'Stop talking.',
};

declare global {
  interface Window {
    mic: { load(name: string, text: string): Promise<void>; say(name: string): number; hiss(seconds: number, level: number): void };
    /** Break the event stream of the voice conversation, as a network would. */
    breakVoiceStream(): void;
  }
}

/**
 * A page whose microphone the test speaks into, at the moment it chooses:
 * `window.mic.say('cart')` plays a recording into it. (Chrome's own fake
 * microphone plays one file from the start, which cannot interrupt anything.)
 */
async function pageWithMicrophone(browser: Browser): Promise<Page> {
  const context = await browser.newContext({ baseURL: BASE_URL, storageState: STATE_FILE, permissions: ['microphone'] });
  const page = await context.newPage();
  await page.addInitScript(() => {
    const context = new AudioContext();
    const microphone = context.createMediaStreamDestination();
    const recordings = new Map<string, AudioBuffer>();
    navigator.mediaDevices.getUserMedia = async () => microphone.stream;
    // The stream of a conversation can be broken from here: for the page that
    // is a connection that ended and says so, which is all a network does.
    const streams: EventSource[] = [];
    const Native = window.EventSource;
    window.EventSource = class extends Native {
      constructor(url: string | URL, init?: EventSourceInit) {
        super(url, init);
        if (String(url).includes('/api/voice/live/')) streams.push(this);
      }
    };
    window.breakVoiceStream = () => {
      const stream = streams.at(-1)!;
      stream.close();
      stream.onerror?.(new Event('error'));
    };
    window.mic = {
      async load(name, text) {
        const speech = await fetch('/api/voice/tts', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ text, voice: '', speed: 1 }) });
        if (!speech.ok) throw new Error(`no recording of "${text}": ${speech.status}`);
        recordings.set(name, await context.decodeAudioData(await speech.arrayBuffer()));
      },
      say(name) {
        const source = context.createBufferSource();
        source.buffer = recordings.get(name)!;
        source.connect(microphone);
        source.start();
        return source.buffer.duration;
      },
      hiss(seconds, level) {
        const buffer = context.createBuffer(1, Math.round(seconds * context.sampleRate), context.sampleRate);
        const data = buffer.getChannelData(0);
        for (let i = 0; i < data.length; i++) data[i] = (Math.random() * 2 - 1) * level;
        const source = context.createBufferSource();
        source.buffer = buffer;
        source.connect(microphone);
        source.start();
      },
    };
  });
  return page;
}

/** Open a session's page with the recordings loaded, and start talking with it. */
async function startTalking(page: Page, sessionId: string, lines: (keyof typeof LINES)[]) {
  // The models may still be loading when this is the first test to run.
  await expect.poll(async () => (await (await page.request.get('/api/voice/status')).json()).state, { timeout: 90_000 }).toBe('ready');
  await page.goto(`/#/s/${sessionId}`);
  for (const line of lines) await page.evaluate(([name, text]) => window.mic.load(name!, text!), [line, LINES[line]]);
  await page.getByRole('button', { name: 'Live voice conversation' }).click();
  const bar = page.locator('.composer-wrap .live');
  await expect(bar).toContainText('Listening', { timeout: 20_000 });
  return bar;
}

test.describe('voice', () => {
  test.describe.configure({ mode: 'serial' });
  test.skip(!models, 'SHEPHERD_VOICE_MODELS is not set');
  test.setTimeout(120_000);
  const wav = path.join(TMP, 'speech.wav');

  test('voice is enabled in the settings and reads a reply aloud', async ({ page, request }) => {
    await page.goto('/#/settings');
    const voice = page.getByRole('region', { name: 'Voice' });
    // With the models already in place the server loads them at start-up;
    // otherwise voice is turned on here.
    const enable = voice.getByRole('button', { name: /Enable voice/ });
    const test = voice.getByRole('button', { name: 'Test voice' });
    await expect(enable.or(test)).toBeVisible({ timeout: 30_000 });
    if (await enable.isVisible()) await enable.click();
    await expect(test).toBeVisible({ timeout: 90_000 });
    const spoken = page.waitForResponse((response) => response.url().endsWith('/api/voice/tts'));
    await voice.getByRole('button', { name: 'Test voice' }).click();
    expect((await spoken).status()).toBe(200);
    // Speech is recognised by Parakeet: the light English model unless another is chosen.
    const recognition = voice.getByLabel('Speech recognition');
    await expect(recognition).toHaveValue('parakeet-110m');
    await expect(recognition.locator('option')).toHaveText([/Parakeet 110M/, /Parakeet 0\.6B v3/]);
    expect((await request.post('/api/voice/enable', { headers: { origin: BASE_URL }, data: { stt: 'whisper' } })).status()).toBe(400);
    // Speech is made by Supertonic unless Kokoro is chosen.
    const synthesis = voice.getByLabel('Speech synthesis');
    await expect(synthesis).toHaveValue('supertonic-2');
    await expect(synthesis.locator('option')).toHaveText([/Supertonic 2/, /Kokoro 82M/]);
    expect((await request.post('/api/voice/enable', { headers: { origin: BASE_URL }, data: { tts: 'espeak' } })).status()).toBe(400);

    // How long a pause ends your turn, and the tone that says you were heard, are this browser's to choose.
    await voice.getByLabel('Your turn ends after').selectOption({ label: 'Patient — 1.1 s of silence' });
    await voice.getByText('Sounds', { exact: true }).click();
    expect(await page.evaluate(() => JSON.parse(localStorage.getItem('shepherd.voice')!))).toMatchObject({ pause: 1100, sounds: false });
    await page.reload();
    await expect(voice.getByLabel('Your turn ends after')).toHaveValue('1100');
    await expect(voice.getByRole('switch', { name: /Sounds/ })).not.toBeChecked();

    // A recording to dictate from, made with the server's own voice.
    const speech = await request.post('/api/voice/tts', { headers: { origin: BASE_URL }, data: { text: 'Please run the tests for the shopping cart.', voice: '', speed: 1 } });
    expect(speech.ok()).toBeTruthy();
    const bytes = await speech.body();
    expect(bytes.subarray(0, 4).toString()).toBe('RIFF');
    fs.writeFileSync(wav, bytes);

    // Replies get a read-aloud button once voice is on.
    const session = await startSession(request, { cwd: makeRepo('voice'), prompt: 'hello', title: 'Voice' });
    await waitForState(request, session.id, 'idle');
    await page.goto(`/#/s/${session.id}`);
    await replies(page).hover();
    const read = page.waitForResponse((response) => response.url().endsWith('/api/voice/tts'));
    await page.getByRole('button', { name: 'Read aloud' }).click();
    expect((await read).status()).toBe(200);
  });

  test('Kokoro can be chosen to speak instead', async ({ page, request }) => {
    // A third of a gigabyte: only where the model is already there.
    test.skip(!fs.existsSync(path.join(models!, 'kokoro-82m', 'model.onnx')), 'the Kokoro model is not in SHEPHERD_VOICE_MODELS');
    await page.goto('/#/settings');
    const voice = page.getByRole('region', { name: 'Voice' });
    const synthesis = voice.getByLabel('Speech synthesis');
    await expect(voice.getByRole('button', { name: 'Test voice' })).toBeVisible({ timeout: 90_000 });
    // A voice of the other model is remembered by this browser: it must not break speech.
    await voice.getByLabel('Voice', { exact: true }).selectOption('M1');
    await synthesis.selectOption('kokoro-82m');
    // Voice reloads with the other model, and offers that model's voices.
    await expect(voice.getByLabel('Voice', { exact: true }).locator('option')).toContainText(['Default', 'af_bella', 'af_heart'], { timeout: 90_000 });
    await expect(synthesis).toHaveValue('kokoro-82m');
    await expect(voice.getByLabel('Voice', { exact: true })).toHaveValue('');
    const kokoro = await request.post('/api/voice/tts', { headers: { origin: BASE_URL }, data: { text: 'The worktree is merged and 3 tests pass.', voice: 'M1', speed: 1 } });
    expect(kokoro.ok()).toBeTruthy();
    const bytes = await kokoro.body();
    expect(bytes.subarray(0, 4).toString()).toBe('RIFF');
    // Kokoro speaks at 24 kHz, Supertonic at 44.1 kHz.
    expect(bytes.readUInt32LE(24)).toBe(24_000);
    // And back, for the tests that follow.
    await synthesis.selectOption('supertonic-2');
    await expect(voice.getByLabel('Voice', { exact: true }).locator('option')).toContainText(['Default', 'F1'], { timeout: 90_000 });
    const status = await (await request.get('/api/voice/status')).json();
    expect(status.tts).toBe('supertonic-2');
    expect(status.state).toBe('ready');
  });

  test('a message is dictated through the microphone', async ({ request }) => {
    // A browser whose microphone plays the recording.
    const browser = await chromium.launch({
      channel: process.env.SHEPHERD_E2E_CHANNEL || undefined,
      args: ['--use-fake-ui-for-media-stream', '--use-fake-device-for-media-stream', `--use-file-for-fake-audio-capture=${wav}%noloop`],
    });
    try {
      const context = await browser.newContext({ baseURL: BASE_URL, storageState: STATE_FILE, permissions: ['microphone'] });
      const page = await context.newPage();
      const session = await startSession(request, { cwd: makeRepo('dictation'), title: 'Dictation' });
      await page.goto(`/#/s/${session.id}`);
      await page.getByRole('button', { name: 'Dictate a message' }).click();
      await expect(page.locator('.composer-hint')).toContainText('Recording');
      await page.waitForTimeout(5000);
      await page.getByRole('button', { name: 'Stop and transcribe' }).click();
      await expect(page.getByRole('textbox', { name: 'Message', exact: true })).toHaveValue(/tests.*shopping cart/i, { timeout: 30_000 });
    } finally {
      await browser.close();
    }
  });

  test.describe('a hands-free conversation', () => {
    let browser: Browser;
    test.beforeAll(async () => {
      // Sound plays, and the page's microphone is the test's, without a click.
      browser = await chromium.launch({ channel: process.env.SHEPHERD_E2E_CHANNEL || undefined, args: ['--autoplay-policy=no-user-gesture-required'] });
    });
    test.afterAll(async () => {
      await browser?.close();
    });

    test('runs over the page\'s own connection, and stays when another page is opened', async ({ request }) => {
      const page = await pageWithMicrophone(browser);
      // No connection of its own: what breaks first on real networks is not used at all.
      const sockets: string[] = [];
      page.on('websocket', (socket) => sockets.push(socket.url()));
      const session = await startSession(request, { cwd: makeRepo('live-voice'), title: 'Live voice' });
      const opened = page.waitForResponse((response) => response.url().endsWith('/api/voice/live') && response.request().method() === 'POST');
      const stream = page.waitForResponse((response) => /\/api\/voice\/live\/[0-9A-Z]+\/events\?after=0$/.test(response.url()));
      const bar = await startTalking(page, session.id, ['cart']);
      expect((await opened).status()).toBe(200);
      expect((await stream).headers()['content-type']).toContain('text/event-stream');

      // What is said is sent as one upload when the speaker pauses...
      const heard = page.waitForResponse((response) => /\/api\/voice\/live\/[0-9A-Z]+\/utterance\?/.test(response.url()), { timeout: 30_000 });
      const spoken = page.waitForResponse((response) => /\/api\/voice\/live\/[0-9A-Z]+\/audio\/\d+$/.test(response.url()), { timeout: 60_000 });
      await page.evaluate(() => window.mic.say('cart'));
      await expect(bar).toContainText('Hearing you');
      expect((await heard).status()).toBe(200);
      // ...arrives in the session as a spoken message...
      await expect(page.locator('.bubble').filter({ hasText: /tests for the shopping cart/i })).toContainText('spoken', { timeout: 30_000 });
      // The agent is told the message was spoken (the scripted agent repeats what it got).
      await expect(replies(page).filter({ hasText: 'You said: [voice] Please run the tests' }).first()).toBeVisible({ timeout: 30_000 });
      // ...and the reply comes back as speech, one sentence per download, and is shown while it is said.
      const clip = await spoken;
      expect(clip.status()).toBe(200);
      expect(clip.headers()['content-type']).toBe('audio/wav');
      expect((await clip.body()).subarray(0, 4).toString()).toBe('RIFF');
      await expect(bar).toContainText('Speaking');
      await expect(bar).toContainText(/You said: voice Please run the tests/);
      // When it has said it, it listens again.
      await expect(bar).toContainText('Listening', { timeout: 30_000 });
      expect(sockets).toEqual([]);

      // The conversation belongs to the app, not to the page: looking at
      // something else leaves it running, and the navigation shows it.
      const opens: string[] = [];
      page.on('request', (r) => r.method() === 'POST' && r.url().endsWith('/api/voice/live') && opens.push(r.url()));
      await page.evaluate(() => (location.hash = '#/workers'));
      await expect(page.getByRole('heading', { name: 'Workers' }).first()).toBeVisible();
      const dock = navigation(page).getByRole('status', { name: 'Voice conversation' });
      await expect(dock).toContainText('Talking with Live voice');
      // The microphone can be turned off and on from there.
      await dock.getByRole('button', { name: 'Turn the microphone off (Alt+M)' }).click();
      await dock.getByRole('button', { name: 'Turn the microphone on (Alt+M)' }).click();
      await expect(dock.getByRole('button', { name: 'Turn the microphone off (Alt+M)' })).toBeVisible();
      // Another session shows its own page, and offers to take the conversation over.
      const other = await startSession(request, { cwd: makeRepo('live-voice-other'), title: 'Elsewhere' });
      await page.evaluate((id) => (location.hash = `#/s/${id}`), other.id);
      await expect(dock).toBeVisible();
      await expect(bar).toHaveCount(0);
      await expect(page.getByRole('button', { name: 'Move the voice conversation here' })).toBeVisible();
      // It leads back to the session it is with, where it is shown in full.
      await dock.getByRole('button', { name: /^Talking with Live voice/ }).click();
      await expect(page).toHaveURL(new RegExp(`#/s/${session.id}`));
      await expect(bar).toBeVisible();
      await expect(dock).toHaveCount(0);
      expect(opens, 'the same conversation all along').toEqual([]);

      // Ending it ends it on the server too.
      const ended = page.waitForRequest((r) => r.method() === 'DELETE' && /\/api\/voice\/live\/[0-9A-Z]+$/.test(r.url()));
      await page.getByRole('button', { name: 'End voice' }).click();
      await ended;
      await expect(bar).toHaveCount(0);
      await expect.poll(async () => (await request.get(clip.url())).status()).toBe(404);
      await page.context().close();
    });

    test('speaking over a reply stops it, and the agent is told how far it was heard', async ({ request }) => {
      const page = await pageWithMicrophone(browser);
      const session = await startSession(request, { cwd: makeRepo('live-interrupt'), title: 'Interrupted' });
      const bar = await startTalking(page, session.id, ['slowStory', 'linter']);
      // Everything the bar says it is saying, as it changes.
      await page.evaluate(() => {
        const said = ((window as unknown as { said: string[] }).said = [] as string[]);
        const bar = document.querySelector('.composer-wrap .live')!;
        new MutationObserver(() => {
          const caption = bar.querySelector('.live-text span')?.textContent ?? '';
          if (bar.classList.contains('live-speaking') && caption && said.at(-1) !== caption) said.push(caption);
        }).observe(bar, { subtree: true, childList: true, characterData: true, attributes: true });
      });
      const said = () => page.evaluate(() => (window as unknown as { said: string[] }).said);

      // A long reply, which is still being written while its first sentences are read.
      await page.evaluate(() => window.mic.say('slowStory'));
      await expect(bar).toContainText('Once there was a shepherd', { timeout: 30_000 });
      await page.waitForTimeout(1500);
      // The person speaks over it: it stops at once, and listens.
      await page.evaluate(() => window.mic.say('linter'));
      await expect(bar).toContainText('Hearing you', { timeout: 2000 });
      await expect(bar).not.toHaveClass(/live-speaking/);
      await expect(page.locator('.bubble').filter({ hasText: /what about the linter/i })).toContainText('spoken', { timeout: 30_000 });
      await expect(page.locator('.bubble').filter({ hasText: /what about the linter/i })).toContainText('interrupting');
      // The agent finishes the message it was writing (as agents do) and then answers what was said.
      // It was told that it was interrupted, and where.
      const answer = replies(page).filter({ hasText: 'Understood, adjusting course' });
      await expect(answer).toContainText(/\[voice\] \(they interrupted you; of your last reply they heard only up to: "Once there was a shepherd[^"]*"\) Wait, what about the linter/, { timeout: 60_000 });
      // The story went on being written after the interruption — it is all in the conversation...
      await expect(replies(page).filter({ hasText: 'never went looking for oats again' })).toBeVisible();
      // ...but none of it was read aloud any more: after the first words, the next thing said is the answer.
      await expect(bar).toContainText('Understood, adjusting course', { timeout: 30_000 });
      const all = await said();
      const answerAt = all.findIndex((caption) => caption.includes('Understood, adjusting course'));
      expect(answerAt, all.join(' | ')).toBeGreaterThan(0);
      expect(all.slice(0, answerAt).every((caption) => /Once there was a shepherd|Every morning she counted/.test(caption)), all.join(' | ')).toBeTruthy();
      expect(all.join(' ')).not.toMatch(/willow|barn|oats|counted the sheep twice/);
      await page.getByRole('button', { name: 'End voice' }).click();
      await page.context().close();
    });

    test('a noise costs nothing, "stop" and the button end the reading, and the microphone can be turned off', async ({ request }) => {
      const page = await pageWithMicrophone(browser);
      const session = await startSession(request, { cwd: makeRepo('live-controls'), title: 'Controls' });
      const bar = await startTalking(page, session.id, ['story', 'stop', 'cart']);
      const utterances: string[] = [];
      page.on('request', (r) => /\/utterance\?/.test(r.url()) && utterances.push(r.url()));

      // A cough while the reply is read: it goes on, to the sentences that follow.
      await page.evaluate(() => window.mic.say('story'));
      await expect(bar).toContainText('Once there was a shepherd', { timeout: 30_000 });
      await page.evaluate(() => window.mic.hiss(0.4, 0.3));
      await expect(bar).toContainText('One day a lamb was missing', { timeout: 30_000 });
      expect(utterances, 'a noise is not an utterance').toHaveLength(1);

      // "Stop talking" ends the reading. The agent is not bothered with it.
      await page.evaluate(() => window.mic.say('stop'));
      await expect(bar).toContainText('Listening', { timeout: 15_000 });
      await expect(bar).toContainText('Stop talking');
      await page.waitForTimeout(1500);
      await expect(bar).toContainText('Listening');
      await expect(page.locator('.bubble').filter({ hasText: /stop talking/i })).toHaveCount(0);

      // The button does the same, for when speaking over it is not possible.
      await page.evaluate(() => window.mic.say('story'));
      await expect(bar).toContainText('Once there was a shepherd', { timeout: 30_000 });
      // (A second in, so that its first words were heard.)
      await page.waitForTimeout(1200);
      const pressed = page.waitForResponse((response) => /\/api\/voice\/live\/[0-9A-Z]+\/interrupt$/.test(response.url()));
      await bar.getByRole('button', { name: 'Stop reading' }).click();
      expect((await pressed).status()).toBe(200);
      await expect(bar).toContainText('Listening');
      await page.waitForTimeout(1500);
      await expect(bar).not.toHaveClass(/live-speaking/);
      // What is said next tells the agent that its story was cut short.
      await page.evaluate(() => window.mic.say('cart'));
      await expect(replies(page).filter({ hasText: /You said: \[voice\] \(they interrupted you; of your last reply they heard only up to: "Once[^"]*"\) Please run the tests/ })).toBeVisible({ timeout: 30_000 });
      await expect(bar).toContainText('Listening', { timeout: 30_000 });

      // With the microphone off nothing is heard; the keyboard does it too.
      const before = utterances.length;
      await bar.getByRole('button', { name: 'Turn the microphone off (Alt+M)' }).click();
      await expect(bar).toContainText('Microphone off');
      await page.evaluate(() => window.mic.say('cart'));
      await page.waitForTimeout(3500);
      expect(utterances).toHaveLength(before);
      // Also while typing in the message box, where the cursor usually is.
      await composer(page).fill('half a thought');
      await composer(page).press('Alt+M');
      await expect(bar).toContainText('Listening');
      await expect(composer(page)).toHaveValue('half a thought');
      // On a Mac, Option changes the character (⌥V types "√"): the key counts.
      await composer(page).evaluate((box) => box.dispatchEvent(new KeyboardEvent('keydown', { key: '√', code: 'KeyV', altKey: true, bubbles: true, cancelable: true })));
      await expect(bar).toHaveCount(0);
      await page.context().close();
    });

    test('goes on after its stream broke', async ({ request }) => {
      const page = await pageWithMicrophone(browser);
      const session = await startSession(request, { cwd: makeRepo('live-reconnect'), title: 'Reconnect' });
      const streams: string[] = [];
      page.on('request', (r) => /\/api\/voice\/live\/[0-9A-Z]+\/events\?/.test(r.url()) && streams.push(new URL(r.url()).pathname + new URL(r.url()).search));
      const bar = await startTalking(page, session.id, ['cart']);
      // Everything the bar goes through, as it changes.
      await page.evaluate(() => {
        const phases = ((window as unknown as { phases: string[] }).phases = [] as string[]);
        const bar = document.querySelector('.composer-wrap .live')!;
        new MutationObserver(() => phases.at(-1) !== bar.className && phases.push(bar.className)).observe(bar, { attributes: true });
      });
      // Something was said and answered, so the conversation has a past.
      await page.evaluate(() => window.mic.say('cart'));
      await expect(bar).toContainText('Speaking', { timeout: 30_000 });
      await expect(bar).toContainText('Listening', { timeout: 30_000 });
      const answers = replies(page).filter({ hasText: 'You said: [voice] Please run the tests' });
      await expect(answers).toHaveCount(1);
      // The stream breaks; the conversation does not.
      await page.evaluate(() => window.breakVoiceStream());
      await expect.poll(() => streams.length, { timeout: 30_000 }).toBeGreaterThanOrEqual(2);
      await expect(bar).toContainText('Listening', { timeout: 30_000 });
      expect(await page.evaluate(() => (window as unknown as { phases: string[] }).phases.join(' '))).toContain('live-reconnecting');
      // The same conversation, continued after the last event that arrived.
      expect(streams.length).toBeGreaterThanOrEqual(2);
      expect(new Set(streams.map((url) => url.split('/events')[0])).size).toBe(1);
      expect(streams.at(-1)).toMatch(/after=[1-9]/);
      // Nothing of before is said again, and it works as before.
      await page.waitForTimeout(1000);
      const since = await page.evaluate(() => (window as unknown as { phases: string[] }).phases.join(' ').split('live-reconnecting').pop());
      expect(since).not.toContain('live-speaking');
      await page.evaluate(() => window.mic.say('cart'));
      await expect(answers).toHaveCount(2, { timeout: 30_000 });
      await expect(bar).toContainText('Speaking', { timeout: 30_000 });
      await page.getByRole('button', { name: 'End voice' }).click();
      await page.context().close();
    });
  });
});
