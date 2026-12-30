# Changelog

All notable changes to Alloy are documented here. The release workflow
publishes the section matching each version tag (e.g. `## 0.3.2`) as the body
of the corresponding GitHub release, so add a section here before bumping.

## Unreleased

- **Antigravity can search your notes again.** Gemini through Antigravity calls `search_directory` with `path`, the name the other file tools use, and every such search failed with "Missing required parameter: directory". `path` is now accepted too.

## 0.6.5

- **A model that stops answering no longer holds a turn forever.** A chat, thread or scheduled task that gets nothing from its model (no text, thinking or tool activity) for 10 minutes now fails with an error saying so. A slow turn that keeps making progress is never cut off. VM threads keep their own 55-minute limit. Before, a stuck Codex held a scheduled task for eight hours and kept the Mac from installing an update.
- **Codex turns fail fast when Codex won't start.** If Codex doesn't answer within a minute while a turn starts, the turn fails with an error suggesting you check that `codex --version` works. Stop now works during that time too; before, it did nothing until Codex had started.

## 0.6.4

- **Sending right after switching back to the app keeps the conversation.** If you sent a message while the app was still re-reading a conversation, for example on the phone just after returning to it, the app could save the conversation with only your new message, losing its history and renaming it after that message. It now reads the whole conversation before sending; if it can't, it doesn't send and gives your text back.
- **Your default can include an effort.** Pick a level in the model picker, then Set default beside it, and new conversations and scheduled tasks start with that model at that level. The picker shows both on the default's row and puts the dot on your saved level. It now stays open when you pick a level. Existing conversations and tasks keep their own.
- **Dictation keeps up in the composer.** The newest dictated words stay in view as the text grows, and when you stop the mic the cursor is back in the box at the end of the text.

## 0.6.3

- **"Build me…" makes one conversation, not two.** When a chat's first reply starts a VM thread, the chat itself becomes the VM thread. It shows your message and the model's reply, then "Moved to a VM thread", the brief, and the agent's work. A VM thread started later in a chat, or from a local model, is still a conversation of its own.
- **Threads no longer post back.** A thread's or VM thread's result stays in the thread, and the chat that started it just links to it.
- **VMs run tests more like a real machine.** Processes that exit are cleaned up instead of piling up. A project that pins its own Playwright can fetch the Chromium it wants, and it's kept for later turns. WebKit and the Tauri libraries aren't in the VM; the agent says so when a task needs them.
- **Clearer GitHub setup.** When the GitHub App isn't installed on a repository, or its default branch isn't protected enough, the error links to the page that fixes it and says what to add. The default branch's ruleset must now require at least one approval. The chat model knows which repositories the App can work in, so it no longer spends turns hunting for the right one.
- **Paragraph breaks in Claude Code replies.** Text that came after a tool call used to run on from the text before it.
- **Conversations are dated by your day.** An evening chat used to get tomorrow's date (in UTC) next to your local time.
- **No flash when searching.** The sidebar list redraws once per search instead of flickering as results arrive.

## 0.6.2

- **Auto effort is easy to tell apart.** The picker button used to show Auto as an empty meter, which looked almost like the lowest level. It now shows a small AUTO chip over the bars, and the bars are a little taller at every level.
- **Typing in search right after launch stays in search, for real this time.** 0.6.1 fixed one of two places that moved focus to the composer when the app opened its first conversation. The other one is fixed now.

## 0.6.1

- **Effort for threads and VM threads.** A thread starts at the effort the model asks for, otherwise at its chat's level when the thread's model has it, otherwise at that model's default. The level is saved on the thread, so its picker shows it and replies keep it. Replies in a VM thread now really run at the level its picker shows: before, Claude Code in the VM ignored it.
- **Typing in search right after launch stays in search.** The new conversation no longer takes focus from a field you're already typing in.

## 0.6.0

- **VM threads.** A model can hand work that needs a computer, such as code, a draft pull request, a small web page or a data job, to Claude Code running in a Linux VM of its own with `spawn_vm_thread`. The VM sees only the thread's workbench, its session and its `outputs/<thread>/` folder. It can't reach your home folder, the rest of your vault, your checkouts or your credentials, and Alloy refuses to start one without real isolation. Each turn runs in a fresh VM, and replying in the thread resumes the same agent session. Given a GitHub repository, the agent works on a branch and opens a draft pull request, and Alloy refuses a repository whose default branch isn't protected. VM threads need macOS 26 on Apple silicon with Apple's `container`; see the README to set them up.
- **Outputs.** What a VM thread makes shows up in your list as an output, under All and a new Outputs filter. A web page opens in place, in a sandboxed frame that can't reach Alloy, and Open in browser gives it a tab of its own. A page's saved data is kept beside it in your vault.
- **Effort.** Choose how hard a model thinks from the model picker. Its button shows the level as filled bars, and its last row lists the model's levels, with the default marked, or Auto where the provider has none. Each conversation and scheduled task keeps its own level, and switching models keeps it when the new model has it. This works for Claude Code, Codex, Antigravity, and OpenRouter models that take reasoning. Antigravity's models now appear once each instead of once per level.
- **Faster on a phone.** Big responses are compressed, math and code highlighting load only when a conversation needs them, and the task list no longer carries old results. Going back to the list on a phone returns to where you were.
- **Other sites can't use Alloy's API.** Alloy used to answer requests from any website open in a browser on the same machine or Tailscale network. It now accepts them only from the desktop app, its own pages and local dev servers.
- **Thread status stays current.** A thread that failed once and then answered is no longer marked failed for good, and a failed VM thread gets a "!" in the sidebar.
- **Clearer tools for Claude Code chats.** The system prompt says what Alloy's tools are for, and chat Claude Code gets none of its own built-in tools.

## 0.5.15

- **Google AI Pro / Antigravity subscription provider.** Add an `agy` CLI adapter (`kind: cli`, `adapter: agy`) to use your Google AI Pro or Ultra subscription through the Antigravity CLI (`agy`). Models appear live in the picker under the `AGY` badge with streaming, thinking, image attachments, and Alloy's vault-scoped tools over MCP, while native filesystem, shell, and web tools stay disabled.
- **Background threads replace sub-agents.** Models can hand off self-contained work with `spawn_thread`, which creates an ordinary conversation in your list, runs in the background (up to three at once), and posts a summary link back to the parent chat when done. Privacy boundaries follow the thread: a local chat asks before sending a brief to a cloud thread, and a thread that reads private material marks its parent private too.
- **Stopping a CLI turn cleans up its child processes.** Subscription CLI turns (Claude, Codex, and Antigravity) now run in their own process group, so stopping a turn or hitting a thread timeout ends everything the CLI started.

## 0.5.14

- **Attach any text file.** Conversations now take `.txt`, `.csv`, `.json`, `.yaml`, code and other text files, not just Markdown. Their contents go into the message, so every model can read them, and the saved copy keeps its own extension.
- **Search results scroll smoothly on mobile.** Swiping through search results on iPhone no longer races ahead of your finger. The long sidebar list now keeps rows exactly where they are as it scrolls.
- **No more `.md` copies of conversations.** Alloy no longer writes a rendered Markdown preview beside each conversation's YAML. Existing previews are left alone, and are removed when their conversation is renamed or deleted.

