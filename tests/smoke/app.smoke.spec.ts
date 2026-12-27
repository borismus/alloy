import { readFile, unlink, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { test, expect } from '@playwright/test';

// These run against the seeded fixture vault (tests/smoke/fixture-vault) served
// by a real alloy-serve backend. They assert the app renders with data and the
// core surfaces work — at both desktop and mobile viewports (see the projects
// in playwright.smoke.config.ts).

test.beforeEach(async ({ page }) => {
  await page.goto('/');
  // The SPA loads config + conversations from /api on boot.
  await expect(page.locator('.timeline-item').first()).toBeVisible();
});

test('renders the seeded vault instead of the setup screen', async ({ page }) => {
  await expect(page.locator('.vault-setup')).toHaveCount(0);
  await expect(page.getByText('Welcome to Alloy')).toBeVisible();
  await expect(page.getByText('Planning the week')).toBeVisible();
  expect(await page.locator('.timeline-item').count()).toBeGreaterThanOrEqual(4);
});

test('startup reads the vault in one request and shows what the per-file path shows', async ({ page }) => {
  const reloadAndRecord = async () => {
    const requests: string[] = [];
    const record = (request: { url(): string }) => requests.push(new URL(request.url()).pathname);
    page.on('request', record);
    await page.reload();
    await expect(page.locator('.timeline-item').first()).toBeVisible();
    page.off('request', record);
    return { requests, rows: await page.locator('.timeline-item').allInnerTexts() };
  };

  // Requests only the per-file startup makes. Others can race the list (on
  // desktop the restored conversation looks up its file as it opens), so
  // don't require the absence of every /api/fs call.
  const perFileStartup = ['/api/config', '/api/fs/readDirHeaders', '/api/fs/stat'];

  const oneRequest = await reloadAndRecord();
  expect(oneRequest.requests).toContain('/api/startup');
  expect(oneRequest.requests.filter(path => perFileStartup.includes(path))).toEqual([]);

  // An older server has no startup route; the app reads file by file instead.
  await page.route('**/api/startup', route => route.fulfill({ status: 404, body: 'endpoint not found\n' }));
  const perFile = await reloadAndRecord();
  expect(perFile.requests).toEqual(expect.arrayContaining(perFileStartup));

  expect(oneRequest.rows.length).toBeGreaterThanOrEqual(4);
  expect(oneRequest.rows).toEqual(perFile.rows);
});

test('every header offers new conversation and settings at the top right', async ({ page }, testInfo) => {
  const listHeader = page.locator('.mobile-sidebar-header');
  const itemHeader = page.locator('.item-header');
  const searchRow = page.locator('.search-box');
  const actions = ['New conversation', 'Open settings'];

  await expect(page.getByRole('button', { name: 'More creation options' })).toHaveCount(0);
  for (const name of actions) {
    await expect(searchRow.getByRole('button', { name })).toHaveCount(0);
  }

  if (testInfo.project.name.startsWith('mobile')) {
    for (const name of actions) {
      const box = await listHeader.getByRole('button', { name }).boundingBox();
      expect(box?.width).toBeGreaterThanOrEqual(40);
      expect(box?.height).toBeGreaterThanOrEqual(40);
    }
    const listHeight = (await listHeader.boundingBox())?.height;

    await page.locator('.timeline-item').filter({ hasText: 'Welcome to Alloy' }).click();
    for (const name of actions) {
      await expect(itemHeader.getByRole('button', { name })).toHaveCount(1);
    }
    expect((await itemHeader.boundingBox())?.height).toBe(listHeight);
  } else {
    await expect(listHeader).toHaveCount(0);
    for (const name of actions) {
      await expect(itemHeader.getByRole('button', { name })).toHaveCount(1);
    }
  }
});

test('opens a conversation and shows the composer and model picker', async ({ page }, testInfo) => {
  await page.getByText('Welcome to Alloy').click();

  await expect(page.locator('.input-row textarea')).toBeVisible();
  await expect(page.getByRole('button', { name: 'Start voice input' })).toBeVisible();
  await expect(page.getByText('What can Alloy do?')).toBeVisible();

  const picker = page.locator('.model-selector-container button');
  await expect(picker).toBeVisible();
  await picker.click();
  await expect(page.getByRole('option').filter({ hasText: /Claude/ }).first()).toBeVisible();
  const defaultRow = page.getByRole('option').filter({ hasText: /Claude Sonnet/ });
  await expect(defaultRow).toHaveAttribute('data-default', 'true');
  await expect(defaultRow.getByRole('img', { name: 'Default model' })).toBeVisible();
  await expect(defaultRow.getByRole('button', { name: /favorites/i })).toHaveCount(0);

  await page.getByRole('searchbox', { name: 'Search models' }).fill('opus');
  const opusRow = page.getByRole('option').filter({ hasText: /Claude Opus/ }).first();
  const setDefault = opusRow.getByRole('button', { name: /Set Claude Opus.* as default/i });
  await expect(setDefault).toBeAttached();
  if (testInfo.project.name === 'mobile') {
    await expect(setDefault).toHaveCSS('opacity', '1');
  } else {
    await opusRow.hover();
    await expect(setDefault).toHaveCSS('opacity', '1');
  }
});

test('new conversations use the configured default before and after discovery', async ({ page }) => {
  const configResponse = await page.request.get('/api/config');
  const baseConfig = await configResponse.json();
  await page.route('**/api/config', route => route.fulfill({
    status: 200,
    contentType: 'application/json',
    body: JSON.stringify({
      ...baseConfig,
      defaultModel: 'claude-cli/sonnet',
      favoriteModels: ['claude-cli/opus'],
    }),
  }));

  // Startup path: discovery has not produced a usable catalog.
  await page.route('**/api/models', route => route.fulfill({
    status: 200,
    contentType: 'application/json',
    body: '[]',
  }));
  await page.reload();
  await expect(page.locator('.timeline-item').first()).toBeVisible();
  await page.getByRole('button', { name: 'New conversation' }).click();
  await expect(page.locator('.model-selector-container button[aria-label^="Model:"]'))
    .toHaveAttribute('aria-label', /Sonnet/i);

  // Live-catalog path: the configured default is available alongside a
  // favorite. It must still win instead of choosing the favorite at random.
  // Drop the draft selection persisted by the click above; restoring it would
  // start mobile in the conversation view, where the timeline list is hidden.
  await page.evaluate(() => localStorage.removeItem('alloy.selectedItem'));
  await page.unroute('**/api/models');
  const discovered = page.waitForResponse(response =>
    response.url().includes('/api/models') && response.ok()
  );
  await page.reload();
  await discovered;
  await expect(page.locator('.timeline-item').first()).toBeVisible();
  await page.getByRole('button', { name: 'New conversation' }).click();
  await expect(page.locator('.model-selector-container button[aria-label^="Model:"]'))
    .toHaveAttribute('aria-label', /Sonnet/i);
});

test('a failed model discovery does not claim the vault has no provider', async ({ page }) => {
  // Regression: `hasProvider` used to be derived from the live catalog, so a
  // transient discovery failure (the endpoint answers 200 with []) replaced the
  // whole chat UI with "No Provider Configured" even though config.yaml
  // declares providers. Discovery is also no longer awaited before first paint,
  // so this state is reachable on every cold start.
  await page.route('**/api/models', route =>
    route.fulfill({ status: 200, contentType: 'application/json', body: '[]' })
  );
  await page.reload();

  await expect(page.locator('.timeline-item').first()).toBeVisible();
  await page.getByText('Welcome to Alloy').click();

  await expect(page.locator('.no-provider')).toHaveCount(0);
  await expect(page.locator('.input-row textarea')).toBeVisible();
});

test('an empty catalog refresh does not wipe already-loaded models', async ({ page }) => {
  // Regression: the periodic refresh (fires on focus/visibilitychange, i.e.
  // constantly on mobile) overwrote a good catalog with an empty one, blanking
  // the picker until reload.
  await page.getByText('Welcome to Alloy').click();
  const picker = page.locator('.model-selector-container button');
  await expect(picker).toBeVisible();
  const labelBefore = await picker.textContent();

  await page.route('**/api/models', route =>
    route.fulfill({ status: 200, contentType: 'application/json', body: '[]' })
  );
  await page.evaluate(() => window.dispatchEvent(new Event('focus')));
  await page.waitForTimeout(500);

  await expect(page.locator('.no-provider')).toHaveCount(0);
  await expect(picker).toHaveText(labelBefore ?? '');
  await picker.click();
  await expect(page.getByRole('option').filter({ hasText: /Claude/ }).first()).toBeVisible();
});

test('focus does not reload the conversation or lose scroll position', async ({ page }) => {
  // Real vault timestamps are unquoted YAML scalars. With js-yaml's default
  // schema, separately parsing the summary and full conversation made equal
  // timestamps into unequal Date objects, so every focus forced a reload.
  await page.getByText('Focus scroll regression', { exact: true }).click();
  await expect(page.getByText('Paragraph 20:', { exact: false })).toBeAttached();
  await expect(page.locator('.loading-conversation')).toHaveCount(0);

  const before = await page.locator('.messages-container').evaluate(el => {
    const container = el as HTMLElement;
    container.scrollTop = Math.floor((container.scrollHeight - container.clientHeight) / 2);
    container.dispatchEvent(new Event('scroll'));
    (window as unknown as { __sawFocusReload?: boolean }).__sawFocusReload = false;
    new MutationObserver(() => {
      if (document.querySelector('.loading-conversation')) {
        (window as unknown as { __sawFocusReload?: boolean }).__sawFocusReload = true;
      }
    }).observe(document.body, { childList: true, subtree: true });
    return container.scrollTop;
  });
  expect(before).toBeGreaterThan(0);

  await page.evaluate(() => window.dispatchEvent(new Event('focus')));
  await page.waitForTimeout(1_000); // 250ms resync debounce + vault reads

  const state = await page.locator('.messages-container').evaluate(el => ({
    scrollTop: (el as HTMLElement).scrollTop,
    sawReload: (window as unknown as { __sawFocusReload?: boolean }).__sawFocusReload,
  }));
  expect(state.sawReload).toBe(false);
  expect(state.scrollTop).toBe(before);
});

test('mobile conversation stays scrollable while content grows', async ({ page }, testInfo) => {
  test.skip(testInfo.project.name !== 'mobile', 'Uses Chromium touch input');
  await page.getByText('Focus scroll regression', { exact: true }).click();
  await expect(page.getByText('Paragraph 20:', { exact: false })).toBeAttached();
  const messages = page.locator('.messages-container');
  const top = () => messages.evaluate(el => el.scrollTop);
  await expect.poll(top).toBeGreaterThan(200);
  const bottom = await top();
  const box = (await messages.boundingBox())!;
  const cdp = await page.context().newCDPSession(page);
  const x = box.x + box.width / 2;
  const y = box.y + box.height / 4;
  await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x, y }] });
  for (let offset = 10; offset <= 160; offset += 10) {
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x, y: y + offset }] });
  }
  await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
  await expect.poll(top).toBeLessThan(bottom - 50);
  // Simulate streaming layout growth after the reader has scrolled away.
  await messages.evaluate(el => {
    const paragraph = document.createElement('p');
    paragraph.textContent = 'Additional response text. '.repeat(300);
    el.appendChild(paragraph);
  });
  await messages.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  expect(await top()).toBeLessThan(bottom - 50);
});

