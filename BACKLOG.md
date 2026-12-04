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
