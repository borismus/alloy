import { expect, test, type Page } from '@playwright/test';

const SONIOX_URL = 'wss://stt-rt.soniox.com/transcribe-websocket';

interface MockVoiceSession {
  configs: Array<{ enable_endpoint_detection?: boolean }>;
  stopSignals: string[];
  finish: () => void;
}

async function installMockMicrophone(page: Page, transcript: string, automaticEndpoint: boolean): Promise<MockVoiceSession> {
  await page.addInitScript(() => {
    // Counts track stops so tests can check the microphone is released.
    const track = {
      stop: () => {
        const w = window as unknown as { __micTracksStopped?: number };
        w.__micTracksStopped = (w.__micTracksStopped ?? 0) + 1;
      },
    };
    // Soniox clones a stream it is given (real MediaStreams have clone()) and
    // stops the clone. The clone's track is not counted, so the release check
    // proves Alloy stops the stream it opened.
    const fakeStream = {
      getTracks: () => [track],
      clone: () => ({ getTracks: () => [{ stop: () => {} }] }),
    } as unknown as MediaStream;

    Object.defineProperty(navigator, 'mediaDevices', {
      configurable: true,
      value: { getUserMedia: async () => fakeStream },
    });

    class FakeMediaRecorder extends EventTarget {
      stream: MediaStream;
      state = 'inactive';

      constructor(stream: MediaStream) {
        super();
        this.stream = stream;
      }

      start() {
        this.state = 'recording';
      }

      stop() {
        this.state = 'inactive';
        this.dispatchEvent(new Event('stop'));
      }
    }

    Object.defineProperty(window, 'MediaRecorder', {
      configurable: true,
      value: FakeMediaRecorder,
    });
  });

  const configs: MockVoiceSession['configs'] = [];
  const stopSignals: string[] = [];
  let finish: (() => void) | null = null;
  await page.routeWebSocket(SONIOX_URL, ws => {
    let configured = false;
    finish = () => ws.send(JSON.stringify({
      tokens: [],
      final_audio_proc_ms: 500,
      total_audio_proc_ms: 500,
      finished: true,
    }));

    ws.onMessage(message => {
      if (typeof message !== 'string') return;

      if (!configured) {
        configured = true;
        const config = JSON.parse(message) as { enable_endpoint_detection?: boolean };
        configs.push(config);
        setTimeout(() => {
          ws.send(JSON.stringify({
            tokens: [{
              text: transcript,
              start_ms: 0,
              end_ms: 500,
              confidence: 1,
              is_final: automaticEndpoint,
            }, ...(automaticEndpoint ? [{
              text: '<end>',
              start_ms: 500,
              end_ms: 500,
              confidence: 1,
              is_final: true,
            }] : [])],
            final_audio_proc_ms: 500,
            total_audio_proc_ms: 500,
          }));
        }, 10);
        return;
      }

      // SonioxClient sends an empty frame from stop(). Record it separately so
      // the test proves pointer release stopped recording before the mock
      // server delivers its final result.
      if (message === '') stopSignals.push(message);
    });
  });

  return {
    configs,
    stopSignals,
    finish: () => finish?.(),
  };
}

async function openConversation(page: Page) {
  await page.goto('/');
  await expect(page.locator('.timeline-item').first()).toBeVisible();
  // Keep each recording independent of prior voice tests and their pending turns.
  await page.getByRole('button', { name: 'New conversation' }).click();

  const mic = page.getByRole('button', { name: 'Start voice input' });
  const textarea = page.locator('.input-row textarea');
  await expect(mic).toBeVisible();
  await expect(textarea).toBeVisible();

  const [micBox, textareaBox, viewportWidth] = await Promise.all([
    mic.boundingBox(),
    textarea.boundingBox(),
    page.evaluate(() => window.innerWidth),
  ]);
  expect(micBox?.width).toBeGreaterThanOrEqual(44);
  expect(micBox?.height).toBeGreaterThanOrEqual(44);
  if (viewportWidth <= 768) {
    expect(textareaBox!.y).toBeLessThan(micBox!.y);
  }
  expect(micBox!.x + micBox!.width).toBeLessThanOrEqual(viewportWidth);
}

async function rejectModelRequest(page: Page) {
  await page.route('**/api/stream/start', route => route.fulfill({
    status: 503,
    contentType: 'application/json',
    body: JSON.stringify({ error: 'intentional voice smoke response' }),
  }));
}

test('conversation voice: stopping the microphone leaves the transcript to edit', async ({ page }) => {
  const transcript = 'Manual voice turn';
  const session = await installMockMicrophone(page, transcript, false);
  await rejectModelRequest(page);
  const startRequests: string[] = [];
  page.on('request', request => {
    if (request.url().endsWith('/api/stream/start')) startRequests.push(request.postDataJSON().userMessageContent);
  });
  await openConversation(page);
  const textarea = page.locator('.input-row textarea');

  await page.getByRole('button', { name: 'Start voice input' }).click();
  await expect.poll(() => session.configs.length).toBe(1);
  expect(session.configs[0].enable_endpoint_detection).toBe(false);
  await expect(textarea).toHaveValue(transcript);

  await page.getByRole('button', { name: 'Stop voice input' }).click();
  await expect.poll(() => session.stopSignals.length).toBe(1);
  session.finish();

  // Nothing is sent; the transcript is editable in the composer, and the
  // microphone Alloy opened has been released.
  await expect(textarea).toBeEnabled();
  await expect.poll(() => page.evaluate(() =>
    (window as unknown as { __micTracksStopped?: number }).__micTracksStopped ?? 0)).toBeGreaterThan(0);
  await expect(textarea).toHaveValue(transcript);
  await page.waitForTimeout(300);
  expect(startRequests).toEqual([]);

  await textarea.fill(`${transcript}, edited`);
  await page.getByRole('button', { name: 'Send message' }).click();
  await expect.poll(() => startRequests).toEqual([`${transcript}, edited`]);
});