test('resyncs vault changes missed while the watcher was disconnected', async ({ page }, testInfo) => {
  // Regression: the watcher reconnects but never re-reads the vault, so every
  // change made during the gap was lost until a manual reload. Mobile hits this
  // constantly (screen lock / app switch kills the socket).
  // Track sockets so the test can tear one down the way iOS does. Test-local:
  // no production hook, and it must be installed before the app connects.
  await page.addInitScript(() => {
    const Native = window.WebSocket;
    (window as unknown as { __sockets: WebSocket[] }).__sockets = [];
    class TrackedWebSocket extends Native {
      constructor(url: string | URL, protocols?: string | string[]) {
        super(url, protocols);
        (window as unknown as { __sockets: WebSocket[] }).__sockets.push(this);
      }
    }
    window.WebSocket = TrackedWebSocket as unknown as typeof WebSocket;
  });
  await page.reload();
  await expect(page.locator('.timeline-item').first()).toBeVisible();

  const before = await page.locator('.timeline-item').count();

  // Drop the socket, then change the vault while it's down. Closing from the
  // page side mirrors the OS tearing it down, and unlike stopping the server it
  // leaves /api writable so the fixture can still be modified.
  await page.evaluate(() =>
    (window as unknown as { __sockets: WebSocket[] }).__sockets.forEach(s => s.close())
  );

  // Unique per project: desktop and mobile run sequentially against the SAME
  // server and vault copy, so a shared filename would already exist on the
  // second run and the count would not change.
  const id = `2024-05-05-1200-ww${testInfo.project.name === 'mobile' ? '02' : '01'}`;
  const title = `missed while offline ${testInfo.project.name}`;
  await page.request.post('/api/fs/writeTextFile', {
    data: {
      path: `/conversations/${id}-missed-while-offline.yaml`,
      content: [
        `id: ${id}`,
        `title: ${title}`,
        'model: claude-cli/sonnet',
        'created: 2024-05-05T12:00:00.000Z',
        'updated: 2024-05-05T12:00:00.000Z',
        'messages: []',
        '',
      ].join('\n'),
    },
  });

  // No focus event on purpose: this asserts the RECONNECT trigger specifically.
  // The client retries ~3s after close, then resyncs.
  await expect(page.locator('.timeline-item')).toHaveCount(before + 1, { timeout: 20_000 });
  await expect(page.getByText(title)).toBeVisible();
});