## 0.5.13

- Setup preserves an existing `config.yaml`, even when it cannot be read. Settings writes are atomic and preserve concurrent edits made by Alloy on the same machine.
- When Claude rejects a subscription login, Alloy shows how to reconnect in Settings and identifies affected scheduled task runs.
- Model search now finds names such as GPT-6.2 when you type `gpt62`.
- Obsidian conversation previews retain partial reasoning from failed or interrupted replies after subsequent saves.

## 0.5.12

- **Failing scheduled tasks rise to the top.** A task whose latest run failed
  now moves to the top of the sidebar, where its red failure badge is easy to
  spot. Before, a failed run left the task where it was, so a nightly failure
  stayed buried. Skipped runs still don't move it, and edit dates stay
  accurate.
- **Email reminders while a task keeps failing.** Tasks with email on were
  emailed only on the first failure in a row, then went quiet. Now an email also
  goes out on the 3rd and 7th failure in a row, titled "still failing (N runs)",
  with the date the failures began.
- **Models can search your scheduled tasks.** `search_directory` refused
  `tasks/` even though models could read those files, so finding a task by name
  meant opening task files one by one.
- **Web errors say why.** When `web_fetch` or `web_search` can't reach a site,
  the error now names the cause (connection refused, timeout, TLS) instead of
  only "error sending request".

## 0.5.11

- **`config.yaml` changes apply without a restart.** Rotate a key, add a
  provider or change a setting and it takes effect from the next turn, whether
  you edited the file or it arrived through sync. A turn already running
  finishes on the old config. `shareOnNetwork` and `sharePort` still need a
  restart, because they set what the machine exposes to its network.
- **A broken `config.yaml` no longer costs you the vault.** A typo or half-synced
  file is ignored, with the reason in the log, and Alloy keeps running on the
  last good config. Before, saving one while the app was open could make the
  next launch forget the vault and show the setup screen.

## 0.5.10

- **Scheduled tasks on local models no longer run out of room.** A task on a
  local thinking model could spend its whole reply allowance thinking and fail
  with no answer. Tasks on local models now get the same larger allowance
  (32,768 tokens) that chats on them already had.

## 0.5.9

- **See why a scheduled task failed.** When a task run fails, the model's
  reasoning up to that point is kept on the run and shown under "Incomplete
  reasoning" in the task's history, as failed conversations already do.
- **Clearer logs for empty answers.** When a model still writes nothing after
  being asked to wrap up, the server log records why it stopped (for example,
  hitting its output limit).

## 0.5.8

- **Approve skill changes from any device.** When a model edits a skill, you
  get the same Accept/Reject card with a diff that memory changes use, on the
  desktop app, web and phone. Before, every skill write failed with an error
  that wrongly suggested switching to the desktop app.
- **Skill edits take effect right away.** Editing a skill in Obsidian, syncing
  one from another machine, or accepting a change no longer needs a restart.
- **Skills are in the sidebar.** Your vault's skills are listed with a Skill
  badge and their own Skills filter, and open in the note viewer for reading,
  AI edits ("Ask for a change to this skill…") or opening in Obsidian.

## 0.5.7

- **Push-to-talk no longer sends on release.** Letting go of a held Space
  leaves the transcript in the box to edit or send. Holding Space again adds
  to it.
- **Hold the settings button to toggle the debug overlay.** It works even when
  a layout bug stops Settings from opening.

## 0.5.6

- **Running tasks show as running on every device.** A run started from the
  phone or by its schedule now shows a running dot in the sidebar and
  "Running…" in the task view, on any device, until it finishes.
- **Interrupted runs are recorded.** If Alloy stops partway through a run, the
  history gets an "Interrupted" error instead of the run silently vanishing,
  and the task stops showing as running within five minutes.

## 0.5.5

- **Run now finishes even if the connection drops.** A long task started from
  the phone used to be lost when the request timed out or the phone slept,
  and the task then refused every later run as "already running" until Alloy
  restarted. The run now continues on the server and its result lands in the
  history. If a run is refused or the connection drops, the task view says so.
- **Dictation errors clear themselves** after eight seconds instead of staying
  under the composer until the next dictation.
- **The Local badge is a solid green pill** in the model picker and task view,
  so local models stand out.

## 0.5.4

- **One status dot per sidebar row, beside the date.** The unread dot and the
  failed-task mark no longer sit before the title, so titles stop shifting as
  they come and go. Only the most urgent shows: failed, streaming, unread, or
  a hollow circle for text left in the composer.
- **Reasoning survives a failed or stopped turn.** What the model streamed
  before the error or Stop is kept under a collapsed "Incomplete reasoning".
  It is never sent back to a model.
- **The update banner clears the macOS window buttons.**

## 0.5.3

- **Less empty space under the phone composer.** The buttons sat 46px above
  the bottom edge, keyboard or not. With the keyboard up they now sit 12px
  above it, and without it 22px above the bottom, still clear of the home bar.
- **Sidebar titles stay one size on iPhone.** After a rotation, Safari could
  enlarge some titles and not others; Alloy now turns that resizing off.
- **The streaming dot sits on the date line,** so a long title keeps its full
  width while a reply comes in.

## 0.5.2

- **Alloy opens faster, most of all on a phone.** Startup used to make about
  ten requests one after another before the list could appear, each a round
  trip to the server. It now makes one. On a slow connection the list appears
  in about a third of the time.
- **The first load downloads a third as much.** The server now compresses the
  app's own files (1.3MB of JavaScript becomes 0.4MB). Replies still stream
  word by word.

## 0.5.1

- **The phone header no longer slides under the status bar.** After the
  keyboard went away, iOS could leave the page scrolled, drawing the app lower
  than where taps landed until the phone was rotated twice. Alloy now scrolls
  it back as soon as no keyboard is showing.
- **Files in `riffs/` are no longer listed.** 0.5.0 showed them as notes; they
  stay in your vault but Alloy no longer reads that folder. Move any you want
  to keep into `notes/`.
- Removed the continuous dictation mode that only riffs used. The voice button
  and holding Space work as before.
- **One look for every control.** Buttons, icon buttons, copy buttons, badges,
  text fields and dialogs now come from one shared set, so Settings, the
  sidebar, tasks, the find bar and vault setup match each other. Badges have one
  bordered shape with an icon (a lock for local, a page for notes, a clock for
  tasks) and sit beside the date, so titles keep the full row width.
- **Readable in dark mode.** The message field and the AI edit field follow the
  theme instead of showing the browser's grey, and white text on the accent
  (Run now, your message bubbles, primary buttons) now meets contrast
  guidelines.
- **Tasks use the same reading column** as chats and notes instead of
  stretching across the window.
- **More of the list fits on a phone.** Rows are flat with hairline
  separators, about ten to a screen instead of seven.
- **Keyboard-friendly menus.** Right-click and row menus move with the arrow
  keys and open with Enter; the slash-command menu is a proper list for screen
  readers.

