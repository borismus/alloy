import { randomUUID } from 'node:crypto';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { defineConfig, devices } from '@playwright/test';

/**
 * Smoke suite: boots the real standalone backend (alloy-serve) against a seeded
 * fixture vault and runs a handful of assertions at desktop and mobile
 * viewports. This is the layer unit tests can't reach — does the app actually
 * render with data, and does the mobile layout hold up.
 *
 * Run with `npm run test:smoke` (builds dist-web, then this config's webServer
 * boots alloy-serve via scripts/smoke-server.sh on a dedicated port).
 */
const PORT = process.env.SMOKE_PORT || '4319';
const baseURL = `http://127.0.0.1:${PORT}`;

// Filesystem tests edit this run's disposable vault like an external sync client.
const vault = process.env.ALLOY_SMOKE_VAULT ??= join(tmpdir(), `alloy-smoke-${randomUUID()}`);

export default defineConfig({
  testDir: './tests/smoke',
  timeout: 30_000,
  expect: { timeout: 7_000 },
  fullyParallel: false,
  forbidOnly: !!process.env.CI,
  retries: process.env.CI ? 1 : 0,
  workers: 1,
  reporter: process.env.CI ? [['line'], ['html', { open: 'never' }]] : 'html',
  use: {
    baseURL,
    trace: 'on-first-retry',
    screenshot: 'only-on-failure',
  },
  projects: [
    {
      // Desktop also runs conversation voice coverage because held-Space
      // push-to-talk is primarily a hardware-keyboard interaction.
      name: 'desktop',
      use: { ...devices['Desktop Chrome'], viewport: { width: 1100, height: 800 } },
    },
    {
      // Mobile-emulated Chromium catches responsive layout and touch regressions.
      name: 'mobile',
      use: {
        ...devices['Desktop Chrome'],
        viewport: { width: 390, height: 780 },
        isMobile: true,
        hasTouch: true,
      },
    },
    {
      // Keep a narrow WebKit lane for interactions where iPhone is the primary
      // target. Voice tests mock microphone audio and Soniox, but exercise the
      // production browser SDK, touch-sized UI, manual stop, and submission path.
      name: 'mobile-webkit',
      testMatch: /voice-mobile\.smoke\.spec\.ts/,
      use: { ...devices['iPhone 13'] },
    },
  ],
  webServer: {
    command: 'bash scripts/smoke-server.sh',
    url: baseURL,
    reuseExistingServer: false,
    // Generous: smoke-server.sh may do a cold cargo build on the first CI run,
    // before Swatinem/rust-cache is warm.
    timeout: 600_000,
    env: { SMOKE_PORT: PORT, ALLOY_SMOKE_VAULT: vault },
  },
});