test('model picker does not raise the keyboard on open (mobile)', async ({ page }, testInfo) => {
  // Regression: autofocusing the search field popped the iOS software keyboard,
  // which resized the visual viewport and moved the composer several hundred px.
  // React Aria had already positioned the popover against the pre-keyboard
  // layout, stranding it under the keyboard with only the search box visible.
  // Focus is the observable proxy for "keyboard would open" — a headless browser
  // has no software keyboard, so the viewport race itself cannot be reproduced.
  await page.getByText('Welcome to Alloy').click();
  await page.locator('.model-selector-container button').click();

  const search = page.getByRole('searchbox', { name: 'Search models' });
  await expect(search).toBeVisible();

  const focused = await search.evaluate((el) => el === document.activeElement);
  if (testInfo.project.name === 'mobile') {
    expect(focused, 'search must not autofocus on mobile').toBe(false);
    // Typing still works once the field is explicitly tapped.
    await search.click();
    await search.fill('claude');
    await expect(page.getByRole('option').first()).toBeVisible();
  } else {
    expect(focused, 'desktop keeps type-to-search').toBe(true);
  }
});

test('a chosen effort shows on the picker and goes out with the turn', async ({ page }) => {
  const baseConfig = await (await page.request.get('/api/config')).json();
  await page.route('**/api/config', route => route.fulfill({
    status: 200,
    contentType: 'application/json',
    body: JSON.stringify({ ...baseConfig, defaultModel: 'agy-cli/gemini-4-neon', favoriteModels: [] }),
  }));
  await page.route('**/api/models', route => route.fulfill({
    status: 200,
    contentType: 'application/json',
    body: JSON.stringify([{
      key: 'agy-cli/gemini-4-neon', name: 'Gemini Neon', provider: 'agy-cli',
      efforts: ['low', 'medium', 'high', 'xhigh'], defaultEffort: 'high',
    }]),
  }));
  await page.evaluate(() => localStorage.removeItem('alloy.selectedItem'));
  await page.reload();
  await expect(page.locator('.timeline-item').first()).toBeVisible();
  await page.getByRole('button', { name: 'New conversation' }).click();

  const picker = page.locator('.model-selector-container button[aria-label^="Model:"]');
  await expect(picker).toHaveAttribute('aria-label', 'Model: Gemini Neon, High effort');
  await picker.click();
  const effort = page.getByRole('region', { name: 'Effort' });
  await effort.getByRole('radio', { name: 'XHigh' }).click();
  // The picker stays open, so the level can be made the default.
  await page.route('**/api/config/model-preferences', route => route.fulfill({
    status: 200, contentType: 'application/json', body: '{}',
  }));
  const saveRequest = page.waitForRequest('**/api/config/model-preferences');
  await effort.getByRole('button', { name: 'Set Gemini Neon at XHigh as default' }).click();
  expect((await saveRequest).postDataJSON())
    .toEqual({ defaultModel: 'agy-cli/gemini-4-neon', defaultEffort: 'xhigh', favoriteModels: [] });
  await expect(effort.getByRole('status')).toHaveText('Default');
  await expect(effort.getByRole('radio', { name: 'XHigh (default)' })).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(effort).toHaveCount(0);
  await expect(picker).toHaveAttribute('aria-label', 'Model: Gemini Neon, XHigh effort');

  // Stop before any provider call; the request is what matters.
  await page.route('**/api/stream/start', route => route.fulfill({
    status: 503,
    contentType: 'application/json',
    body: JSON.stringify({ error: 'intentional effort smoke response' }),
  }));
  const startRequest = page.waitForRequest(request => request.url().endsWith('/api/stream/start'));
  const textarea = page.locator('.input-row textarea');
  await textarea.fill('Effort smoke');
  await page.getByRole('button', { name: 'Send message' }).click();
  const body = (await startRequest).postDataJSON();
  expect(body.model).toBe('agy-cli/gemini-4-neon');
  expect(body.effort).toBe('xhigh');
  // The stubbed 503 came back (the prompt returns to the composer), so no
  // request outlived the stub and reached the real backend.
  await expect(textarea).toHaveValue('Effort smoke');
});

test('new conversations start at the saved default effort', async ({ page }) => {
  const baseConfig = await (await page.request.get('/api/config')).json();
  // Without the one-request startup, the app reads /api/config, stubbed below.
  await page.route('**/api/startup', route => route.fulfill({ status: 404, body: 'endpoint not found\n' }));
  await page.route('**/api/config', route => route.fulfill({
    status: 200,
    contentType: 'application/json',
    body: JSON.stringify({ ...baseConfig, defaultModel: 'agy-cli/gemini-4-neon', defaultEffort: 'low', favoriteModels: [] }),
  }));
  await page.route('**/api/models', route => route.fulfill({
    status: 200,
    contentType: 'application/json',
    body: JSON.stringify([{
      key: 'agy-cli/gemini-4-neon', name: 'Gemini Neon', provider: 'agy-cli',
      efforts: ['low', 'medium', 'high', 'xhigh'], defaultEffort: 'high',
    }]),
  }));
  await page.evaluate(() => localStorage.removeItem('alloy.selectedItem'));
  await page.reload();
  await expect(page.locator('.timeline-item').first()).toBeVisible();
  await page.getByRole('button', { name: 'New conversation' }).click();
  await expect(page.locator('.model-selector-container button[aria-label^="Model:"]'))
    .toHaveAttribute('aria-label', 'Model: Gemini Neon, Low effort');
});