## 0.5.0

- **Riffs are gone.** Riff mode, its draft view, "Integrate" and the Riffs tab
  have been removed. Files already in your vault's `riffs/` folder are kept and
  now show up, search and open as ordinary notes.
- **One header everywhere.** New conversation (+) and Settings sit at the top
  right of every screen, on desktop and on the phone. Search gets the full
  sidebar width on desktop, with the Alloy logo beside it. On the phone, the
  list and item headers are the same height, so nothing jumps as you move
  between them.
- **No more light title bar on the Mac.** The desktop app draws right up to the
  top of the window, with the traffic lights over the sidebar, so dark mode is
  dark all the way up. Drag the window by the header or the item's title; a
  copy button beside the title copies it.
- **Filter behind a button.** All / Chats / Notes / Tasks now open from the
  filter button beside search, which shows when a filter is applied. The list
  gets more room.
- **Search highlights what it found.** Matches are marked in the titles and
  snippets of sidebar results.
- **Tasks.** "Run now" moved from the header to the run history. A switched-off
  task says "Paused", once, instead of "Disabled" in five places.
- **Clearer row menu.** Rename, Open in Obsidian (or your default app), then
  Delete in red. Delete now names what it will remove. The Edit button in the
  note header is gone; open a note in your editor from this menu instead.
- **One name per model.** A model shows the same name in the list, the chat and
  the picker, including models saved under another provider or no longer in
  the catalog.
- **Phone fixes.** The note and task composers fit in two rows again. Actions
  that only work on the Mac (Reveal in Finder, opening files in an editor, the
  vault and config settings, checking for updates) no longer appear where
  they can't work.
- **Plainer wording** in Settings, dialogs, the empty chat and the composers.

## 0.4.49

- **Drafts stay with their conversation.** Text you type but don't send now
  belongs to that conversation instead of following you into every other one.
  Switch away and back and it's still there, even after a reload. Conversations
  with an unsent draft show a ✎ in the list. Drafts are kept on the device you
  typed them on.
- **Fast scrolling no longer ends on a blank list.** Flinging through a long
  conversation list on a phone could speed up on its own and stop on an empty
  screen. It now scrolls and stops on visible rows.
- **Long-press on list rows removed.** The ⋯ button on each row opens the same
  menu; tapping a row just opens it.
- **Viewport debug overlay.** Settings → Diagnostics shows live viewport
  measurements and where each tap registers, on this device only. It's for
  tracking down a mobile bug where the layout draws lower than where taps land.

## 0.4.48

- **Finding old notes.** Vault search can now sort oldest-first or by number of
  matches, and both search and folder listings can filter by modified date
  ("before 2015"). Every search also reports how many notes match in total and
  the date range they span, so the model knows when older notes exist beyond
  the first page.
- **Stop no longer sends what you queued.** Stopping a reply while another
  message is queued now puts the queued text back in the composer instead of
  sending it, invisibly, as the next turn. A message sent while a stopped reply
  is still being saved waits for it instead of racing it.

## 0.4.47

- **Smoother autoscroll.** The chat no longer jitters or snaps back while you
  scroll, streaming or not. It follows new text, tool calls and thinking only
  while you're fully at the bottom, and stops the moment you scroll up.
- **Local models can finish long answers.** In chat, local models now get a
  32,768-token reply budget instead of 8,192, so a reasoning model like Qwen
  has room to think and still write the whole answer.
- **The Local tag no longer disappears when the model's machine is offline.**
  Whether a model is local now comes from your config, not from whether it
  answered just now.
- **Accurate "Share on network" description.** It now says the vault is
  reachable over Tailscale or a tunnel on the same computer, which is what's
  actually allowed.
- **Updated docs** for memory approval, privacy and local models, and using
  Alloy on your phone.

## 0.4.46

- **A live level meter while dictating.** The recording button now shows bars
  that move with your voice instead of a second microphone icon, so it's clear
  you're recording and that the mic is actually hearing you.

## 0.4.45

- **You approve every change to memory.** Memory goes to every model in every
  conversation, so a model can no longer change `memory.md` on its own. When it
  wants to remember something, the conversation shows the change as a diff
  with Accept and Reject, plus a warning if the conversation holds private
  material. Scheduled tasks can't change memory at all. Memory changes made
  outside Alloy (an accepted change, an edit in Obsidian) now also take effect
  right away instead of after a restart.
- **Line breaks on your phone.** Return now adds a new line on touchscreens;
  send with the arrow button.
- **Dictation, untangled.** The mic button now only dictates: tap to stop and
  the text stays in the box to edit. The send button sends, and mid-dictation it
  finishes and sends your words once (it used to send twice). Holding Space
  still sends on release. While recording, the mic shows a red microphone
  rather than a stop square, so it can't be confused with stopping the model.
- **A clear message when Claude isn't signed in,** naming the fix
  (`claude setup-token`) instead of a raw authentication error.
- **Excluded folders stay excluded.** A notes folder you exclude can no longer be
  read by exact path.
- **A warning before editing a private note with a cloud model.**
- **The reply stays in view while tools run.** Autoscroll now follows tool
  calls, not only new text.

## 0.4.44

- **Codex can no longer read files on its own.** Codex's built-in shell could
  read any file on the machine, including your API keys and private notes,
  bypassing Alloy's protections. Its shell and browser tools are now off; it
  reaches your vault only through Alloy's tools, like Claude. Codex can no
  longer run code itself.
- **Dialogs stay above the keyboard on your phone.** The rename field no longer
  hides behind the keyboard while you type.
- **Private notes, more reliably.** A note saved later in a conversation that
  read your private notes is now marked private too, not only one written in
  the same turn as the reading.

## 0.4.43

- **Another fix for mobile taps and scrolling getting stuck.** Toggling the
  keyboard used to clear it, a sign the layout was sized from a measurement
  taken mid-animation. Alloy now re-measures the screen as the keyboard
  finishes appearing or disappearing.

## 0.4.42

- **Title suggestions when renaming.** The rename dialog now offers three
  alternative titles based on the conversation so far, written by the model
  that wrote its last reply, so nothing goes to a model that hasn't seen it.
- **Private notes stay private.** A note a model writes after reading your
  private material is marked private and hidden from cloud models, the same
  way private conversations already are.
- **Codex uses your Alloy skills.** Codex used to look for skills on disk or
  declare them unavailable; it now loads them like other models do.
- **Longer research in chat.** A chat turn can use up to 20 rounds of tool
  calls, up from 10, so questions that need reading many notes don't stop
  halfway.
- **Task emails keep their line breaks.** A result written one item per line
  showed as one run-on paragraph in the email; it now matches the app.

## 0.4.41

- **Your API keys stay out of every model's reach.** Models could read
  `config.yaml`, and the backups of it, from the vault root, keys included.
  Now the only root file a model can read is `memory.md`. A notes folder that
  contains the vault can't be used to get around that either.
- **Oversized PDFs fail loudly with Claude.** The Claude CLI silently drops
  PDFs over about 15 MB, so the model answered as if nothing was attached.
  Alloy now warns when you attach one and stops the send with a clear message
  (shrink it, or use an OpenRouter model).