test('conversation voice: send during dictation sends the full transcript once', async ({ page }) => {
  // Regression: Send mid-dictation posted the partial transcript while
  // recording continued, then posted the full one again when the mic stopped.
  const transcript = 'Send while still talking';
  const session = await installMockMicrophone(page, transcript, false);
  await rejectModelRequest(page);
  const startRequests: string[] = [];
  page.on('request', request => {
    if (request.url().endsWith('/api/stream/start')) startRequests.push(request.postDataJSON().userMessageContent);
  });
  await openConversation(page);

  await page.getByRole('button', { name: 'Start voice input' }).click();
  await expect(page.locator('.input-row textarea')).toHaveValue(transcript);

  await page.getByRole('button', { name: 'Send message' }).click();
  await expect.poll(() => session.stopSignals.length).toBe(1);
  expect(startRequests).toEqual([]);

  session.finish();
  await expect.poll(() => startRequests).toEqual([transcript]);
  await page.waitForTimeout(300);
  expect(startRequests).toEqual([transcript]);
});

test('conversation voice: holding Space records and release leaves the text to send', async ({ page }) => {
  const transcript = 'Space push to talk turn';
  const session = await installMockMicrophone(page, transcript, false);
  await rejectModelRequest(page);
  await openConversation(page);

  const textarea = page.locator('.input-row textarea');
  await textarea.fill('Existing context');
  await textarea.focus();
  await page.keyboard.down(' ');

  await expect.poll(() => session.configs.length).toBe(1);
  expect(session.configs[0].enable_endpoint_detection).toBe(false);
  await expect(textarea).toHaveValue(`Existing context ${transcript}`);

  await page.keyboard.up(' ');
  await expect.poll(() => session.stopSignals.length).toBe(1);

  let sent = false;
  page.on('request', request => { if (request.url().endsWith('/api/stream/start')) sent = true; });
  session.finish();
  await expect(textarea).toBeEnabled();
  await expect(textarea).toHaveValue(`Existing context ${transcript}`);
  expect(sent).toBe(false);

  // Sending is a separate step, with what dictation left in the box.
  const startRequest = page.waitForRequest(request => request.url().endsWith('/api/stream/start'));
  await page.getByRole('button', { name: 'Send message' }).click();
  const request = await startRequest;
  expect(request.postDataJSON().userMessageContent).toBe(`Existing context ${transcript}`);
});

test('conversation voice: a long dictation keeps its newest words in view', async ({ page }) => {
  // Regression: past the composer's max-height the box stopped growing and the
  // words being spoken landed below the fold.
  const transcript = Array.from({ length: 200 }, (_, i) => `word${i}`).join(' ');
  const session = await installMockMicrophone(page, transcript, false);
  await openConversation(page);
  const textarea = page.locator('.input-row textarea');
  const scroll = () => textarea.evaluate((el: HTMLTextAreaElement) => ({
    top: el.scrollTop,
    fromBottom: el.scrollHeight - el.clientHeight - el.scrollTop,
  }));

  await page.getByRole('button', { name: 'Start voice input' }).click();
  await expect(textarea).toHaveValue(transcript);
  await expect(textarea).toBeDisabled();
  await expect.poll(async () => (await scroll()).fromBottom).toBeLessThan(2);
  expect((await scroll()).top).toBeGreaterThan(100);

  // Stopping hands the box back for editing, still showing the end. Focus lands
  // a frame later and reveals the caret, so allow for the box's bottom padding.
  await page.getByRole('button', { name: 'Stop voice input' }).click();
  await expect.poll(() => session.stopSignals.length).toBe(1);
  // Soniox answers after a network round trip, not within the same frame.
  await page.waitForTimeout(100);
  session.finish();
  await expect(textarea).toBeFocused();
  await page.waitForTimeout(100);
  expect((await scroll()).fromBottom).toBeLessThan(20);

  // Editing an earlier line by hand must not be pulled back to the end.
  await textarea.evaluate((el: HTMLTextAreaElement) => {
    el.setSelectionRange(0, 0);
    el.scrollTop = 0;
  });
  await page.keyboard.type('Edited ');
  await expect(textarea).toHaveValue(`Edited ${transcript}`);
  await page.waitForTimeout(100);
  expect((await scroll()).top).toBeLessThan(20);
});

test('conversation voice: the recording button shows a level meter', async ({ page }) => {
  await installMockMicrophone(page, 'Level meter check', false);
  await openConversation(page);

  await page.getByRole('button', { name: 'Start voice input' }).click();
  const stop = page.getByRole('button', { name: 'Stop voice input' });
  await expect(stop).toBeVisible();
  // Bars, not the microphone glyph or a stop square.
  await expect(stop.locator('span[aria-hidden="true"] > span')).toHaveCount(4);
  await expect(stop.locator('svg')).toHaveCount(0);
});