test('restores the open conversation after the tab session ends', async ({ page }) => {
  // Regression: the selection lived in sessionStorage, which is discarded when
  // the tab session ends — exactly what iOS does to a backgrounded tab and what
  // a desktop app restart looks like. So it was lost precisely when restoring it
  // mattered. A plain reload keeps sessionStorage, which is why this never
  // showed up in normal testing.
  await page.getByText('Welcome to Alloy').click();
  await expect(page.getByText('What can Alloy do?')).toBeVisible();

  await page.evaluate(() => sessionStorage.clear());
  await page.reload();

  await expect(page.getByText('What can Alloy do?')).toBeVisible();
});

test('mobile can send from a new conversation after iOS-style restoration', async ({ page }, testInfo) => {
  test.skip(testInfo.project.name !== 'mobile', 'mobile-only lifecycle regression');

  await page.getByRole('button', { name: 'New conversation' }).click();
  await expect(page.locator('.input-row textarea')).toBeVisible();
  const selected = await page.evaluate(() =>
    JSON.parse(localStorage.getItem('alloy.selectedItem') ?? 'null') as { id?: string } | null
  );
  expect(selected?.id).toBeTruthy();

  // iOS may terminate the web-content process while the app is backgrounded.
  // The selected id survives in localStorage, but an empty conversation has no
  // vault file yet and its backing draft previously existed only in React state.
  await page.reload();
  const textarea = page.locator('.input-row textarea');
  await expect(textarea).toBeVisible();

  // Stop before any real provider call. A 503 also exercises the existing error
  // recovery, which should put the accepted prompt back into the composer.
  await page.route('**/api/stream/start', route => route.fulfill({
    status: 503,
    contentType: 'application/json',
    body: JSON.stringify({ error: 'intentional lifecycle regression response' }),
  }));

  const prompt = 'This restored draft must reach the send pipeline';
  await textarea.fill(prompt);
  const startRequest = page.waitForRequest(request => request.url().endsWith('/api/stream/start'));
  await page.getByRole('button', { name: 'Send message' }).click();
  const request = await startRequest;
  expect(request.postDataJSON().conversationId).toBe(selected?.id);
  await expect(textarea).toHaveValue(prompt);
});

/**
 * Open the failing-model conversation and wait until its message body has
 * actually rendered. The composer becomes visible before the body loads, so
 * counting error bubbles any earlier yields a bogus baseline (the vault is
 * shared across tests and projects, so baselines matter).
 */
test('a message sent while a resync re-reads the conversation keeps its history', async ({ page }, testInfo) => {
  // Regression: after the phone's watcher reconnected, a conversation that had
  // changed on disk was held as a summary (no messages) until re-read. A
  // message sent in that gap was saved as the only one, wiping the history,
  // and the conversation was retitled as if new.
  await page.addInitScript(() => {
    const Native = window.WebSocket;
    (window as unknown as { __sockets: WebSocket[] }).__sockets = [];
    class TrackedWebSocket extends Native {
      constructor(url: string | URL, protocols?: string | string[]) {
        super(url, protocols);
        (window as unknown as { __sockets: WebSocket[] }).__sockets.push(this);
      }
    }
    window.WebSocket = TrackedWebSocket as unknown as typeof WebSocket;
  });
  // Fresh per run: projects and repeats share one vault.
  const hash = Math.random().toString(16).slice(2, 6).padEnd(4, '0');
  const id = `2024-05-06-1200-${hash}`;
  const title = `Long chat ${hash}`;
  // The name the app gives it, so only a wrongly titled save renames it.
  const path = `/conversations/${id}-long-chat-${hash}.yaml`;
  const file = (updated: string, replies: string[]) => [
    `id: ${id}`,
    `title: ${title}`,
    'model: deadend/broken-model',
    'created: 2024-05-06T12:00:00.000Z',
    `updated: ${updated}`,
    'messages:',
    '- id: u1\n  role: user\n  timestamp: 2024-05-06T12:00:00.000Z\n  content: Which recovery app?',
    ...replies.map((reply, i) =>
      `- id: a${i}\n  role: assistant\n  timestamp: 2024-05-06T12:01:00.000Z\n  content: ${reply}`),
    '',
  ].join('\n');
  await page.request.post('/api/fs/writeTextFile', {
    data: { path, content: file('2024-05-06T12:01:00.000Z', ['Bevel or Athlytic.']) },
  });
  await page.reload();
  await page.locator('.timeline-item').filter({ hasText: title }).click();
  await expect(page.getByText('Bevel or Athlytic.')).toBeVisible();

  // The socket drops while a reply lands on disk, so the reconnect resync sees
  // the conversation changed. Hold back reading it again, to widen the gap.
  await page.evaluate(() =>
    (window as unknown as { __sockets: WebSocket[] }).__sockets.forEach(s => s.close())
  );
  await page.request.post('/api/fs/writeTextFile', {
    data: { path, content: file('2024-05-06T12:05:00.000Z', ['Bevel or Athlytic.', 'Athlytic has a complication.']) },
  });
  await page.route('**/api/fs/readTextFile', async route => {
    if (route.request().postData()?.includes(id)) await new Promise(r => setTimeout(r, 3000));
    await route.continue();
  });
  await page.waitForResponse('**/api/fs/readDirHeaders', { timeout: 15000 });

  await page.locator('.input-row textarea').fill('And audible on runs too');
  await page.getByRole('button', { name: 'Send message' }).click();
  await expect(page.locator('.response-summary.status-error').last()).toBeVisible({ timeout: 15000 });

  // Saving names the file after its title; find it by id.
  const listing = JSON.stringify(await (await page.request.post('/api/fs/readDir', { data: { path: '/conversations' } })).json());
  const names = listing.match(new RegExp(`${id}[a-z0-9-]*\\.yaml`, 'g')) ?? [];
  expect(new Set(names).size, listing).toBe(1);
  const saved = await (await page.request.post('/api/fs/readTextFile', { data: { path: `/conversations/${names[0]}` } })).json();
  const text = JSON.stringify(saved);
  expect(text).toContain('Which recovery app?');
  expect(text).toContain('Athlytic has a complication.');
  expect(text).toContain('And audible on runs too');
  expect(text).toContain(`title: ${title}`);
});