- **Possible fix for mobile taps and scrolling getting stuck** after switching
  away from the app and back: the layout now re-measures the screen when Alloy
  returns to the foreground.
- Messages now record whether they were sent from mobile or desktop.

## 0.4.40

- **The model knows when you said things.** Each message you send now carries
  its local send time, so in a conversation you come back to over days the
  model can tell that "this morning" was yesterday, or how long ago you took
  that medication. Older conversations get the times too, since they were
  always stored.
- **The error log now syncs.** Failed turns and tool errors are written to
  `logs/errors/<machine>.jsonl` inside the vault, one file per machine, so
  failures on an always-on Mac show up everywhere.

## 0.4.39

- **Failed turns leave a trail.** A turn that errors, or one where a tool call
  fails (such as a skill that doesn't load), now adds a line to
  `errors.jsonl` beside Alloy's logs, pointing at the conversation. Before, a
  turn whose skill silently failed was recorded as a normal success.
- **Wiki links in your messages are visible again in dark mode.** A `[[link]]`
  in a message you sent had faded to near-invisible against the purple bubble.

## 0.4.38

- **Attach PDFs and Markdown files.** The attach button, paste and drag-and-drop
  now take `.pdf` and `.md` alongside images. PDFs go to the model as-is, so
  scanned pages and charts are seen, not just text — on Claude subscription
  models and OpenRouter. Codex and local models can't read PDFs, so the composer
  says so and the file is left out of the request. Markdown files are sent as
  text and work with every model.

## 0.4.37

- **An unattended Mac now survives its own updates.** Applying an update
  re-executed the app in place, which escaped the process supervisor: the
  supervisor's copy kept losing the race for the shared port to the copy the
  update had left behind. With `ALLOY_SUPERVISED=1` set, an update now exits
  after staging and lets the supervisor start the new version. Completes the
  0.4.36 fix.

## 0.4.36

- **An always-on Mac recovers on its own when two copies of Alloy collide.** A
  copy that lost the race for the shared port stayed running with no vault and
  an inactive scheduler, so a process supervisor saw a healthy service over one
  that served nothing — and it could never take over when the port freed. Set
  `ALLOY_SUPERVISED=1` in a launchd agent and the losing copy now exits so the
  restart becomes the retry. Scheduled tasks were never at risk: the vault lock
  already stopped a duplicate from running them. TROUBLESHOOTING documents the
  agent setup and how to spot a supervisor tracking the wrong process.

## 0.4.35

- **The model can read the part of a long file that matters.** `read_file`
  returned the first 64 KB and nothing else, so 87 of the conversations in a
  real vault were only ever readable from their oldest end — the least likely
  to answer the question. It now takes a line range, and `search_directory`
  reports the line number of each match, so a search result can be read around
  instead of a file being pulled in from the top.
- **Editing a task moves it back to the top of the timeline.** Task ordering
  ignored edits entirely and sorted on delivery alone, so a task you had just
  changed stayed buried. Runs that deliver nothing still don't reorder anything.
- **A disabled task looks disabled.** Enable/disable sat in the header while the
  email toggle sat in the settings below it; the two flags now sit together, and
  a disabled task's schedule card says it is paused rather than advertising a
  cadence it will never honor.
- **Mobile can start a new conversation without going back to the list.** The
  app reopens whatever you last had open, and leaving that thread previously
  meant a trip back to the timeline.

## 0.4.34

- **Cloud models can no longer read your private notes second-hand.** Local-only
  folders were never readable by a cloud model, but anything a local model read
  was written into the conversation record — and `conversations/` was readable by
  everything. A conversation that has touched a local-only folder is now marked,
  and cloud models cannot read, search, or even list it. Conversations already in
  your vault stay unmarked until you run
  `alloy-serve --vault <path> --mark-private-conversations`, which reports what it
  would mark and changes nothing until you add `--write`.
- **Switching a conversation to a cloud model asks first.** The next turn replays
  everything said so far to the new provider, so moving off a local model is a
  disclosure — of your own messages, not just anything a tool read. Alloy now
  names the provider that would receive it and lets you cancel. Staying local, or
  staying with the same provider, says nothing.
- **The seven built-in skills work again.** `note-query`, `save-memory`,
  `read-url`, `note-capture`, `note-linker`, `summarize-note`, and
  `create-scheduled-task` were offered to the model but could not run, so it
  reported them missing and improvised. They now load, and a skill you write in
  your vault still overrides the built-in one of the same name.
- **Notes folders work with Claude and Codex.** Both were told about the folders
  but reached for a shell to find them, which cannot see them, and concluded your
  notes were unavailable.
- Sub-agents can no longer be used to reach folders their parent is not allowed
  to read.

## 0.4.33

- **Share a published folder with cloud models.** A read-only directory can now
  be marked `audience: all`, so every model can read it instead of local ones
  only — useful when part of your notes is already public. A shared folder may
  sit inside a local-only one: the narrower entry wins, so `~/Notes` stays
  private while `~/Notes/Public` is shared, with no exclusion list to maintain.
  Directories are local-only unless you say otherwise, and everything stays
  read-only. Existing config is unchanged — add `audience: all` to opt in.

## 0.4.32

- **Tasks use the same deletion flow as everything else.** The redundant Delete
  button and its second confirmation pattern are gone from the task header.
  Delete tasks from the timeline menu, just like conversations and notes; the
  task header now stays focused on Run now and Enable or Disable.

## 0.4.31

- **Fixed automatic updates switching themselves off.** A Mac set to update
  when idle would install 0.4.29 or 0.4.30 and come back with the setting off,
  because it moved to a new home during that update and the old value was left
  behind. The preference now carries across. If yours turned itself off, switch
  it back on once and it will stay.
- **You can confirm it is checking.** Each hourly check now records the result,
  so `~/Library/Logs/Alloy` shows whether a machine is up to date, waiting for
  work to finish, or failing to download.

## 0.4.30

- **Money stops turning into broken math.** An answer containing a price range
  like `$500K–$2M` was read as a math formula, so part of the sentence rendered
  as a red `ParseError` and the rest was struck through. Currency ranges are now
  left alone, whether or not the model escapes the dollar signs, while real math
  such as `$10^3$` still renders. Affected conversations look right on reload —
  nothing that was saved needs fixing.

## 0.4.29

- **Automatic updates now actually happen on an always-on Mac.** The check ran
  in the app window, and macOS slows timers in a window that is never in front —
  the exact machine this feature is for — so it could drift or stall. It now runs
  in the app itself, checks hourly instead of every six hours, and starts within
  seconds of switching the setting on rather than waiting out the interval. It
  still restarts only when no conversation or scheduled task is running.
- **You can see what the updater decided.** Every check writes a line to
  `~/Library/Logs/Alloy`, so "it hasn't updated" has an answer: up to date,
  waiting for the machine to go quiet, or a failed download.

## 0.4.28

- **`memory.md` can no longer be destroyed by a careless rewrite.** It is
  injected into every prompt and hand-curated, but was saved with a plain
  overwrite — so a model that summarised it, or stopped generating halfway,
  silently replaced it with less, and nothing in the vault could restore it.
  Alloy now keeps the last ten versions in `.memory-backups/`, replaces the file
  atomically, and refuses a write that would empty it or cut it in half unless
  that turn actually read what it was replacing. Ordinary notes are unchanged.
- **Long titles stay inside their card.** A conversation titled with a bare URL
  ran past the edge of the sidebar; it now wraps.
- **Logs name the running version correctly.** The new log file reported the
  internal library version instead of the app's.

## 0.4.27

- **Scheduled tasks get room to finish.** A cron run was held to the same limits
  as a chat message someone is waiting on — 10 tool rounds, 3 web searches, an
  8k-token reply — so a thorough overnight job could be cut short for no reason.
  Unattended runs now get roughly triple that, and **Run now** behaves
  identically. Tune it with `taskExecution` in `config.yaml`, or per task with an
  `execution:` block. Interactive chat is unchanged.
- **Alloy keeps logs that explain what happened.** Launched from Finder, it
  wrote its diagnostics nowhere at all, so anything that went wrong in a real
  install left no trace. It now keeps a week of daily logs in
  `~/Library/Logs/Alloy`, with one line per turn: model, tool calls, stop reason,
  answer length, tokens, and duration — plus why a turn had to conclude early.
  These sit next to a private vault, so they record **metadata only**: never your
  messages, prompts, tool results, note contents, URLs, or keys.
- **An always-on Mac can update itself.** The automatic-update setting only
  acted at launch, which a machine that never restarts doesn't have. It now
  checks periodically and restarts to apply an update only when no conversation
  or scheduled task is running — rechecking right before the restart, so work
  that starts mid-download is never interrupted. Still per-machine, still off
  unless you turn it on.

## 0.4.26

- **Long tool-using turns now end with an answer.** If a model was still calling
  tools after ten rounds, Alloy stopped the loop but could save its latest
  progress narration — such as “Reading the most promising ones now” — as an
  ordinary finished answer. Alloy now makes one final tool-free call and clearly
  labels the result as based on the evidence gathered before the safety limit.
  If the model still cannot produce an answer, the turn fails visibly instead.

## 0.4.25

- **The sidebar handles a real vault.** On ~1,300 conversations it rendered
  every row: 13,065 DOM nodes, a one-second load, and a 284ms stall while
  typing. Only the visible rows are built now — 24 instead of 1,302 — taking
  load to 412ms and conversation switching from 80–206ms to 17–44ms. Search and
  filtering still run over everything; short lists keep their reorder animation.
- **A turn can no longer blow past the model's context window.** One research
  turn built a 560,157-token prompt for a 262,144-token model and came back as
  an error after minutes of work, with no answer. Turns are now measured as they
  gather, against the real window, and stop while there is still room to write a
  conclusion. If a turn genuinely cannot fit, it says so immediately instead of
  waiting for the provider to reject it.
- **Answers that were cut short now say so.** A turn stopped by its context
  limit, or by the model's maximum reply length, used to be presented as a
  finished answer — in one 10-minute run, 27,000 characters ending mid-word. Both
  now carry a short note explaining what happened, in the app and in the
  generated Markdown.
- **Repeated work is skipped.** A model that asks for the same page, file, or
  search twice in one turn is pointed back at the result it already has instead
  of fetching it again.
- **Reading a web page returns the article, not the HTML.** `web_fetch` extracts
  readable content as Markdown — titles, authors and dates included — rather than
  handing the model raw markup. Long pages can be read in parts.
- **A dropped connection is no longer saved as an answer.** If a response stops
  arriving partway, the turn now fails with the real cause instead of storing the
  half-written text as if the model had finished. Slow local models are no longer
  cut off at three minutes; only a genuinely stalled connection is.
- **Local models show their context limits.** Alloy was only reading the field
  OpenRouter uses, so every oMLX model appeared to have no known limit. The usage
  chip now works for them, and compaction can size itself correctly.
- **The context chip shows the limit that applies.** It divided by the model's
  full window, so it read "18.0K / 262.1K" and looked calm while older turns were
  already being summarised. It now counts against the point where that starts.

## 0.4.24

- **Fixed failed turns disappearing when you send again.** Saving a
  conversation dropped messages with no text, which is exactly what a failed
  turn looks like — so the next message silently deleted the previous failure
  and the tool calls you watched run. Messages carrying an error, tool history,
  or sub-agent output are now kept.

## 0.4.23

- **Conversation dictation is now manual on both ends.** The microphone is a
  start/stop toggle and holding Space is push-to-talk, so automatic endpoint
  detection can no longer cut you off mid-sentence and send a partial thought.
  Riff keeps its continuous dictation.
- **Turns that fail now say so.** A model turn that ends without an answer is
  recorded as a failure on the assistant message — keeping its tool history and
  the real upstream cause — and shown in the conversation, instead of being
  saved as an empty reply that made a finished turn look like it was still
  running. The backend writes that record atomically and the app no longer
  overwrites it.
- **Tool-using turns are much more likely to produce an answer.** When a turn
  ends without prose, Alloy now tells the model its tool phase is over rather
  than only withholding tools — which several models ignore, emitting another
  tool call and no text. In testing this turned blank responses into usable
  answers on Claude, Gemini, and local MLX models, with no loss of accuracy
  when the tool results were already sufficient.

## 0.4.22

- **Model output now reads like a document.** Conversations use a centered
  reading column, compact user bubbles, borderless assistant responses, refined
  heading rhythm, and cleaner rule-based tables. Wide tables scroll locally on
  mobile instead of crushing words or widening the conversation.
- **LaTeX renders with complete typography.** Standard `\\(...\\)` and
  `\\[...\\]` delimiters work in historical and future messages, while the
  KaTeX stylesheet and fonts restore proper radicals, fractions, spacing, and
  mobile-safe display equations.
- **Fixed-width content now uses self-hosted Geist Mono** consistently across
  code, diagrams, diffs, model IDs, paths, and diagnostics, with programming
  ligatures disabled where literal source fidelity matters.

## 0.4.21

- **Scheduled-task models can now be changed directly.** Task details use the
  same searchable model picker as the conversation composer, and selections are
  saved immediately without altering the schedule or run history.
- **Task email delivery now has an On/Off switch**, with a mobile-sized touch
  target and immediate persistence.
- Failure messages, schedules, run output, prompts, and other informational task
  details are now selectable for copying into diagnostics or follow-up chats.

## 0.4.20

- **Conversations now support mobile-first voice input.** Tap the microphone for
  one-shot speech that sends when Soniox detects the endpoint, or hold it for
  push-to-talk and release to send. Voice creates textual turns only, combines
  with existing composer text, and retains the transcript if submission fails.
- Riff keeps its existing continuous dictation behavior while sharing the same
  accessible microphone control. Push-to-talk also preserves the last partial
  transcript when Soniox finishes with an empty terminal packet.
- Added clear macOS permission descriptions for microphone and configured local
  network access. Mobile voice interactions now run in both Chromium and an
  iPhone-sized WebKit smoke lane.

## 0.4.19

- **Synced vaults now have one scheduled-task runner.** Settings assigns a shared
  `scheduledTaskRunner` hostname, non-owner Alloy servers stand down, and a
  host-local vault lock prevents production and development processes on the
  owner machine from executing the same cron occurrence. Manual **Run now**
  remains available everywhere.
- **Scheduled tasks recover from transient local-network failures.** HTTP model
  calls retry only pre-response DNS/connect failures after 15 and 60 seconds,
  always using the same model and endpoint. Interactive chats, tools, HTTP
  responses, and CLI providers are never replayed.
- Task history and notification emails identify the Alloy runner. Successful
  recovery records its connection retry count; exhausted retries remain visible
  as a single actionable failure in Alloy and email.

## 0.4.18

- **New mobile conversations survive an iOS-style process reload.** If Alloy is
  backgrounded before the first message creates a vault file, it reconstructs
  the selected draft on return and sends normally. The composer also keeps its
  text whenever a submission cannot be accepted instead of clearing silently.
- Removed the nonfunctional **Compact now** action until the server-backed manual
  compaction flow is implemented.

## 0.4.17

- **Model choices are available immediately after startup.** Alloy now keeps the
  last successful model catalog per vault, renders it while live discovery
  refreshes in the background, and shows an honest loading state the first time
  a vault has no cached catalog.
- **Task-failure emails are ready to copy into feedback.** Each alert contains a
  selectable plaintext report with task ID, model, timestamp, error, and a
  bounded copy of the model's invalid response, plus a link for opening an Alloy
  GitHub issue after reviewing the report for private details.

## 0.4.16

- **Model favorites are simple again.** Stars now toggle only favorite status;
  they can no longer unexpectedly promote a model to the default. The configured
  default stays fixed above a divider with its own marker, while a separate
  **Set default** row action appears on hover and remains visible on touch
  devices. Default and favorite status are persisted independently.
- **Scheduled-task failures are no longer silent.** The latest failed run gets a
  persistent red sidebar state and a prominent error in task details. Tasks with
  `email: true` send a distinct failure alert on the first error in a consecutive
  failure streak, while deliberate skips remain silent and repeated failures do
  not spam the inbox.

## 0.4.15

- **Your configured default model is now authoritative.** New conversations,
  riffs, and other default-seeded work use `defaultModel` whenever it is
  available, falling back deterministically (first reachable favorite in config
  order, then the catalog) instead of picking a random favorite every time.
- **Three-state model star.** Clicking a model's star in the picker cycles
  hollow → yellow favorite → red default → hollow. There is at most one red
  default; promoting a new one demotes the previous default to a favorite. The
  open picker keeps rows in place while you cycle — fully unstarred models drop
  off on the next open.
- **Codex subscription conversations get real titles.** Title generation now
  uses each provider's own model (Codex uses your account default) instead of
  sending an Anthropic id to the Codex CLI and silently falling back to the
  first 50 characters of your message.
- **Immediate "Preparing images…" feedback.** Sending a message with photo
  attachments shows a progress indicator while they are persisted, instead of
  looking ignored for several seconds; messages sent during preparation queue
  safely.
- **Sidebar `+` creates a conversation in one click.** New riff moved to an
  adjacent overflow menu; on mobile the creation controls live in the header
  with full-size touch targets and search gets its own row.
- **Find-in-conversation is legible in dark mode**, including match highlights.
- Custom oMLX providers (e.g. a second machine) are searchable as "oMLX" in the
  model picker.

## 0.4.14

- **Codex subscription mode now has full interactive parity.** Responses stream
  token-by-token, Stop cancels active turns while preserving partial output,
  image attachments are sent as data URLs, and Codex can use Alloy's scoped
  tools through MCP. Native Codex command, file-change, dynamic-tool, and web
  activity also appears in the conversation.
- **Fixed missing and malformed tool pills.** Tool calls render as soon as they
  begin and persist after reload. Codex web-search pills update in place when the
  CLI supplies the real query, instead of showing duplicate `Searched ""`
  indicators.
- **Fixed run-together Codex prose.** Commentary and final-answer app-server
  messages now retain a paragraph boundary instead of being persisted as text
  such as `input.That confirms`.
- **Sidebar search stays responsive on large vaults.** Typing no longer
  reconciles thousands of timeline rows before the existing search debounce.
- Shared item-header and composer controls now use the same accessible React Aria
  button foundation across chats, notes, tasks, and riffs, without an intentional
  visual redesign.

## 0.4.13

- **Release infrastructure maintenance.** Alloy's GitHub Actions now run on
  Node 24-compatible action versions. This release validates the complete
  build, signing, notarization, publication, and updater pipeline; there are no
  application behavior changes from 0.4.12.

## 0.4.12

- **Fixed conversations reloading and jumping to the bottom when Alloy regains
  focus.** Equal YAML timestamps were parsed into separate objects and mistaken
  for an external file edit, causing the open transcript to be discarded and
  loaded again on every focus.
- **Full-text search now shows matching context and searches every content
  type.** Broad conversation matches can no longer prevent matching notes or
  riffs from appearing, and late responses from an older query cannot leak into
  newer results.

## 0.4.11

- **Search now finds text inside conversations, notes, and riffs.** Full-text
  search runs against the vault on the server instead of depending on which
  documents happen to be loaded in the client. Previously, conversation body
  matches usually appeared only after opening that conversation.
- **Reduced startup data transfer.** Alloy no longer loads every note body just
  to support sidebar search; note contents continue to load on demand when a
  note is opened.

## 0.4.10

- **Fixed the app appearing to refresh itself on desktop.** Alloy re-checks the
  vault whenever its window regains focus; that check rebuilt the sidebar every
  time, even when nothing had changed. It now leaves things alone unless
  something actually changed.
- **Alloy reopens the conversation you were last reading.** Your place was stored
  in a way that iOS discards when it evicts a backgrounded tab, and that a
  desktop restart clears — so it was lost exactly when it mattered.
- **Fixed links that open native apps leaving a stray blank tab.** Tapping an
  Apple Music (or similar) link handed off to the app from a popup tab rather
  than from Alloy, stranding it behind the app. Middle-click and
  modifier-click on links work again too.

## 0.4.9

- **Phones now use the mobile layout in landscape.** A phone turned sideways is
  wider than the old breakpoint, so it was being served the desktop layout on a
  viewport half the usual height. Large tablets and resized desktop windows are
  unaffected.
- **Fixed the composer taking over the screen in landscape.** Its height limit
  was a fixed size that happened to be about half a sideways phone screen, and an
  empty composer could stay stuck at the height it had before you rotated.
- **Fixed scrolling breaking after rotating the device.** Alloy measured the
  screen once, as the rotation began, and iOS reports its final size only after
  the animation finishes — so the app could keep sizing itself to the previous
  orientation.

## 0.4.8

- **Clear error when Alloy's network port is busy.** Sharing on the network needs
  a fixed port, so if another copy of Alloy still holds it — closing the window
  doesn't quit the app, and an update relaunch can leave the old process running
  — startup failed and was misreported as a broken vault, wiping your saved
  vault path. It now names the port, explains the likely cause, and tells you how
  to fix it.

## 0.4.7

- **Fixed Alloy forgetting your vault after a restart.** If the vault couldn't be
  opened at startup — a synced folder not mounted yet, a permissions problem, an
  unparseable config — Alloy erased the saved path and dropped you on the setup
  screen with a cryptic "The string did not match the expected pattern". It now
  keeps the vault, says what actually went wrong, and offers a retry.
- **The desktop app now logs.** It never installed a log subscriber, so failures
  in the embedded server produced no output anywhere, on stdout or otherwise.
  Launch the binary directly to read it; set `ALLOY_LOG=debug` for more.
- **New: install updates automatically** (Settings → Updates). Off by default and
  per-machine, so an always-on Mac sharing Alloy on the network can update itself
  without screen sharing in, while your laptop stays untouched. Updates only ever
  install at startup, never mid-session.

## 0.4.6

- **Codex can now use Alloy's tools.** The `codex-cli` provider reaches the same
  tool parity as Claude — reading notes, searching the vault, and everything else
  — over the MCP bridge both subscription providers now share.
- **The app no longer silently goes stale.** The file watcher only received
  events while connected and nothing was replayed for the gap, so anything that
  changed while the connection was down (routine on mobile: screen lock, app
  switch) was lost until a manual reload. Alloy now catches up on reconnect and
  when you return to it.
- **The model picker no longer hides behind the keyboard on mobile.** Opening it
  raised the software keyboard, which moved the composer out from under the
  already-positioned popover, leaving just the search box visible.
- **Images can no longer be attached to models that can't read them.** Codex is
  text-only, so attachments were dropped in silence and it answered as though
  nothing had been sent. Attaching is now blocked up front, with a warning if the
  model is switched while images are pending.

## 0.4.5

- **Camera photos are no longer stored rotated 90°.** Phones store portrait
  shots as landscape pixels plus an EXIF orientation tag that viewers apply on
  display. Alloy's image downscaler ignored that tag and then dropped it when
  re-encoding, so any photo larger than 1568px was saved sideways — in the
  composer, in the message, and for vision models, which were quietly reading a
  rotated image. The rotation is now baked into the pixels before resizing.
  Smaller images are still stored untouched, with their EXIF intact.

## 0.4.4

- **Much faster startup, especially on mobile.** Model discovery no longer
  blocks the first paint. On a large vault this cut time-to-usable from ~7s to
  ~0.5s; the model picker fills in on its own a moment later.
- **Model discovery results are cached even when a provider is down.**
  Previously a single unreachable provider (a sleeping local MLX box, say)
  disabled caching entirely, so every launch and every app-switch re-spawned the
  Claude and Codex CLIs and waited on connect timeouts. Partial results are now
  cached for a minute, so an offline provider still recovers quickly.
- **A hiccup in model discovery no longer claims the vault has no provider.**
  Whether providers exist is read from `config.yaml` rather than inferred from
  the live model list, and a transient empty result no longer blanks the model
  picker.
- Settings now shows the running Alloy version.

## 0.4.3

- Fixed unreadable syntax highlighting in dark-mode Markdown code blocks by
  replacing the light-only highlight.js palette with theme-aware semantic
  colors. Code surfaces, language labels, and copy controls now adapt to dark
  mode as well.
- Added desktop and mobile smoke coverage that enforces WCAG AA contrast for
  representative syntax tokens in dark mode.

## 0.4.2

- **Breaking: `config.yaml` version 2.** Subscription providers now use the
  unified `{ kind: cli, adapter: claude | codex }` shape. The old `cli_claude`
  and `cli_codex` kinds fail with migration guidance. Local trust is also
  explicit: only `local: true` on a private-network OpenAI-compatible endpoint
  grants the Local badge and private-directory access; CLI adapters are always
  cloud.
- **Live subscription model discovery.** Claude uses the structured catalog
  behind its `/model` picker, including account/policy filtering, resolved model
  names, and 1M context variants. Codex uses its authenticated app-server model
  catalog, identifies the current default, and exposes exact selectable models.
- Model search now includes provider names and badges, so searches such as
  `openai` find Codex subscription models and `anthropic` find Claude models.
- Claude subscription responses now expose extended thinking when the model uses
  it. Also fixed thinking-chevron alignment and prevented reasoning narration
  from leaking into generated conversation titles.
- Added a reproducible desktop/mobile seeded-vault Playwright smoke suite,
  independent Rust checks in CI, and a single `npm run verify` gate covering
  typecheck, lint, unit tests, Rust tests, and the production web build.

## 0.4.1

- **Conversation-list actions on mobile.** Each item in the sidebar now has a
  “⋯” button, and you can long-press an item, to open its actions (Rename /
  Delete / Reveal / Edit) — previously reachable only by right-click, which
  touch devices (especially iOS) can't do.
- **Codex subscription mode.** Use Codex billed against your ChatGPT/Codex
  subscription by adding a `cli_codex` provider (shells out to the `codex` CLI,
  `codex login` required). The picker shows a single Codex model that uses your
  plan's default. Text-only for now: it answers prompts in a read-only sandbox
  but doesn't use Alloy's built-in tools, and prompts go to OpenAI so it's
  treated as cloud.
- The reasoning ("Thinking…") disclosure and icon-button tooltips now use the
  accessible React Aria foundation, with proper keyboard and ARIA behavior.
- Under the hood: `config.yaml` parsing is consolidated in the Rust backend (one
  source of truth), and a model's on-device "local" badge now uses the same rule
  as private-directory access so the two can't disagree.
- Fixed the mobile composer collapsing to three rows — unusable with the
  keyboard up — after the model-picker rebuild.

## 0.4.0

- **Breaking: new `config.yaml` format.** All models are now configured under a
  single `providers:` list with camelCase keys; the old per-vendor `*_API_KEY`
  flat keys are gone. Cloud models are reached through OpenRouter, on-device
  models through an OpenAI-compatible endpoint marked `local: true` (prompts stay
  on your machine/LAN), and your Claude Pro/Max subscription through a
  `cli_claude` provider. There is no automatic migration — a pre-0.4 config is
  rejected at startup with a message showing the new shape. Update your
  `config.yaml` (keep a backup) before launching.
- **Dark mode**, with a Light / Dark / System setting under Settings → Appearance
  that follows your OS by default. Every surface is theme-aware.
- **Rebuilt model picker**: click to open a popover with the search field inside,
  full keyboard navigation, and per-row favorite stars.
- The sidebar type filter is now a row of tabs (All / Chats / Notes / Tasks /
  Riffs), and there's a **settings gear** in the header (Settings was previously
  only reachable via ⌘,).
