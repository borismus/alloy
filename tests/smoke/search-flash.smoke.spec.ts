import { test, expect, type Page } from '@playwright/test';

// The list used to redraw twice per search: first with local title matches (or
// "Searching…"), then again when /api/search answered. These record every state
// the list passes through, with the backend slowed so none can hide.

const DELAY_MS = 350;

/** Record each distinct state of the list: its rows with snippets, or its empty text. */
async function recordStates(page: Page) {
  await page.evaluate(() => {
    const list = document.querySelector('.timeline-list')!;
    const read = () => {
      const rows = [...list.querySelectorAll('.timeline-item')].map((row) => {
        const title = row.querySelector('.item-title')?.textContent ?? '';
        const snippet = row.querySelector('.item-search-snippet')?.textContent;
        const marks = [...row.querySelectorAll('mark')].map((m) => m.textContent).join(',');
        return `${title}|${snippet ?? '-'}|${marks}`;
      });
      return rows.length ? rows.join('\n') : `EMPTY: ${list.textContent}`;
    };
    const states = [read()];
    (window as unknown as { listStates: string[] }).listStates = states;
    new MutationObserver(() => {
      const next = read();
      if (next !== states[states.length - 1]) states.push(next);
    }).observe(list, { childList: true, subtree: true, characterData: true });
  });
}

const states = (page: Page) =>
  page.evaluate(() => (window as unknown as { listStates: string[] }).listStates);

test('typing, refining and clearing a search each redraw the list once', async ({ page }) => {
  await page.route('**/api/search?*', async (route) => {
    await new Promise((resolve) => setTimeout(resolve, DELAY_MS));
    await route.continue().catch(() => {}); // Superseded searches are aborted.
  });
  await page.goto('/');
  const rows = page.locator('.timeline-item');
  await expect(rows.first()).toBeVisible();
  const total = await rows.count();
  await recordStates(page);
  const search = page.locator('input[placeholder*="Search"]');

  const settle = async (query: string) => {
    const response = page.waitForResponse((r) => new URL(r.url()).searchParams.get('q') === query);
    await search.fill(query);
    await response;
  };

  // "focus" is in one title and, for another conversation, only in the body.
  await settle('focus');
  await expect(rows).toHaveCount(2);
  await expect(page.locator('.item-search-snippet')).toHaveCount(2);

  // Only a body matches, so the local filter alone would have come up empty.
  await settle('focus block');
  await expect(rows).toHaveCount(1);
  await expect(page.locator('.item-search-snippet')).toContainText('focus block');

  await search.fill('');
  await expect(rows).toHaveCount(total);

  const seen = await states(page);
  expect(seen, seen.join('\n\n')).toHaveLength(4);
  expect(seen[3]).toBe(seen[0]);
});

test('a late answer to an older search never replaces the current one', async ({ page }) => {
  let releaseOld!: () => void;
  const oldHeld = new Promise<void>((resolve) => { releaseOld = resolve; });
  await page.route('**/api/search?*', async (route) => {
    if (new URL(route.request().url()).searchParams.get('q') === 'configuration') await oldHeld;
    await route.continue().catch(() => {});
  });
  await page.goto('/');
  const rows = page.locator('.timeline-item');
  await expect(rows.first()).toBeVisible();
  await recordStates(page);
  const search = page.locator('input[placeholder*="Search"]');

  const oldRequest = page.waitForRequest((r) => r.url().includes('q=configuration'));
  await search.fill('configuration');
  await oldRequest;
  await search.fill('focus block');
  await expect(rows).toHaveCount(1);
  await expect(rows).toContainText('Planning the week');

  releaseOld();
  await page.waitForTimeout(300);
  await expect(rows).toHaveCount(1);
  await expect(rows).toContainText('Planning the week');
  expect(await states(page)).toHaveLength(2);
});

test('a search that fails still lists local matches', async ({ page }) => {
  await page.route('**/api/search?*', (route) => route.fulfill({ status: 500 }));
  await page.goto('/');
  const rows = page.locator('.timeline-item');
  await expect(rows.first()).toBeVisible();
  await page.locator('input[placeholder*="Search"]').fill('planning');
  await expect(rows).toHaveCount(2); // "Planning the week" and "Trip planning"
});