async function openFailureConversation(page: import('@playwright/test').Page) {
  const item = page.locator('.timeline-item').filter({ hasText: 'Model failure reporting' });
  if (await item.count() > 0) await item.click();
  await expect(page.locator('.input-row textarea')).toBeVisible();
  await expect(page.locator('.message.user').first())
    .toContainText('Seeded so this conversation keeps its title');
}

test('a failed turn shows the error and survives reload', async ({ page }) => {
  // Real backend failure: the conversation's model points at the unreachable
  // `deadend` provider, so the turn dies in the provider stream. The failure
  // must land on the assistant record (with any tool history) and be visible —
  // an empty "successful" bubble made a dead turn look like it was still going.
  await openFailureConversation(page);
  const textarea = page.locator('.input-row textarea');

  // Projects share one vault, so assert the delta: a failed turn must add
  // exactly one error record — never a duplicate or a blank "complete" bubble.
  const failed = page.locator('.response-summary.status-error');
  const before = await failed.count();

  await textarea.fill('This turn cannot succeed.');
  await page.getByRole('button', { name: 'Send message' }).click();

  await expect(failed).toHaveCount(before + 1);
  // The real upstream cause, not a generic placeholder.
  await expect(failed.last().locator('.error-text')).toContainText('127.0.0.1:1');
  // A failed turn is not a finished one: no copy/usage footer.
  await expect(failed.last().locator('.response-footer')).toHaveCount(0);

  // The backend owns this write; the client must not overwrite it with a stale
  // pre-error copy. Reloading reads the vault back.
  await page.reload();
  await openFailureConversation(page);
  await expect(page.locator('.message.user').last()).toContainText('This turn cannot succeed.');
  await expect(failed).toHaveCount(before + 1);
  await expect(failed.last().locator('.error-text')).toContainText('127.0.0.1:1');
});

test('a second failed turn does not erase the first', async ({ page }) => {
  // The client saves the user message before streaming. A failed turn has no
  // text — only an error and tool history — so an over-eager "drop empty
  // messages" filter used to delete the previous failure on that save, leaving
  // two prompts and one error.
  await openFailureConversation(page);
  const textarea = page.locator('.input-row textarea');
  const failed = page.locator('.response-summary.status-error');

  const before = await failed.count();
  for (const attempt of ['first', 'second']) {
    const seen = await failed.count();
    await textarea.fill(`Consecutive failure: ${attempt}`);
    await page.getByRole('button', { name: 'Send message' }).click();
    await expect(failed).toHaveCount(seen + 1, { timeout: 15_000 });
  }

  // Both must survive a reload, i.e. both are really in the vault.
  await page.reload();
  await openFailureConversation(page);
  await expect(failed).toHaveCount(before + 2);
});

test('the task list carries only the newest result, and a task page shows them all', async ({ page }) => {
  // The list's copy leaves the older result out, which keeps startup small...
  const listed = await (await page.request.get('/api/tasks')).json();
  const reading = listed['2024-01-11-0900-dd04.yaml'].content as string;
  expect(reading).toContain('messagesTrimmed: true');
  expect(reading).toContain('The Bitter Lesson');
  expect(reading).not.toContain('Attention Is All You Need');

  // ...and opening the task loads the whole file, so its older run still shows
  // what it delivered.
  await page.locator('.timeline-item').filter({ hasText: 'Weekly reading pick' }).click();
  const runs = page.locator('.history-entry .history-summary');
  await expect(runs.first()).toContainText('The Bitter Lesson');
  await expect(runs.nth(1)).toContainText('Attention Is All You Need');
});

test('task model and email controls persist direct changes', async ({ page }) => {
  await page.locator('.timeline-item').filter({ hasText: 'Daily standup prompt' }).click();
  await expect(page.getByRole('button', { name: 'Run now' })).toBeVisible();

  expect(await page.locator('.task-detail-content').evaluate(
    element => getComputedStyle(element).userSelect,
  )).toBe('text');

  const modelPicker = page.locator('.task-model-row').first().getByRole('button', { name: /^Model:/ });
  const currentModel = await modelPicker.getAttribute('aria-label');
  const target = currentModel?.includes('Haiku') ? 'Opus' : 'Haiku';
  await modelPicker.click();
  await page.getByRole('searchbox', { name: 'Search models' }).fill(target);
  await page.getByRole('option').filter({ hasText: target }).first().click();
  await expect(modelPicker).toHaveAttribute('aria-label', new RegExp(target));

  // The two binary flags share a row: whether the task runs at all, and
  // whether its results are emailed. Locate each by its own label rather than
  // by the row, so they can't silently swap.
  const emailSwitch = page.getByRole('switch', { name: 'Email task results' });
  const emailToggle = page.locator('.task-toggle').filter({ hasText: 'Email' }).locator('label');
  const scheduleSwitch = page.getByRole('switch', { name: 'Run this task on its schedule' });
  const scheduleToggle = page.locator('.task-toggle').filter({ hasText: 'Schedule' }).locator('label');

  for (const toggle of [emailToggle, scheduleToggle]) {
    const box = await toggle.boundingBox();
    expect(box?.width).toBeGreaterThanOrEqual(44);
    expect(box?.height).toBeGreaterThanOrEqual(44);
  }

  const emailWasOn = await emailSwitch.isChecked();
  await emailToggle.click();
  if (emailWasOn) {
    await expect(emailSwitch).not.toBeChecked();
  } else {
    await expect(emailSwitch).toBeChecked();
  }

  // Disabling has to be visible at a glance, not just recorded in the file.
  // The fixture task starts paused so it never runs for real: turn it on, then
  // off, waiting each time for the saved state rather than the click.
  await expect(scheduleSwitch).not.toBeChecked();
  await scheduleToggle.click();
  await expect(scheduleSwitch).toBeChecked();
  await expect(page.locator('.task-schedule-card.paused')).toHaveCount(0);
  await expect(scheduleSwitch).toBeEnabled();
  await scheduleToggle.click();
  await expect(scheduleSwitch).not.toBeChecked();
  await expect(page.locator('.task-schedule-card.paused')).toBeVisible();
  await expect(page.locator('.task-next-run.paused')).toContainText('Paused');

  // Both controls write the task file rather than changing only local UI state.
  // Each switch is disabled while its save is in flight; reloading before it
  // finishes would cancel the write.
  await expect(emailSwitch).toBeEnabled();
  await expect(scheduleSwitch).toBeEnabled();
  await page.reload();
  // On a phone the list stays in the page, hidden, behind an open task.
  await expect(page.locator('.task-detail-view, .timeline-item').filter({ visible: true }).first()).toBeVisible();
  if (await page.getByRole('button', { name: 'Run now' }).count() === 0) {
    await page.locator('.timeline-item').filter({ hasText: 'Daily standup prompt' }).click();
  }
  await expect(page.locator('.task-model-row').first().getByRole('button', { name: /^Model:/ }))
    .toHaveAttribute('aria-label', new RegExp(target));
  const persistedEmail = page.getByRole('switch', { name: 'Email task results' });
  if (emailWasOn) {
    await expect(persistedEmail).not.toBeChecked();
  } else {
    await expect(persistedEmail).toBeChecked();
  }
  await expect(page.getByRole('switch', { name: 'Run this task on its schedule' })).not.toBeChecked();
  await expect(page.locator('.task-schedule-card.paused')).toBeVisible();
});