- Removed the Ollama integration; connect a local model server (oMLX or any other)
  as a standard OpenAI-compatible endpoint instead.
- Under the hood: the UI now sits on an accessible component foundation (React
  Aria) with a semantic design-token system, improving focus handling, keyboard
  support, and consistency.

## 0.3.18

- Make the sidebar easier to scan: local-model conversations carry a `Local`
  badge, tasks carry a `Task` badge, and local tasks show both. Tasks now also
  display their configured model beside the date. Redundant colored edge rails
  were removed so overlapping labels stay unambiguous.

## 0.3.17

- Replace triggers with Scheduled Tasks: use five-field cron schedules with an
  explicit timezone, run tasks immediately from the UI, and optionally gate
  delivery on a model-evaluated condition. Missed schedules catch up once after
  downtime without replaying the full backlog.
- Show live model thinking when a provider supplies it (including oMLX reasoning
  and Claude CLI thinking). Thinking is collapsible, bounded, reconnectable while
  active, and never written to conversation files or included when copying the
  answer. Models without exposed reasoning still show a live thinking timer.
- Remove the unused Background mode and simplify the app around conversations,
  notes, riffs, and scheduled tasks.
- Fix development/server compilation when the production `dist-web` asset folder
  has not been built yet.

## 0.3.16

