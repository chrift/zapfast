# ZapFast agent guide

ZapFast is a small native WhatsApp client built with Rust, egui, and
[whatsapp-rust](https://github.com/oxidezap/whatsapp-rust). This is a private
fork for the maintainer's own use. Keep this file focused on product safety,
privacy, architecture, and local development. Repository hosting, contribution,
release, packaging, and distribution workflows are intentionally out of scope.

## Product boundaries

- Keep ZapFast a small native client. No browser engine, telemetry, hosted
  backend, or ZapFast-operated account system.
- WhatsApp only. Do not add other networks, protocol bridges, or a second
  messaging protocol.
- No automation. ZapFast is for a person reading and writing their own chats.
  Do not add bots, scheduled/bulk/automatic replies, or an MCP, API, command-line,
  plugin, or scripting interface that lets another program read, export, or send
  messages. Opening a chat for the person from a link or `zapfast <number>` is
  allowed because it does not send anything.
- The in-app conversation assistant is a narrow approved exception. A
  user-initiated turn may read bounded text from the selected account and
  conversation and send it to the selected local Ollama or cloud Codex provider.
  Both providers remain supported and the user chooses between them. This does
  not authorize public programmatic access, cross-chat access, background
  monitoring, or automatic WhatsApp sends. Provider/model preferences may be
  saved. Development and tests use synthetic data only.
- The WhatsApp protocol belongs in whatsapp-rust. Do not reimplement protocol
  behavior here or advertise a capability merely because a protobuf field exists.
- Do not copy dependency source into this repository. Git dependencies and
  patches must use the maintainer-controlled `github.com/crmne/` forks or an
  explicitly approved `github.com/oxidezap/whatsapp-rust` commit; the dependency
  source check enforces this.
- Prefer a good default to another setting. Do not add a preference for every
  behavior without the maintainer asking for one.
- Keep changes focused. Do not turn a task into an adjacent feature or general
  refactor, and preserve existing behavior unless the task changes it.
- A current limitation is not necessarily a product exclusion. Check these
  boundaries, the current implementation, and the reported version before
  declaring something out of scope.

## Privacy and safety

- The user's archive is personal data. Never read message bodies, contacts,
  phone numbers, or other user content from `archive.db`, exported logs, caches,
  or captures. Schema, column existence, and row counts are safe. If content is
  needed for diagnosis, give the user a query or command to run and ask them to
  report the bounded result.
- Never log message contents, phone numbers, keys, QR payloads, invite links,
  provider credentials, or assistant context. Diagnostic dumps are opt-in and
  must stay outside the repository.
- Tests and demos use fixtures, mock credentials, and synthetic conversations.
  Never add a real archive, session database, recording, screenshot, or captured
  payload to the repository.
- Preserve the local archive. A locked or missing SQLCipher key must stop the
  operation; never fall back to a new or disposable archive.
- Keep every asynchronous result and callback bound to its originating account,
  chat, message, and generation. Stale work must not mutate a newly selected
  account, chat, or view.

## Core architecture

- `src/ui/` draws views and emits `model::Action`s. `src/app.rs` applies actions
  after the frame. A view may mutate only its own transient fields, such as
  composer/search text and local flags; it must not mutate application state.
- `src/model.rs` contains ZapFast's types. Views never handle WhatsApp protobufs.
  The worker translates protocol values in `classify()` and
  `parse_conversation()`.
- `src/backend.rs` is the UI-side handle to a Tokio runtime on its own thread;
  `src/backend/worker.rs` runs there. The sides communicate only with `Command`
  and `Event`, and every event wakes the window through `Waker`.
- Each linked account owns its own `Account`, `Backend`, `Worker`, session,
  encrypted archive, cache, media, avatars, and keyring entry. `ChatId` is unique
  only within an account. Any notification, tray action, search result, download,
  assistant lookup, call, or deferred callback that identifies a chat must also
  retain its `AccountId`.
- Events for an account that is not on screen are applied with
  `App::events_hidden`. They may update only that account; they must not alter the
  visible composer, dialogs, playback, selection, or read state. A remembered
  chat in a hidden account is not being read and sends no receipt.
- Process-wide settings such as proxy and download folder are propagated to
  every backend. Account-specific state never crosses account directories.
- Chat ids stored by the app are canonical strings. Anything arriving as a
  `Jid` goes through `Worker::canonical`; privacy ids are filed under the phone
  number once their mapping is known.

## Archive and synchronization

- `src/archive.rs` owns chats, messages, contacts, protocol mappings, pending
  operations, and raw message protobufs. Raw protobufs are retained because
  attachment keys and later protocol operations depend on them.
- `src/archive/encryption.rs` opens the archive with SQLCipher and a random OS
  keyring key. Plaintext migration checkpoints the WAL, verifies an encrypted
  staging database, and only then replaces the source atomically.
- History chunks and queued runtime events commit in batches through
  `Archive::begin_batch`. Nested work uses `archive::Batch` savepoints, never an
  unchecked transaction on the worker connection. Avoid per-message commits and
  queries that scan an expanding unread/history window.
- History replay must be monotonic. It must not restore locally deleted content,
  replace a newer edit or vote with an older snapshot, erase order metadata, or
  regress a receipt. Preserve pending requests and barriers across reconnects.
- On-demand history pages the archive first and asks the phone only after local
  exhaustion. Empty chats may need a present-time request with an empty message
  id. `HistorySyncMsg.msg_order_id` breaks timestamp ties and must survive replay.
- Group receipts represent the least advanced saved recipient. Never promote a
  group from one member's receipt, apply a receipt to earlier messages, or infer
  an old audience from current membership. Map receipts for an edit's stanza id
  back through `edit_ids` without inventing an audience.
- Private read-state writes share the `regular_low` app-state queue and its
  backoff. Pending positions remain archived until acknowledged; whatsapp-rust
  owns snapshot recovery and conflict resolution.

## Feature invariants

### Conversation assistant

- Assistant context is bounded to the selected account and selected chat. A
  chat/account change or app lock clears the in-memory discussion and invalidates
  in-flight work.
- Local Ollama and cloud Codex are explicit user choices. Clearly disclose cloud
  use before sending content; never silently fall back between providers.
- Assistant tools may search or read bounded context only through the app's
  account-scoped interface. They may not access arbitrary files, external MCP
  servers, shell commands, other chats, or WhatsApp send actions.
- Assistant text is advice for the user. It never enters the composer or sends a
  WhatsApp message without a separate manual user action.

### Messages and interactive content

- Individual **Delete for me** uses `Command::DeleteLocal` and
  `chat_actions().delete_message_for_me`. Remove the archive copy only after
  WhatsApp accepts the request. Retain pending requests and deletion barriers so
  reconnects retry uncertain sends and history cannot restore deleted content.
- Favorite chats synchronize as the phone's complete ordered `favorites`
  app-state list. Do not write until the phone snapshot is known; replay queued
  local changes on top. Channels cannot be favorites, and global pins remain
  first in every filter.
- Interactive messages are parsed in `backend/worker/interactive.rs`. UI actions
  carry the archived message id and visible indices, not protocol ids.
  `interactive/replies.rs` re-resolves the original protobuf. Only supported
  quick replies and single-select lists send; copy-code remains local. Never send
  arbitrary flow JSON or fall back to a visible label as plain text. Preserve
  carousel image paths and edits in archive backfills.
- Motion photos archive an associated child video in `motion_clips`, keyed by
  chat, photo id, and sender. The clip is not an independent message and only the
  photo's sender can supply it.
- Mention-everyone uses visible `@all` plus bit 1 of
  `ContextInfo.non_jid_mentions`; the stored id is `mention-all`. Localized words
  are composer aliases only. Forwarding and quoting clear the bit, and a plain
  `@all` without it stays ordinary text.

### Groups

- Group metadata requests are paced by `pump_group_info`; failures back off and
  permanent authorization/not-found errors stop retrying. Generation counters
  prevent an old metadata response from undoing an accepted rename, membership,
  or permission change.
- The UI and worker both enforce `Chat::can_add_members`,
  `can_share_invite_link`, and `can_manage_group`. File only changes WhatsApp
  accepted. Invite links are secret, never logged or stored, and live only while
  the relevant panel is open.
- Group creation and member changes report partial failures by person. A 409
  means already present; privacy and recently-left failures remain failures.

### Calls

- Call signaling, encryption, relay transport, and codecs come from
  whatsapp-rust's `voip` feature. `src/calls.rs` is the local phase machine and
  must not infer an answered call from relay availability alone.
- A local call starts in `Placing` under a new generation. Every failure or
  cancellation completes that generation, and hanging up while placing keeps a
  late offer from resurrecting the call. `backend/worker/calls.rs` owns at most
  one call per account; `app/calls.rs` owns at most one visible call across all
  accounts and routes actions back to its account.
- Audio devices are opened through fastframe-audio. Keep the playback-to-AEC
  reference non-blocking and allocation-free on the audio thread; microphone
  delivery drops the oldest queued frame instead of accumulating latency.
  Diagnostic audio/video dumps remain explicit environment-variable opt-ins and
  outside the repository.
- Group-call availability is read through `calls::group_calls_enabled()` so tests
  can override it. Keep disabled-state behavior coherent across buttons, links,
  worker commands, phone-only ringing, logs, and notifications. A group reject by
  one member does not end the whole call, and roster/video state remains keyed by
  canonical participant ids.
- Call links have no real chat and use `model::CALL_LINK_CHAT` only for Calls-page
  history. Local call-log entries are never sent, reacted to, forwarded, or
  read-receipted, and are retired when the matching phone entry arrives.

### Statuses and polls

- Status posts live in the archive for 24 hours with their raw protobuf. Images
  may download on arrival; video waits until its post is viewed. Mark a status
  seen only while it is visible and respect the account's receipt/privacy state.
  Posting uses only the phone-synchronized audience and refuses an unknown or
  unresolved audience rather than widening it.
- Poll creation, voting, and decryption use whatsapp-rust. Preserve creator/key
  identity and each voter's newest timestamp/message id. Decrypt in bounded
  batches and retry after reconnect. A complete zero-vote baseline comes only
  from a new live creation, not duplicate delivery or recovery. History request
  timestamps are Unix seconds despite the library's misleading `Ms` name.

### Media and audio

- Automatic attachment downloads use the size limit; explicit click/play
  downloads do not. Deadlines scale with size. A 403/404/410 may request one
  media re-upload before reporting expiry. Failures stay in the bubble and are
  manually retryable rather than producing global toasts.
- `src/animation.rs` handles stickers/GIFs and supported MP4 animation in
  process. A paused animation decodes only its poster. `src/video.rs` owns one
  in-chat video at a time; leaving the chat stops it and an unseen video pauses.
  Keep audio as the playback clock, including at 1.5x and 2x.
- `src/voice.rs` owns OGG/Opus encoding, decoding, resampling, normalization, and
  waveform creation. `src/audio.rs` owns sound. All recording and playback use
  fastframe-audio devices; rodio is a decoder/mixer only. One player is active at
  a time, and played receipts are sent once per incoming voice message.
- The emoji pipeline uses fastframe-emoji placeholders and overlays. Do not paint
  an emoji twice. Picker/completion data must not offer emoji newer than the
  bundled Noto Color Emoji font can render.

### UI, selection, and shell

- `src/theme.rs` owns colors, fonts, and icons; `src/ui/widgets.rs` owns shared
  controls. Prefer an icon already available through fastframe-icons; otherwise
  add a 24 px Lucide-style SVG and register it in the icon table.
- Message text uses `markup::paint_selectable`; single lines use
  `widgets::selectable_rich_text`. Keep the text-selection plugins, emoji overlay,
  transcript copy reconstruction, and sweep selection working together. Copied
  multi-message text is rebuilt by `src/transcript.rs` with sender/time headers.
- The app outlives its window. `fastframe_shell::Shell` keeps backends, archive,
  tray, and notifications alive headlessly. Background work must wake the shell
  or request a repaint at its deadline; do not add a polling/spinning repaint
  loop. UI-thread file writes go through `App::files` and flush on shutdown and
  suspend.
- The app lock is a local screen lock, not archive encryption. While locked, draw
  only the lock UI, reject disallowed actions, do not mark anything read, redact
  notifications, and defer notification navigation until unlock.
- Preserve single-instance compatibility with the existing `fastsapp` slot and
  control-wire identity. A second launch asks the resident process to show
  itself; it must not start a second backend against the same account files.
- Scroll input is routed to the pane where a gesture began. Modifier-held wheel
  scrolling must not silently become zoom; image-preview trackpad pan and explicit
  zoom behavior remain distinct.

## egui pitfalls

- `consume_key(Modifiers::NONE, key)` also matches the key with Shift held. Read
  events directly when Shift changes the meaning, such as Enter versus
  Shift+Enter.
- Shifted logical keys may arrive as `{`, `}`, or `+` instead of `[`, `]`, or
  `=`. Bind both spellings where applicable and retain a layout-independent
  alternative.
- `with_layout(..., Align::Center)` directly inside a vertical container claims
  the available height; wrap it in `ui.horizontal`.
- A right-aligned bubble's `ui.horizontal` lays out right to left. Use
  `mirrored_row` or an explicit left-to-right layout where content order matters.
- Inner message widgets consume right-clicks. The transcript reads pointer input
  over the full row and opens `Popup::menu` itself so the context menu works on
  both the bubble and its surrounding strip.

## Local development

- Inspect the current working tree before editing. Preserve unrelated changes and
  do not overwrite another task's work.
- Add focused tests for changed behavior. Extend the synthetic `demo` fixtures
  and headless layout coverage when adding a new visible content/state kind; use
  `--demo-shot` when visual inspection is useful.
- Run checks proportional to the change while iterating. Before considering a
  broad change finished, run:

  ```sh
  cargo fmt --all --check
  cargo clippy --locked --all-targets -- -D warnings
  cargo clippy --locked --all-targets --all-features -- -D warnings
  cargo test --locked --all-targets
  cargo test --locked --all-targets --all-features
  RUSTDOCFLAGS='-D warnings' cargo doc --locked --all-features --no-deps
  ```

- Do not weaken a lint, delete a test, or add an `allow` merely to get a green
  result. Explain why a rule is inapplicable when an exception is genuinely
  needed.
- Report exactly what was run. A successful build or source test does not prove
  the installed app was replaced or that a behavior was exercised live.
- Builds use mbx when enabled through `mise.toml`. Give concurrent builds separate
  target directories, never `cargo clean` merely to recover space, and use
  `mbx gc --dry-run`, `mbx gc`, or `mbx cache stats` instead. Do not place large
  build or QA output in `/tmp`.