test('search finds text inside conversation bodies', async ({ page }) => {
  // Regression: the sidebar filter searched `conversation.messages`, but
  // conversations load as metadata-only summaries with messages: [], so the
  // full-text branch matched nothing until a conversation had been opened.
  // The scan now runs server-side against the vault files.
  const search = page.locator('input[placeholder*="Search"]');

  // 'configuration' appears only in the seeded conversation's code block.
  await search.fill('configuration');
  await expect(page.getByText('Welcome to Alloy')).toBeVisible();
  // The API's context is rendered, not discarded after reducing results to ids.
  await expect(page.getByText('# Example configuration')).toBeVisible();

  await search.fill('zzznotpresentanywhere');
  await expect(page.locator('.timeline-item')).toHaveCount(0);
});

test('dark mode keeps syntax-highlighted code legible', async ({ page }) => {
  await page.evaluate(() => localStorage.setItem('alloy.theme', 'dark'));
  await page.reload();
  await expect(page.locator('.timeline-item').first()).toBeVisible();
  await page.getByText('Welcome to Alloy').click();

  const code = page.locator('.code-block').first();
  await expect(code).toBeVisible();
  const minimumContrast = await code.evaluate((block) => {
    const parseRgb = (value: string): number[] =>
      value.match(/\d+(?:\.\d+)?/g)?.slice(0, 3).map(Number) ?? [0, 0, 0];
    const luminance = (rgb: number[]): number => {
      const [r, g, b] = rgb.map((channel) => {
        const value = channel / 255;
        return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
      });
      return 0.2126 * r + 0.7152 * g + 0.0722 * b;
    };
    const background = luminance(parseRgb(getComputedStyle(block).backgroundColor));
    return ['.hljs-attr', '.hljs-comment'].map((selector) => {
      const token = block.querySelector(selector);
      if (!token) return 0;
      const foreground = luminance(parseRgb(getComputedStyle(token).color));
      return (Math.max(foreground, background) + 0.05)
        / (Math.min(foreground, background) + 0.05);
    }).reduce((minimum, contrast) => Math.min(minimum, contrast), Infinity);
  });
  expect(minimumContrast).toBeGreaterThanOrEqual(4.5);
});

test('mobile: Back returns to the list where it was, search and all', async ({ page }, testInfo) => {
  test.skip(!testInfo.project.name.startsWith('mobile'), 'the list and a thread share the screen only on a phone');
  // A short phone, so the seeded list scrolls well past a screenful.
  await page.setViewportSize({ width: 390, height: 600 });
  const list = page.locator('.timeline-list');
  await list.evaluate(el => { el.scrollTop = el.scrollHeight; });
  const scrolled = await list.evaluate(el => el.scrollTop);
  expect(scrolled).toBeGreaterThan(200);

  // An old thread, far down the list.
  await page.locator('.timeline-item.conversation', { hasText: 'Welcome to Alloy' }).click();
  await expect(page.locator('.item-header h2')).toHaveText('Welcome to Alloy');
  await page.getByRole('button', { name: 'Go back' }).first().click();
  await expect(list).toBeVisible();
  await expect.poll(() => list.evaluate(el => el.scrollTop)).toBe(scrolled);

  // What was searched for is still there too.
  await page.getByRole('searchbox', { name: 'Search' }).fill('Trip');
  await page.locator('.timeline-item.conversation', { hasText: 'Trip planning' }).click();
  await page.getByRole('button', { name: 'Go back' }).first().click();
  await expect(page.getByRole('searchbox', { name: 'Search' })).toHaveValue('Trip');
});

test('mobile: the composer stays within two rows', async ({ page }, testInfo) => {
  test.skip(testInfo.project.name !== 'mobile', 'mobile-only layout check');

  await page.getByText('Welcome to Alloy').click();
  await expect(page.locator('.input-row textarea')).toBeVisible();

  // Distinct vertical positions of the *visible* composer controls (the hidden
  // file input is display:none → excluded). More than two means it has wrapped
  // into an extra line, the regression this guards against.
  const rowCount = await page.evaluate(() => {
    const visible = [...document.querySelectorAll('.input-row > *')].filter(
      (el) => (el as HTMLElement).offsetParent !== null,
    );
    const tops = new Set(visible.map((el) => Math.round(el.getBoundingClientRect().top)));
    return tops.size;
  });
  expect(rowCount).toBeLessThanOrEqual(2);
});

test('mobile: the note and task edit composers stay within two rows', async ({ page }, testInfo) => {
  // Regression: the edit composer's mobile rules targeted a picker class the
  // rebuilt ModelSelector no longer has, so the picker, the field and a lone
  // send button stacked into three rows.
  test.skip(testInfo.project.name !== 'mobile', 'mobile-only layout check');

  for (const title of ['project-ideas', 'Daily standup prompt']) {
    await page.locator('.timeline-item').filter({ hasText: title }).click();
    await expect(page.locator('.ai-edit-row textarea')).toBeVisible();
    const rowCount = await page.evaluate(() => {
      const visible = [...document.querySelectorAll('.ai-edit-row > *')].filter(
        (el) => (el as HTMLElement).offsetParent !== null,
      );
      return new Set(visible.map((el) => Math.round(el.getBoundingClientRect().top))).size;
    });
    expect(rowCount).toBeLessThanOrEqual(2);
    await page.getByRole('button', { name: 'Go back' }).first().click();
  }
});