- Local models now treat a configured private vault (e.g. your Obsidian notes)
  as your primary knowledge base instead of the app's own `notes/` folder, so
  "any notes about X?" searches the right place. `privateReadOnlyDirs` entries
  take an optional `description` to label what each mount holds. Cloud models are
  unaffected and still never see these directories.

## 0.3.15

- Fix agents choking on large note vaults: `list_directory` and `search_directory`
  now return small, most-recent-first pages (with limit/offset paging) instead of
  dumping thousands of entries — a big directory used to produce a result too
  large for the model, taking many minutes. `list_directory` can list recursively;
  `read_file` is capped so one huge file can't flood the context.
- `search_directory` gains a fuzzy option (match all query words anywhere, in any
  order) and now scans the whole vault so a rare term in an old note is found.
- Private read-only mounts support `excludeDirs` in config.yaml, so e.g. a nested
  Alloy vault is kept out of your Obsidian-vault searches.

## 0.3.14

- Much faster startup, especially on mobile: the conversation list now loads
  metadata only (one batched read) instead of parsing every conversation's full
  history up front. A conversation's messages load when you open it.
- Local oMLX models get far better prompt-cache reuse: the system
  prompt no longer leads with a per-second timestamp (which changed every turn),
  so cached prefixes actually stick.
