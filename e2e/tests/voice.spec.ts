// Voice: speech synthesis, dictation and a hands-free conversation with the
// server's own models.
//
// The models are large, so these tests only run where they are available:
// set SHEPHERD_VOICE_MODELS to a directory that holds them (CI caches one).
import { chromium, expect, test } from '@playwright/test';
import fs from 'node:fs';
import path from 'node:path';
import { BASE_URL, STATE_FILE, TMP } from '../playwright.config';
import { makeRepo, startSession, waitForState } from '../support';

const models = process.env.SHEPHERD_VOICE_MODELS;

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
    await page.locator('.msg-assistant').hover();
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

  test('a hands-free conversation runs over the page\'s own connection', async ({ request }) => {
    const browser = await chromium.launch({
      channel: process.env.SHEPHERD_E2E_CHANNEL || undefined,
      args: ['--use-fake-ui-for-media-stream', '--use-fake-device-for-media-stream', `--use-file-for-fake-audio-capture=${wav}%noloop`, '--autoplay-policy=no-user-gesture-required'],
    });
    try {
      const context = await browser.newContext({ baseURL: BASE_URL, storageState: STATE_FILE, permissions: ['microphone'] });
      const page = await context.newPage();
      // No connection of its own: what breaks first on real networks is not used at all.
      const sockets: string[] = [];
      page.on('websocket', (socket) => sockets.push(socket.url()));
      const session = await startSession(request, { cwd: makeRepo('live-voice'), title: 'Live voice' });
      await page.goto(`/#/s/${session.id}`);
      const opened = page.waitForResponse((response) => response.url().includes('/api/voice/live?') && response.status() === 200);
      const heard = page.waitForResponse((response) => /\/api\/voice\/live\/[0-9A-Z]+\/utterance$/.test(response.url()), { timeout: 60_000 });
      const spoken = page.waitForResponse((response) => /\/api\/voice\/live\/[0-9A-Z]+\/audio\/\d+$/.test(response.url()), { timeout: 90_000 });
      await page.getByRole('button', { name: 'Live voice conversation' }).click();
      expect((await opened).headers()['content-type']).toContain('text/event-stream');
      const bar = page.locator('.live');
      await expect(bar).toContainText(/Listening|Hearing you/);
      // The recording is "said": it is sent as one upload when the speaker pauses...
      expect((await heard).status()).toBe(200);
      // ...arrives in the session as a spoken message...
      await expect(page.locator('.bubble').filter({ hasText: /tests/i })).toContainText('spoken', { timeout: 60_000 });
      // The agent is told the message was spoken (the scripted agent repeats what it got).
      await expect(page.locator('.msg-assistant').filter({ hasText: 'You said: [voice]' }).first()).toBeVisible({ timeout: 60_000 });
      // ...and the reply comes back as speech, one sentence per download.
      const clip = await spoken;
      expect(clip.status()).toBe(200);
      expect(clip.headers()['content-type']).toBe('audio/wav');
      expect((await clip.body()).subarray(0, 4).toString()).toBe('RIFF');
      await expect(bar).toContainText(/Speaking|Listening/);
      expect(sockets).toEqual([]);

      // The conversation belongs to the app, not to the page: looking at
      // something else leaves it running, and the navigation shows it.
      const opens: string[] = [];
      page.on('request', (r) => r.url().includes('/api/voice/live?') && opens.push(r.url()));
      const composerBar = page.locator('.composer-wrap .live');
      await expect(composerBar).toBeVisible();
      await page.evaluate(() => (location.hash = '#/workers'));
      await expect(page.getByRole('heading', { name: 'Workers' }).first()).toBeVisible();
      const dock = page.getByRole('complementary', { name: 'Navigation' }).getByRole('status', { name: 'Voice conversation' });
      await expect(dock).toContainText('Talking with Live voice');
      // Another session shows its own page, and offers to take the conversation over.
      const other = await startSession(request, { cwd: makeRepo('live-voice-other'), title: 'Elsewhere' });
      await page.evaluate((id) => (location.hash = `#/s/${id}`), other.id);
      await expect(dock).toBeVisible();
      await expect(composerBar).toHaveCount(0);
      await expect(page.getByRole('button', { name: 'Move the voice conversation here' })).toBeVisible();
      // It leads back to the session it is with, where it is shown in full.
      await dock.getByRole('button', { name: /^Talking with Live voice/ }).click();
      await expect(page).toHaveURL(new RegExp(`#/s/${session.id}`));
      await expect(composerBar).toBeVisible();
      await expect(dock).toHaveCount(0);
      expect(opens, 'the same conversation all along').toEqual([]);

      await page.getByRole('button', { name: 'End voice' }).click();
      await expect(bar).toHaveCount(0);
      // A sentence is handed out once, and an ended conversation is gone.
      expect((await request.get(clip.url())).status()).toBe(404);
    } finally {
      await browser.close();
    }
  });
});