test('browser mode hides actions that need the desktop app', async ({ page }, testInfo) => {
  // Reveal in Finder, the editor settings and the updater act on the machine
  // running Alloy; from a browser they could only fail silently or mislead.
  // Opening a file in an editor works from a browser on the vault's Mac, but
  // not from a phone.
  await page.locator('.timeline-item').filter({ hasText: 'Welcome to Alloy' })
    .getByRole('button', { name: 'More actions' }).click();
  const items = page.locator('.context-menu-item');
  await expect(page.getByText('Reveal in Finder')).toHaveCount(0);
  if (testInfo.project.name.startsWith('mobile')) {
    await expect(items).toHaveText(['Rename', 'Delete']);
  } else {
    await expect(items).toHaveText(['Rename', 'Open in default app', 'Delete']);
  }
  await expect(items.last()).toHaveClass(/danger/);
  await page.keyboard.press('Escape');

  await page.locator('.timeline-item').filter({ hasText: 'project-ideas' }).click();
  await expect(page.getByText('Project Ideas')).toBeVisible();

  await page.getByRole('button', { name: 'Open settings' }).first().click();
  await expect(page.getByRole('heading', { name: 'Appearance' })).toBeVisible();
  for (const heading of ['Vault', 'Configuration', 'External editor']) {
    await expect(page.getByRole('heading', { name: heading, exact: true })).toHaveCount(0);
  }
  await expect(page.getByRole('button', { name: 'Check for updates' })).toHaveCount(0);
  await expect(page.getByText('Updates install on the machine that runs Alloy.')).toBeVisible();
});

test('the row menu opens at its button', async ({ page }) => {
  // Regression from the design-system migration: the ⋯ became a React Aria
  // button, which cancels pointerdown, so the menu opened wherever the last
  // right-click had been (bottom-left of the sidebar, or the top on a phone).
  const trigger = page.locator('.timeline-item').filter({ hasText: 'Planning the week' })
    .getByRole('button', { name: 'More actions' });
  await trigger.click();
  const menu = page.getByRole('menu');
  await expect(menu).toBeVisible();
  const t = (await trigger.boundingBox())!;
  const m = (await menu.boundingBox())!;
  // Below the button, or above it near the window's bottom edge.
  const mid = t.y + t.height / 2;
  expect(Math.min(Math.abs(m.y - mid), Math.abs(m.y + m.height - mid))).toBeLessThan(80);
  await page.keyboard.press('Escape');
  await expect(menu).toBeHidden();
});

test('Escape closes the rename dialog from its title field', async ({ page }) => {
  // Regression: the field's Enter handler swallowed every key, Escape included.
  await page.locator('.timeline-item').filter({ hasText: 'Planning the week' })
    .getByRole('button', { name: 'More actions' }).click();
  await page.getByText('Rename', { exact: true }).click();
  await expect(page.getByRole('textbox', { name: 'Conversation title' })).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(page.getByRole('dialog')).toHaveCount(0);
});

test('mobile dialogs stay above the software keyboard', async ({ page }, testInfo) => {
  // Regression: the rename sheet was pinned to the bottom of the layout
  // viewport, which iOS does not shrink for the keyboard, so the field being
  // typed in sat behind it. A headless browser has no software keyboard, so
  // simulate its effect the way iOS reports it: the visible area shrinks,
  // which useVisualViewport publishes as --app-height.
  test.skip(!testInfo.project.name.startsWith('mobile'), 'mobile-only layout');
  const row = page.locator('.timeline-item').filter({ hasText: 'Welcome to Alloy' });
  await row.getByRole('button', { name: 'More actions' }).click();
  await page.getByText('Rename', { exact: true }).click();
  const input = page.getByRole('textbox', { name: 'Conversation title' });
  await expect(input).toBeVisible();

  const keyboardTop = 360;
  await page.evaluate((height) => {
    document.documentElement.style.setProperty('--app-height', `${height}px`);
    document.documentElement.style.setProperty('--app-top', '0px');
  }, keyboardTop);

  const dialog = page.getByRole('dialog');
  await expect(async () => {
    const box = await dialog.boundingBox();
    expect(box, 'dialog rendered').not.toBeNull();
    expect(box!.y + box!.height).toBeLessThanOrEqual(keyboardTop + 1);
  }).toPass();
  const inputBox = await input.boundingBox();
  expect(inputBox!.y + inputBox!.height).toBeLessThanOrEqual(keyboardTop);
});

test('memory changed on disk refreshes the open memory view', async ({ page }, testInfo) => {
  // Regression: the watcher reported memory.md changes to a callback the app
  // never provided, so an accepted memory proposal (written by the server)
  // left the app's memory, which feeds every system prompt, stale.
  await page.getByRole('button', { name: 'Filter by type' }).click();
  await page.getByRole('radio', { name: 'Notes' }).click();
  const memoryRow = page.locator('.timeline-item', { hasText: 'memory' });
  await memoryRow.first().click();
  // Projects run in sequence against one vault copy, so don't rely on the
  // fixture's original text: wait for the memory view itself.
  await expect(page.locator('.note-viewer')).toBeVisible();

  const marker = `Moved to Seattle (${testInfo.project.name})`;
  await page.request.post('/api/fs/writeTextFile', {
    data: { path: '/memory.md', content: `# Memory\n\n- ${marker}\n` },
  });
  await expect(page.getByText(marker)).toBeVisible({ timeout: 10_000 });
});

test('a config.yaml that stops parsing does not forget the vault', async ({ page, request }) => {
  const path = join(process.env.ALLOY_SMOKE_VAULT!, 'config.yaml');
  const original = await readFile(path, 'utf8');
  const write = (text: string) => writeFile(path, text);
  const savedVault = () => page.evaluate(() => localStorage.getItem('vaultPath'));
  expect(await savedVault()).toBeTruthy();

  try {
    // The watcher's reload re-reads the config, so this is the moment it can go wrong.
    const reloaded = page.waitForResponse(response =>
      /\/api\/(config|startup)$/.test(new URL(response.url()).pathname));
    await write('version: [half-synced');
    await reloaded;
    await page.waitForTimeout(500);

    expect(await savedVault()).toBeTruthy();
    await expect(page.locator('.vault-setup')).toHaveCount(0);
    await expect(page.locator('.timeline-item').first()).toBeVisible();

    await page.reload();
    await expect(page.getByText('Invalid config.yaml', { exact: false })).toBeVisible();
    await expect(page.locator('.vault-setup')).toHaveCount(0);
    expect(await savedVault()).toBeTruthy();
    const content = 'version: 2\nproviders: []\n';
    expect((await request.post('/api/config', { data: { content } })).status()).toBe(409);
    expect((await request.post('/api/fs/writeTextFile', { data: { path: 'config.yaml', content } })).status()).toBe(409);
    expect(await readFile(path, 'utf8')).toBe('version: [half-synced');
  } finally {
    await write(original);
  }

  // The vault must still open next launch, and a good config applies as usual.
  await page.reload();
  await expect(page.locator('.vault-setup')).toHaveCount(0);
  await expect(page.locator('.timeline-item').first()).toBeVisible();
});