- Assistant replies now show how long they took, next to the token count.
- Queued messages: the text is selectable/copiable, and several messages queued
  while a reply is streaming are sent as one combined follow-up (one reply, not
  one per line). A queued message no longer briefly disappears before its reply.
- Upstream request failures now show the real cause (e.g. "Connection refused")
  instead of a generic "error sending request" message, and errors are copiable.

## 0.3.13

- Add local MLX support: point Alloy at an on-device or LAN MLX server (e.g.
  oMLX or `mlx_lm.server`) with a `providers:` block in `config.yaml` — its
  models are discovered automatically and show up in the picker.
- The model picker now tags each model with its provider (OR, MLX, ANT, …) and
  marks on-device models with a green padlock, so it's clear when your prompts
  stay off the cloud. Claude subscription models drop the "(subscription)"
  suffix (the ANT tag already says it).
- Chat errors now have a copy button to grab the full message for debugging.

## 0.3.12

- Add `/skill_name` slash commands: type `/` in the composer to pick a skill
  from an autocomplete menu and run it directly on your message (works across
  all models, including Claude subscription).
- Fix your vault's own skills not appearing (only the built-in ones showed).
- Stop long model names like "Claude Opus (subscription)" from shrinking the
  message box.

## 0.3.11

- Claude subscription models now use the same built-in tools as every other
  provider — web search, reading/writing vault files, notes, and skills — instead
  of Claude Code's own tools. Tool activity shows as the usual pills.
