# Backlog

Tasks for the autonomous backlog runner (`scripts/backlog-runner.sh`).
Each `- [ ]` is one self-contained task. The runner picks the first open one,
works it on an `auto/<slug>` branch, verifies, and opens a PR for review.

Keep tasks small and unambiguous — one PR's worth of work each. Completed work
and the mobile-reliability checklist are archived in
[`docs/backlog-archive.md`](docs/backlog-archive.md).

<!-- Tier 1: observed correctness failures and their prerequisites. -->

<!-- Tier 2: failure salvage, data protection, and diagnosability. -->

## Deferred (not scheduled — no `- [ ]`, so the runner skips it)

- **Intermittent mobile scroll freeze.** Boris has been unable to reproduce it. The mobile Chromium smoke test covers dragging away from the bottom of a conversation while content grows. Reopen if it recurs, with the affected view, whether the keyboard was open, and whether it happened in Safari or the Tauri app.
- **Show exact build identity if stale-build debugging becomes costly again.** Settings and startup logs already show the app version, while the shipped `SharedPortInUse` startup screen makes competing instances explicit and actionable. Development builds still share the same package version, so a future diagnostic could add the compile-time git commit and build timestamp to Settings and startup logs. Do this only if identifying a stale binary remains a recurring problem; the port-conflict portion is complete.
- **Open the PWA instantly: a service worker plus the last known list.** After 0.6.0, and only if cold opens on the phone still feel slow. Measured on the Mini (2026-12-25), after trimming tasks, compressing the API and lazy-loading math and highlighting: startup data is 410 KB compressed and takes 0.09 s to produce, and the main script is 254 KB. What's left is the round trip through Cloudflare to fetch `index.html`, which is `no-cache`, and the wait for `/api/startup` before anything shows. Two parts. First, a service worker that serves the app shell (index.html and the hashed assets) from the phone, in web mode only, never in Tauri. Second, the app keeps the last startup data and the open conversation on the phone, shows them at once and refreshes in the background. Do the second in the app, not the worker, so it knows the data is stale. Two catches. When the Cloudflare Access session expires, a cached shell loads but its API calls are redirected, so the app must detect that and do a top-level navigation to sign in. And a new version has to take over, with a "new version, reload" step, or the phone keeps running old code after a deploy. Measure first: Safari Web Inspector on the phone, Network tab on a cold open.
- **Optimize per-token Markdown rendering only after a measured regression.** `MarkdownContent` is currently re-parsed as streaming state changes, but the previously measured 284 ms typing stall came from the now-windowed 1,302-row sidebar, and current conversation responsiveness is acceptable. Do not optimize based on the old measurement. If streaming in a long Markdown/math/code conversation becomes observably slow, first profile render/parse counts, then isolate the active streaming row and memoize completed message bodies while preserving tool pills, wiki links, math, syntax highlighting, find-in-conversation, and auto-scroll. Do not virtualize the message list because browser find relies on its DOM.

## Future epics (not scheduled — no `- [ ]`, so the runner skips them)

- **~~Separate the vault into local and cloud zones~~ — decided against (2026-10-07).**
  Too onerous for the remaining risk. Private-material marking covers the
  laundering paths instead: conversations (2026-09) and notes (2026-10) that hold
  private material are marked and hidden from cloud models. `memory.md`, which is
  sent to every provider, can only change through a proposal the user accepts in
  the conversation (2026-10), with a warning when the conversation is private.

- **Plugin architecture** — return Alloy to an extensible, plugin-oriented app.
  Core model: **Resource → Workspace → Host capabilities**. Dogfood the extension
  API with first-party Notes, Tasks, Comparison, Council, and eventually
  Chat modules; add an **MCP client** for external capabilities and declarative
  vault packs as the no-code on-ramp. Full design, boundaries, trust model, and
  sequencing in [docs/plugin-architecture.md](docs/plugin-architecture.md).