test('setup preserves a config that arrives from sync while the wizard is open', async ({ page }) => {
  const path = join(process.env.ALLOY_SMOKE_VAULT!, 'config.yaml');
  const original = await readFile(path, 'utf8');
  try {
    await unlink(path);
    await page.evaluate(() => localStorage.removeItem('vaultPath'));
    await page.reload();
    await page.getByRole('button', { name: 'Select Vault Folder' }).click();
    await page.getByRole('button', { name: /oMLX/ }).click();
    const existing = 'version: 2\nproviders: []\n# my settings\n';
    await page.route('**/api/config', async route => {
      if (route.request().method() === 'POST') await writeFile(path, existing);
      await route.continue();
    });
    const save = page.waitForResponse(response =>
      response.url().endsWith('/api/config') && response.request().method() === 'POST');
    await page.getByRole('button', { name: 'Get Started' }).click();
    expect((await save).status()).toBe(409);
    expect(await readFile(path, 'utf8')).toBe(existing);
    await page.reload();
    await expect.poll(() => page.evaluate(() => localStorage.getItem('vaultPath'))).toBeTruthy();
    await expect(page.locator('.vault-setup')).toHaveCount(0);
    expect(await readFile(path, 'utf8')).toBe(existing);
  } finally {
    await writeFile(path, original);
  }
});

test('a local model keeps its Local tag while its host is unreachable', async ({ page }) => {
  // offline-mlx is configured local but refuses connections, so discovery
  // finds none of its models. Whether a model is reachable has no bearing on
  // whether it is local.
  const row = page.locator('.timeline-item', { hasText: 'Private local chat' });
  await expect(row).toBeVisible();
  await expect(row.getByText('Local', { exact: true })).toBeVisible();
  const cloudRow = page.locator('.timeline-item', { hasText: 'Welcome to Alloy' });
  await expect(cloudRow.getByText('Local', { exact: true })).toHaveCount(0);
});

test('a VM thread\'s page is an output in the list, runs locked down, and keeps its data in the vault', async ({ page }) => {
  const vault = process.env.ALLOY_SMOKE_VAULT!;
  const stored = join(vault, 'outputs/2024-01-19-0910-hh07-trip-counter/.index.html.storage.json');
  await unlink(stored).catch(() => {});
  const header = page.locator('.item-header');

  // There is no Files button: what a VM thread made is in the list.
  await expect(page.getByRole('button', { name: 'Files', exact: true })).toHaveCount(0);
  const output = page.locator('.timeline-item.output', { hasText: 'Trip counter' });
  await expect(output.getByText('Output', { exact: true })).toBeVisible();
  await expect(output).toContainText('Web page');

  // A chip in the thread opens it in the main view.
  await page.locator('.timeline-item.conversation', { hasText: 'Trip counter' }).click();
  const chip = page.locator('.markdown-content .file-chip', { hasText: 'index.html' });
  await chip.click();
  await expect(header.locator('h2')).toHaveText('Trip counter');
  await expect(header.locator('.item-header-subtitle')).toHaveText('Output of Trip counter');
  const frame = page.frameLocator('iframe.files-frame');
  await expect(frame.locator('#count')).toHaveText('count 0');
  await expect(frame.locator('#api')).toHaveText('api blocked');

  await frame.locator('#mark').click();
  await expect(frame.locator('#count')).toHaveText('saved 1');
  await expect.poll(async () => readFile(stored, 'utf8').catch(() => '')).toBe('{"count":"1"}');

  // Back returns to the thread, on a phone too; opened again, the page has what it saved.
  await header.getByRole('button', { name: 'Go back' }).click();
  await expect(chip).toBeVisible();
  await chip.click();
  await expect(frame.locator('#count')).toHaveText('count 1');

  // In a browser tab of its own, it's just as locked down, with what it saved.
  const [tab] = await Promise.all([
    page.context().waitForEvent('page'), // noopener: not this page's popup
    page.getByRole('button', { name: 'Open in browser' }).click(),
  ]);
  await expect(tab.locator('#count')).toHaveText('count 1');
  await expect(tab.locator('#api')).toHaveText('api blocked');
  await tab.locator('#mark').click();
  await expect(tab.locator('#count')).toHaveText('saved 2');
  await tab.close();
  await unlink(stored).catch(() => {});

  // It leads back to the thread that made it.
  await header.getByRole('link', { name: 'Trip counter' }).click();
  await expect(header.locator('.item-header-subtitle')).toHaveText('VM thread from Trip planning');
});

test('a VM thread is marked as one in the list, and its header reads like any thread\'s', async ({ page }) => {
  const row = page.locator('.timeline-item.conversation', { hasText: 'Trip counter' });
  await expect(row.getByText('VM', { exact: true })).toBeVisible();
  await expect(page.locator('.timeline-item', { hasText: 'Trip planning' }).getByText('VM', { exact: true })).toHaveCount(0);

  await row.click();
  const header = page.locator('.item-header');
  await expect(header.locator('.item-header-subtitle')).toHaveText('VM thread from Trip planning');
  await expect(page.getByRole('region', { name: 'Brief' })).toContainText('a counter that keeps its count');
  await expect(page.getByRole('region', { name: 'Brief' })).not.toContainText('Started as a thread from');
  await expect(page.getByPlaceholder('Reply to the agent…')).toBeVisible();
  // The header's thread line stays inside it, on a phone too.
  const viewport = page.viewportSize()!;
  const subtitle = await header.locator('.item-header-subtitle').boundingBox();
  expect(subtitle!.x + subtitle!.width).toBeLessThanOrEqual(viewport.width);

  await header.getByRole('link', { name: 'Trip planning' }).click();
  await expect(page.locator('.item-header h2')).toHaveText('Trip planning');
});