- Fix subscription mode failing to start in the installed app with a "claude not
  on PATH" error: Alloy now finds the `claude` binary in its standard install
  locations even when launched from Finder/Dock (which don't inherit your shell
  PATH). You can still pin it with `CLAUDE_CODE_PATH` in `config.yaml`.

## 0.3.10

- Add a Claude subscription provider: pick Claude Opus/Sonnet/Haiku billed
  against your Claude Pro/Max subscription (via the Claude Code CLI) instead of
  API credits. Enable it with `CLAUDE_SUBSCRIPTION: true` in `config.yaml` —
  requires the `claude` CLI installed and logged in to your subscription.
- These subscription models can use Claude Code's read-only and web tools —
  web search/fetch and reading your vault notes — surfaced as the same tool
  pills as other providers. Editing files and running shell commands are not
  permitted.

## 0.3.9

- Fix interrupting a response (pressing escape, or a mid-turn error) discarding
  the whole turn — including web searches that had already run — and leaving the
  message with no reply. The turn is now kept with whatever it produced.

## 0.3.8

- Fix assistant responses that used tools sometimes saving with blank content:
  the text streamed live but the persisted message came out empty. The saved
  text now matches exactly what was shown.
- Web searches beyond the per-response cap of 3 no longer appear as empty
  search pills in the transcript.

## 0.3.7

- Cap web searches at 3 per response: the model was firing far more web
  searches than questions warranted. After the third, it answers from the
  results it already has instead of searching again.

## 0.3.6

- Fix find-in-page (Cmd+F): the find bar had been hidden behind the
  conversation header since 0.3.1, so it never appeared. It now shows just
  below the header, with the active match highlighted distinctly from the rest.
- Add Cmd+G / Cmd+Shift+G to jump to the next / previous match while finding.
- Downscale oversized image uploads when saving them (max 1568px on the longest
  side), keeping the vault and the payloads sent to models smaller.

## 0.3.5

- Add automatic compaction for long conversations: older turns are folded into
  a running summary so the context sent to the model (and its cost) stays
  bounded. The full history is always kept and shown.
- Fix tool-use pills disappearing after a conversation reloads — tool calls are
  now persisted with the assistant message instead of only shown live.

## 0.3.4

- Fix background mode failing with "does not support chat": embedding-only
  local models are no longer offered as chat models, and a
  conversation left pointing at an unavailable model is healed to a valid one
  on load.
- Fix a spurious "defaultModel isn't available" error on startup: a transient
  model-list fetch failure no longer gets cached and degrade the app for an
  hour.

## 0.3.3

Maintenance release to verify the auto-updater fixed in 0.3.2 works end to end
(detect → download → install → relaunch). No user-facing changes.

## 0.3.2

Fixes the in-app auto-updater, which was silently broken in 0.3.0 and 0.3.1 —
the bundled app never detected or applied updates.

⚠️ If you're on 0.3.0 or 0.3.1, you must update to 0.3.2 **manually this one
time**: download the app below and install over your current copy. Those
versions can't auto-update themselves. Once you're on 0.3.2, auto-updates work
normally again.

- Fix the auto-updater: the updater and process plugin shims were stubbed out
  for the bundled app once the build was unified in 0.3.0, so update checks
  always returned "none" and installs couldn't relaunch the app.
- Fix new conversations bouncing to the background view after the first reply.

## 0.3.1

- Notes: read-only viewer, external-editor editing, and full-text search.
