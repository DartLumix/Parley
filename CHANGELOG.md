# Changelog

All notable changes are recorded here. Releases are tagged `vX.Y.Z`;
`vX.Y.Z-rcN` tags are prereleases and are never marked latest.

## [0.6.4] — 2026-12-22

The release where a running share became something you can edit instead of
restart. Chat files arrive on their own, the desktop got a tray dashboard
and real keyboard shortcuts, and a full audit of the backend, the media
path and the client bridge closed a long list of small holes. There is no
protocol change: 0.6.4 is wire-compatible with 0.6.3, and every component
can ship on its own.

### Added

- **Manage a live stream.** The bar's button becomes *Manage stream* while
  you share. Resolution, frame rate, the audio switch and the audio app
  list apply immediately: the encoder renegotiates at the new size and
  rate with a fresh keyframe, watchers stay connected, and the audio taps
  are reconciled in place. *Stop sharing* lives there too, and the app
  list in both dialogs now refreshes about once a second, so an app that
  starts playing after the dialog opened still shows up.
- **Chat files download themselves.** Settings → *Chat files* sets a size
  threshold and a download folder. Attachments below it are fetched as
  soon as the message arrives. Images then show a thumbnail in the chat
  and open in a zoomable in-app viewer; videos and other files open in
  the system's default app. A complete copy is reused, and a same-named
  file is never overwritten — it gets a suffix instead.
- **Chat notifications.** A live message from someone else raises a system
  notification (GNotification on Linux, a tray balloon on Windows, a
  notification on Android). On by default, off behind Settings →
  Notifications › *Chat notifications*; history replay and your own
  messages never notify.
- **Tray dashboard (opt-in).** Settings → *System tray* adds a desktop tray
  icon whose menu mirrors the app: status, Audio (mute, deafen, AFK),
  Sharing (screen, camera, manage, stop), Channels, Online with Poke and
  Join, and Open Parley. Off by default; Android has no tray.
- **Keyboard shortcuts (desktop, opt-in).** Settings → *Keyboard
  shortcuts* binds *Toggle mute*, *Toggle deafen*, *Toggle AFK* and
  *Close my stream*. Combos need Ctrl, Alt or Super plus a letter, digit,
  F1–F12, arrow or navigation key, and overlaps are refused. They work
  system-wide while Parley is open.

### Changed

- **Share audio follows the app, not a playback stream.** A selected app
  that pauses or drops its node no longer falls back to the whole output:
  the share keeps its other apps and re-attaches when that app plays
  again. This is what removed the last path for a viewer to hear their
  own voice through the app's audio sharing.
- **For the first minute of a screen share**, a newly spawned app stream
  that was not in the dialog raises an offer to include it — a
  notification with an *Include* button on Linux, a balloon that includes
  on click on Windows, and an in-app SnackBar where no system banner is
  available.
- **Linux cameras are found properly.** Every `/dev/video*` node is tried,
  virtual cameras and high indices included, with UYVY, NV12/NV21,
  YU12/YV12, RGB/BGR and GREY accepted when no YUYV mode works. The error
  names each device and the formats it offers.
- **A profile change reaches everyone at once** instead of on the next
  session: the server looked the account up by its old username and kept
  serving the stale row.
- `rusqlite` 0.32 → 0.44 with bundled SQLite, so the server carries a
  current engine without depending on the host's library.

### Fixed

- **Audio.** The jitter estimate is a real inter-arrival estimator that
  resets and clamps instead of drifting; packet loss concealment produces
  exactly one 20 ms frame and no longer returns nothing for an empty
  packet; a corrupt packet is concealed rather than passed on; the loss
  hint is clamped; and a 48 kHz device that cannot open the requested
  channel count now uses an alternate count, preferring the same one.
- **Video.** The decoder resets to a keyframe on both paths, the assembler
  can require a keyframe, capture timestamps and fps duration follow the
  capture clock, a frame's duration stops at the next frame so a forced or
  periodic keyframe never lands below the MoQ live edge, writers wake on
  shutdown, room subscriber generations are guarded, and a dead or empty
  reader retries instead of going quiet.
- **Shortcuts.** Linux registers Parley's host app id with the desktop
  portal before it opens a GlobalShortcuts session, so shortcuts bind on
  xdg-desktop-portal 1.20+ even when the app was started from a shell.
- **Server.** Sessions expire after 30 days consistently on verify and
  purge; username and password rules are checked in one place; sound
  revisions are monotonic through a new table and migration; a deleted
  author no longer breaks history, pins or joins; sorts are deterministic;
  the profile password check uses the user id; avatars are checked against
  their declared type by magic bytes; handshakes time out after 10 s;
  connections close gracefully and bounded, so `AuthDenied` reaches the
  client; oversized media datagrams are dropped; empty attachments are
  refused; a short blob read is an error, not a truncated file.
- **Client.** IPv6 servers bind correctly, the certificate pin rewrite is
  atomic, QUIC connect and the auth reply have timeouts, chat downloads
  land through a temp file and rename with a read timeout, the sound cache
  publishes atomically under a 1 MB cap, and a failed voice enable cleans
  up its subscriber, sender map and share channel.
- **Android.** A MediaCodec share releases its resources and falls back
  safely instead of dying, and the encoder no longer keeps a stale output
  buffer around; a low-end device holds 30 fps again.

## [0.6.3] — 2026-11-22

A client reliability release. Desktop poke notifications and a built-in
report tool are new; share audio, audio-output recovery, deafen and the
updater are fixed. There is no protocol change: 0.6.3 stays wire-compatible
with 0.6.2.

### Added

- Settings → Notifications › *Poke notifications* sends a poke to the
  desktop as well as the in-app notice: a GNotification on Linux and a
  notification-area balloon on Windows. Clicking it raises Parley. The
  switch is off by default and hidden on Android, which keeps the in-app
  notice.
- Settings → Support › *Report a problem* collects the current session log,
  the previous session after a crash, the native voice log and `system.txt`
  (distribution, desktop, audio and video drivers), plus an optional
  screenshot, into `reports/parley-report-…`. It opens a prefilled GitHub
  issue; *Save report* and *Copy summary* work without a GitHub account.

### Fixed

- Share audio from a MoQ broadcast is gated by the watched share like the
  datagram path, and share audio and volume calls translate tile media ids
  to account ids. Starting a session clears the gate, so a reconnect cannot
  inherit an audible account.
- The native audio thread watches the render callback and stream errors and
  reopens the devices after a device switch, driver reset or another
  application taking the output.
- While deafened the mic and AFK buttons are replaced by a disabled
  *Deafened* label; only the headset button undeafens and restores both
  directions.
- The Windows update handoff force-closes a stuck process, health-checks
  the new build, rolls back and relaunches the old one if it fails, and
  leaves a pending marker in Settings → Updates.

## [0.6.2] — 2026-11-15

A reliability patch for the 0.6.1 hardware media paths. There is no
protocol change: a 0.6.2 client and server remain wire-compatible with
0.6.1.

### Fixed

- The Windows build passes the workspace clippy gate again. The Media
  Foundation encoder's `take_output` used a single-iteration `loop`, which
  current clippy rejects as `never_loop`; the one `ProcessOutput` call is
  now expressed directly with the same sample and event ownership.
- Media Foundation MFT enumeration releases every activation reference
  before freeing the returned array, so recreating an encoder or decoder
  after a resolution change no longer leaks codec objects.
- Android's AVCC-to-Annex-B normalization validates each length and NAL
  header and checks the length against the remaining bytes instead of
  computing an end offset that can overflow. A corrupt or unusual vendor
  buffer can no longer crash the media thread.
- Android hardware encoding no longer resends the previous access unit
  when MediaCodec buffers a frame and returns no output yet; the wrapper
  clears its normalized buffer on every attempt.

## [0.6.1] — 2026-11-15

The MoQ media-plane release. Screen video, camera video and share audio
move from the custom QUIC streams/datagrams to an authenticated MoQ relay;
the server becomes a zero-transcode fan-out. This is a breaking wire
change: `PROTOCOL_VERSION` is 2, `HelloAck` advertises the MoQ port and its
certificate fingerprint, and the server and every client must be upgraded
together. Room voice stays on the low-latency QUIC datagrams.

### Added

- An authenticated MoQ relay on a second UDP port (default 4445). SETUP
  validates the Parley session token, per-device media id, voice-room
  membership and `MOQ_MEDIA` capability, then serves
  `room/{channel}/user/{user}/{screen|camera}` broadcasts without decoding
  or re-encoding a frame.
- One broadcast per share: H.264 video plus optional Opus share audio on a
  shared catalog clock. Screen and camera shares use the same publisher and
  subscriber pipeline, and a viewer in the room discovers broadcasts
  without a separate offer/answer exchange.
- A native publisher-side `AdaptiveScreenController`: capped VBR scaled to
  target size and FPS, a 2 s IDR group, static-scene protection, FPS-first
  two-stage degradation (bitrate, then resolution, then cadence) and a
  750 ms snap-back with an IDR at every step.
- Hardware H.264 encode/decode through the platform backend: VA-API on
  Linux, Media Foundation on Windows and MediaCodec on Android, with
  openh264 as the universal software fallback. Hardware decoders also fall
  back to software after a runtime failure instead of leaving a black tile.
- A shared hardware boundary for even dimensions, BGRA→NV12/I420, Annex-B
  normalization (including AVCC and malformed slice headers), keyframe
  validation and sustained-rate measurement.
- Per-device media identity is now explicit end to end: the mixer, levels,
  share-audio gating and share teardown map roster accounts to device media
  ids, so one account may use a phone and a desktop without crossed streams.

### Changed

- The server no longer links a video codec. `moq_port` is a first-class
  config value (environment `PARLEY_MOQ_PORT`; Docker bakes 4445); the
  deploy kit, compose files, firewall examples and docs all publish both
  UDP ports.
- Linux hardware encoding remains opt-in through the `hw-encode` feature
  and Settings; Windows and Android hardware codecs are enabled by default
  because the platform APIs are the normal path and fall back at runtime.
- The share publisher now owns adaptation and keyframe requests. Viewer
  reports still travel over the control stream, but they steer the sender;
  the server only routes them.
- Share lifecycle is epoch-scoped: a late close from an old publisher can
  no longer retire a replacement share that reused the same media id.

### Fixed

- **Share audio stopped after its first moment.** The MoQ writer stamped
  packets with writer-drain wall-clock time while assigning a fixed 20 ms
  duration. A burst made the first group end in the future, so the next
  keyframe rewound below the live edge, closed the track and produced the
  server's `audio ... not found` / client `mux behind` cascade. Audio now
  carries the encoder's 48 kHz sample timestamp and the writer anchors it
  once; 120 packets over two group boundaries are covered by a regression
  test.
- **Per-user voice volume did nothing.** The roster and slider use account
  ids; mixer streams use per-device media ids. Both the wheel and the
  dialog set a gain that no stream ever read. The mixer now owns the
  account/media map, applies one account gain to every device stream, and
  reports speaking levels under the account id. Share-audio audibility and
  its clear-on-disable path use the same mapping.
- A hardware share could pace above the rate the encoder sustained. Pacing
  now caps at 95% of the measured sustained rate (never above the 60 fps
  profile ceiling), lowered further by the capture and dialog caps.
- Vega/Raven2 VAAPI slice NALs with a zero header byte are repaired (`0x65`
  for IDR, `0x41` for P), and the hardware self-test accepts encoders that
  buffer their first frames instead of rejecting a usable MediaCodec or
  Media Foundation encoder.
- The VAAPI upload no longer reads every frame back with `vaGetImage` only
  to overwrite it, and the DMABUF path refuses a software fallback that
  would silently stop sending frames.
- A capture format withdrawal or change is no longer dropped behind a full
  frame queue; odd capture dimensions are rounded before the encoder sees
  them, and a resolution change restarts viewers at the new shape instead
  of feeding a fixed-size decoder.
- The CLI and Flutter client select an explicit rustls crypto provider, so
  feature unification by the MoQ dependency cannot panic at startup.
- `StopShare` and the publisher retraction path no longer announce a
  stopped share twice, and same-account devices no longer receive a
  `ShareStopped` for a share they never received `ShareStarted` for.

### Removed

- Server `transcode.rs`, the custom QUIC video stream relay, per-viewer
  frame queues, transcode seats and the stream-pressure downscale feedback
  loop.
- Client and protocol `video_stream` modules (the old reliable
  one-stream-per-frame path), server `FLAG_VIDEO` datagram forwarding and
  the old share pace governor. The legacy datagram reassembler and its
  synthetic-test fragmenter remain compiled, but no shipping share path
  uses them.

### Compatibility

- Protocol 2 is mandatory in both directions: a 0.6.0 client is refused by
  a 0.6.1 server and a 0.6.1 client cannot use a 0.6.0 media plane. Upgrade
  the server first, then every client. Open UDP 4445 as well as 4443.
- Voice-only calls and chat do not use MoQ; they still require the same
  protocol version because ALPN is versioned.

## [0.6.0] — 2026-11-08

Reliable video streams for screen and camera shares. The wire protocol
gains one additive capability: peers that do not advertise it keep using
the datagram path, so mixed-version calls still work.

### Added

- Video frames now travel one per QUIC stream instead of being split
  across datagrams. A single lost packet no longer destroys a keyframe,
  and a keyframe burst no longer competes with voice for the same
  congestion window. High-motion shares hold their resolution instead of
  collapsing to a slideshow.
- Camera shares use the same reliable transport, pacing, keyframe-on-join
  and backpressure handling as screen shares on Linux, Windows and
  Android.
- Server-side transcoding writes each tier back over the same stream
  framing. A viewer on a slow link receives its tier instead of the
  full-resolution stream, while the sharer keeps sending full quality.
- Viewer loss and queue pressure steer the sharer's bitrate ladder, and
  a viewer that disconnects is removed from the fan-out immediately.

### Fixed

- Keyframe requests are debounced per sender, so ten stalled viewers ask
  for one keyframe instead of ten; suppressed requests still carry their
  gap rate to the ladder.
- A keyframe burst can no longer starve audio on a congested link.
- The QUIC unidirectional-stream ceiling is raised from Quinn's default
  of 100, so a 60 fps share cannot exhaust its stream slots and stall.

### Build

- The Flutter bridge now enables `parley-client/video` from its own
  `video` feature, so a build with `--features video` alone compiles the
  viewer-side stream reader.

## [0.5.3] — 2026-11-04

A stream-identity and Android-control release. The wire protocol gains one
additive message; older peers ignore it.

### Fixed

- Share cards no longer disappear and return on every presence/roster
  poll. Video datagrams carry a per-device media id, but the client was
  pruning and naming the cards with account ids, so each refresh deleted
  every live card until the next stats frame. Shares are now keyed by
  media id end to end, and the server announces the owning account and
  username when a share starts (and to late channel joiners).
- Stream cards show the sharer's real username instead of `user 1`,
  `user 5` and so on.
- A clean `ShareStopped`/voice-leave now clears the right decoder and
  surface, so a stopped share disappears immediately instead of lingering
  until the watchdog.
- The Android updater can hand the downloaded APK to the installer.
  Downloads live under `code_cache`, which FileProvider does not expose;
  the APK is now staged under `cacheDir/updates` before the content URI
  is built.

### Added

- Android camera share has a front/back switch, both on the floating
  action bar and as a notification action. The capture device is swapped
  in place; the stream and encoder keep running.
- Android back now leaves fullscreen first and otherwise sends the app to
  the background instead of finishing the activity, so a call or capture
  survives. The fullscreen viewer also has an explicit Stop sharing
  button for your own share.

## [0.5.2] — 2026-11-04

A client bug-fix release; the wire protocol is unchanged.

### Fixed

- Receiving a screen share on Android no longer crashes. R8 was renaming
  `io.flutter.view.TextureRegistry` inside the irondash plugin's JNI
  descriptor, so the first remote texture lookup failed with
  `NoSuchMethodError`. Release builds now keep the plugin entry points and
  their Flutter descriptor types stable.
- A transient full encoder queue no longer stops a client's microphone
  capture tee for the rest of the session. The stale chunk is dropped and
  capture continues, so a user no longer has to leave and rejoin to be
  heard again.
- The five-second video refresh is sent as `video_stats`, not a fresh
  `video_started`. A healthy stream no longer makes its tile disappear
  and return on the periodic repair.
- Kicking a device or deleting its channel no longer tears down the same
  account's other device: the leave is routed to the affected device and
  other accounts, not broadcast to every device on the account.
- Chat length is counted in characters instead of UTF-8 bytes, so long
  non-Latin messages are no longer silently discarded.

## [0.5.1] — 2026-11-03

A release-build fix; the wire protocol and client features are unchanged.

### Fixed

- The terminal client now sends the server-stamped `reporter_media_id`
  field in video loss reports, so the all-feature CLI package builds
  again.
- The Android APK check pins the release certificate in the release
  workflow instead of a separately stored fingerprint that could drift
  from the keystore.

## [0.5.0] — 2026-11-03

Parley on Android, and one account live on several devices without the
devices stepping on each other.

### Added

- **Android app.** A release APK for arm64 phones and tablets
  (`parley-0.5.0-android.apk`): sign in, voice channels with echo
  cancellation, chat with attachments, presence and personal cues, and
  watching screen shares. Settings → Updates downloads the next APK
  from the release page and hands it to Android's installer. The
  launcher icon, adaptive icon and splash use the Parley mark.
- **One account, several live devices.** Logging in on a phone no
  longer replaces the desktop. Each connection has its own session and
  media id, and both appear as badges on the single presence row. A
  voice join, mute or leave belongs to that device only, so joining
  from the phone cannot move the desktop's microphone. *Log out other
  devices* disconnects them without revoking their tokens.

### Changed

- **The wire protocol is version 1.** Media datagrams carry a
  per-device media id instead of the account id, which is what makes
  two devices on one account distinguishable. The server and every
  client must come from this release: an older client is refused at
  the handshake (ALPN includes the version) instead of mislabelling a
  sender. Upgrade the server first, then every client.

### Fixed

- Account removal now removes every device from voice; it passed an
  account id where a media id was expected, so nothing left the room.
- Voice and video control (share stopped, loss reports, keyframe
  requests) is addressed to the device it describes instead of every
  device on that account.
- The presence dashboard reports a user as muted when **any** of their
  devices is muted, and picks a stable channel when devices are in
  different rooms. Management state picks a stable channel too.
- Chat sent to a channel deleted mid-session is ignored instead of
  ending the sender's session on a failed insert.
- An attachment whose bytes could not be moved into place no longer
  leaves a chat row that can never be downloaded.

## [0.4.9] — 2026-11-01

Cues of your own and files in chat; the bundled notes now carry the
whole 0.4.4 → 0.4.9 jump for anyone updating from an older build.

### Added

- **Personal join/leave/AFK sounds.** Three optional MP3s
  (`join.mp3`, `leave.mp3`, `afk.mp3`) live in `<app dir>/sounds/` and
  *Profile → Soundboard* has one switch per event, uploading the
  enabled files to the account. Presence carries a revision per file,
  so a client downloads an unseen revision once and plays the cue
  locally when the event happens; a missing file falls back to the
  built-in chime. *Mute everything* silences personal cues and pokes
  still bypass it. The folder survives the in-app updater and
  `install.sh`.
- **Chat file sharing.** A paperclip beside the composer uploads a
  file (100 MB cap) into the joined channel; the row carries name,
  size and MIME, and clicking it saves the bytes. Storage is
  `<data_dir>/files` (new `files_dir` override) sharded on disk, with
  metadata in SQLite; an ephemeral message deletes its attachment and
  a sweep removes orphans. Each transfer runs on its own QUIC stream,
  so a large upload never queues in front of chat, presence or voice
  state.

### Changed

- **The bundled notes describe the jump.** `app/assets/patch_notes.md`
  is written as 0.4.4 → 0.4.9, so a client updating from an older
  release sees everything it skipped, not only the last version.

Protocol additions are additive (`blob.proto`, presence revisions,
attachment metadata). Voice and chat against an older build still work,
but files and personal sounds need both sides on 0.4.9 — the server
goes first.

## [0.4.8] — 2026-10-31

### Added

- **Profile settings.** A Profile button next to Settings opens a page
  for changing your username or password. Every change is authorized by
  the current password, and the server is the only authority on success.
- **Profile pictures.** Pick an image from the file explorer; it is
  resized to a 256 px PNG on the client and stored with the account. The
  roster and chat rows show it, and other clients fetch the bytes once
  per revision instead of on every presence poll.
- **Pokes reach a muted user.** A poke now plays its cue even with the
  headphones button on, and while AFK or deafened. The visible
  notification was already unconditional; the sound no longer is.

### Fixed

- **Server transcode no longer defaults on.** A small VPS cannot decode
  a 1440p share and re-encode a 720p tier in real time; the resulting
  5 fps tier was worse than the sender's own ladder and looked exactly
  like a slow viewer. Transcoding is now opt-in. When enabled, a tier
  that cannot hold 10 fps for three seconds stops itself and hands the
  viewer back to the original.
- **More datagram headroom.** Both endpoints moved from 2 MiB to 8 MiB
  send/receive datagram buffers, enough for a 1440p60 keyframe plus the
  frames queued behind it at the 30 Mbps profile ceiling.
- **Windows camera failsafe.** A camera that cannot open no longer
  leaves the share half-started; the screen continues without it.

## [0.4.7] — 2026-10-31

Streams that hold their shape under motion, and a camera on both desktops.

### Added

- **Camera on Windows (beta).** Camera-only shares now open the first
  Media Foundation device, negotiate RGB32 and feed the same encoder,
  preview and wire path as Linux. A driver that refuses the format
  returns a plain error and leaves the rest of the app untouched.
- **Camera overlay.** A screen share can carry the webcam in its
  bottom-right corner on either desktop: one stream, one tile, both
  views. If the camera cannot open, the screen share still starts.

### Fixed

- **High-motion stream collapse.** The sender now paces every fragment
  at the stream's target bitrate instead of bursting a whole frame onto
  the link; the bitrate ladder has six gentler rungs and the view-rate
  floor is 15 fps. The server only starts a transcode for a genuinely
  stalled viewer and gets two threads when it does.

## [0.4.6] — 2026-10-31

Three small things and a cleaner build: pokes between people, a camera
source on Linux, and volume on the scroll wheel.

### Added

- **Pokes.** Click an online participant — in a channel or in the idle
  list — and press *Poke*. The server relays it to that user alone; their
  client plays a distinct three-note cue (while in voice; the platform
  alert covers the rest) and shows a notification with a *Poke back*
  action.
- **Wheel volume.** Scrolling while hovering a member in a channel trims
  their voice in 5% steps, without opening the volume dialog and without
  scrolling the roster.
- **Camera sharing (Linux).** The share dialog now chooses Screen or
  Camera. The camera opens the first V4L2 device that offers YUYV, feeds
  1280x720 (falling back to 960x540 / 640x480) through the same H.264
  encoder, preview and wire path as a screen share, so viewers watch it
  like any other share. Windows hides the camera choice until a Media
  Foundation source exists.

### Fixed

- **CI on CMake 4.** `audiopus_sys` builds the bundled Opus 1.3, whose
  CMakeLists predates CMake 3.5. The policy floor now lives in each
  workflow's top-level `env`, so `verify` and `smoke` (the two jobs that
  still failed on 0.4.5) inherit it along with the build jobs.

## [0.4.5] — 2026-10-31

Windows reaches feature parity for sharing: it can start a screen share and
carry the sound you choose, not just watch.

### Added

- **Screen sharing on Windows.** *Share screen* opens the Windows Graphics
  Capture picker (a monitor or a window), encodes through the same H.264
  path and shows the sharer's own live preview. A still desktop is still a
  live stream: the newest frame is repeated about once a second, so the
  viewer's stall detector does not hide a share that simply has nothing to
  update.
- **Share audio on Windows.** WASAPI loopback carries either the default
  output (with the same echo guard as Linux) or exactly the applications
  picked in the dialog, one process-loopback client per app. Parley's own
  process is never listed or captured.

### Changed

- **Fullscreen is real on Windows.** The `parley/window` channel now exists
  in the Windows runner: the viewer takes a borderless monitor-sized window
  and restores the previous placement on exit, instead of only covering the
  app's own window.
- **A still source no longer looks like a struggling viewer.** The pace
  governor compares a viewer's decoded rate with what the sender actually
  delivered as well as with the configured ceiling, so a capture that has
  nothing new to send cannot fold the stream down to 480p.

## [0.4.4] — 2026-10-28

Updates arrive from inside the app, and every release says what it
changed before you use it.

### Added

- **In-app updates.** Settings → *Updates* asks `releases/latest` of this
  repository (no token, no account), downloads the build for this platform,
  verifies it against the release's `SHA256SUMS` and restarts into it. The
  running install is only replaced after a successful unpack, a failed
  swap restores the previous build, and the log of the handover is
  `update.log` beside the download. A copy the user cannot write to —
  `/opt/parley` for a pacman install — is refused with a pointer to the
  package manager. An `-rc` tag, a release without the platform's asset and
  a release without checksums are all reported in the card rather than
  silently doing nothing.
- **Bundled release notes.** `app/assets/patch_notes.md` travels inside the
  build and is shown by itself on the first launch of a version — and any
  time behind *What's new* next to the update check. It is the hand-written
  note for the release, not the GitHub release body.

## [0.4.3] — 2026-10-26

A read-only HTTP snapshot of the live server, for dashboards that run
next to it.

### Added

- **Disappearing chat.** Every channel is ephemeral by default: an
  unpinned message is gone 24 hours after it was sent, both on read and
  in the periodic sweep. **Server management → Channels** has a
  *Disappearing chat* switch (mods and admins) to keep a channel's
  history forever. A pushpin on any chat row pins it past the expiry;
  the pin is a `ChatMessage` update with the same id (`PinMessage` on
  the wire), so every open client replaces the row in place.
- **Chat timestamps and copy.** Each row shows the local date and time
  (the year only when it is not the current one), and the conversation
  is selectable and copyable.
- **Presence API for dashboards.** `GET /api/presence` on a separate
  HTTP listener (default `127.0.0.1:4444`; the container publishes it to
  host loopback only) returns every connected user with their voice
  channel, mic mute, AFK text, share state and role, plus the flat
  channel list. It is read-only and safe to poll every 5 s. An optional
  `PARLEY_PRESENCE_TOKEN` adds a bearer gate. The QUIC port, the wire
  protocol and both clients are unchanged.

## [0.4.2] — 2026-10-25

The screen share carries the audio you pick, not your whole output, and
the client gains a mute-everything switch and AFK.

### Added

- **Mute all (headset).** One button silences both directions: the mic
  goes muted (announced, like the mic button) and the output device goes
  silent at the mixer — voices, share audio and the local join/leave
  cues. Per-user volume sliders are preserved, and unmuting resumes at
  the live edge rather than replaying a backlog; the speaking meters keep
  working while muted.
- **AFK.** With the mic muted, an amber *AFK* button appears beside it.
  It asks for an optional note ("Coming back later…" prefilled),
  publishes it, and replaces the mic button; pressing it again (*Back*)
  unmutes, restores the output and clears the note. The note shows next
  to the name in the channel roster. Wire addition (`VoiceState.status`,
  `SetStatus`), server-held per user exactly like `muted`.

### Changed

- **Share audio is per-application (Linux app).** The pre-share dialog
  now has a *Share audio* switch and a picker listing what is playing
  right now; the share captures exactly those PipeWire playback nodes.
  Because Parley's own playback is a different node — and is filtered
  out of the picker by name and process id — a viewer can no longer
  hear their own voice in a share; the previous digital guard was a
  subtraction and could not guarantee that. Several apps mix into one
  stereo stream at a fixed 10 ms cadence, so their quanta need not
  match. The CLI's `--share-audio` keeps the whole-output monitor and
  the guard. Bridge API change: `start_screen_share` takes `share_audio`
  and `audio_players` (node ids), and `list_share_audio_players` feeds
  the picker.

## [0.4.1] — 2026-10-25

A slow viewer now costs resolution instead of frame rate, and the
server can take over the re-encode for that viewer without changing the
sharer's stream.

### Added

- **Per-viewer server transcode.** A viewer whose five-second
  `VideoReport` says it cannot sustain the original gets a server-encoded
  720p (then 480p) tier; viewers that keep up still receive the sharer's
  untouched stream. The sharer only encodes once. Jobs are host-wide
  capped (`max_transcodes`, default 1), one worker thread each, and only
  start when a viewer is below `min_viewer_fps` (default 24). The weak
  viewer's report is consumed by the server so the sharer's own ladder
  does not also lower the stream. A tier runs for at least a minute
  before three healthy reports hand the viewer back to the original as
  a probe, so a low-cadence source cannot flap between the two. The
  tier also re-keys every two seconds and repairs a stalled viewer
  (zero decoded pictures) with an immediate IDR. Server-only feature and
  wire-additive (no protocol bump); disable with `[video] transcode =
  false`.
- **Server management page.** Admins and mods open a users/channels
  dashboard from the header: add, edit and remove accounts; set the
  `user`, `mod` or `admin` tier; create, rename and delete channels; and
  kick somebody out of voice (an ordinary leave — they may re-join at
  once). Mods cannot change permissions or act on admins, and the last
  admin cannot be removed or demoted. The wire additions (`Role` on the
  auth reply, `ManageRequest`/`ManageResult`) are additive and need no
  protocol bump; an older server simply shows no management entry
  point.

### Fixed

- **The server image builds again.** Dependency cooking is scoped to
  `parley-server` for the explicit musl target, so neither the Flutter
  bridge's proc-macro crates nor `+crt-static` on host units stop the
  build; the bundled Opus also gets the CMake 3.5 policy floor that
  Alpine's CMake 4 requires.
- **A decode-starved viewer no longer turns the share into a perfect
  slideshow.** The sender's governor now steps resolution down
  (1080p → 720p → 480p) before it lowers cadence, and only cuts cadence
  at the 480p floor; the bitrate ladder gets the first response when the
  report shows loss. The viewer rate is measured over five seconds, so
  one bad second cannot pin the stream at 5 fps. This remains the
  fallback when the server is old, at its transcode cap, or the source
  itself is running slowly.

### Changed

- **The server image builds openh264 on Alpine.** The transcode path is
  C++; the image now uses a musl-native C++ toolchain and statically
  links `libstdc++`, so the final image stays `scratch`/no-libc. The
  relay-only binary no longer describes the image size (~12 MB instead
  of 9.6 MB).

## [0.4.0] — 2026-10-24

A Windows client, shares that pace to the viewer instead of collapsing,
and a share that no longer carries the sharer's own playback back.

### Added

- **A Windows client.** The same Rust core and Flutter UI, built on
  `windows-latest` and attached to releases as
  `parley-<v>-windows-x86_64.zip`: chat, voice through WASAPI with echo
  cancellation, and watching other people's shares through openh264.
  Screen sharing is not there yet — the portal/PipeWire capture path has
  no Windows equivalent — so the Share button is absent rather than
  failing when pressed, and software H.264 carries video.

### Fixed

- **A share no longer sends the sharer's own playback back out.** The
  share-audio tap is the default output's monitor, so it also captures
  this client — the voice channel and any other share — and a viewer
  heard their own voice in the stream. The old guard used the mic's
  AEC3, which plateaus around 30 dB on a digital loop: still audible on
  headphones. It is replaced by a purpose-built digital canceller (a
  normalised-LMS FIR on the exact played mix, with a sample-resolution
  delay lock). Measured: 80 dB on centred voice, 38 dB with other audio
  playing, 37.6 dB on a fractional-sample path, and the other audio is
  unchanged. The terminal client applies the same guard, which it never
  had.

### Changed

- **A busy viewer now steers the share instead of watching it collapse.**
  The receiver measures pictures per second coming out of the decoder and
  carries that in the existing five-second video report
  (`VideoReport.viewer_fps`). The sender steps its pace down one rung at a
  time (60 → 50 → 40 → 30 → 24 → 20 → 15 → 12 → 10 → 8 → 5) when the viewer
  misses 20% of it, and probes back up after fifteen seconds at 95%. The
  target bitrate is unchanged, so the fewer pictures are sharper; full
  resolution is kept and only the cadence gives way. This is what a
  CPU-starved viewer needed — the old ladder lowered the bitrate, which
  does not make decoding cost less. The field is additive: a server that
  predates it forwards 0 and a sender that predates it ignores it, so all
  components still ship independently; only a rebuilt server forwards the
  number.
- **The Flutter viewer decodes H.264 straight to RGBA.**
  `write_rgba8` writes the alpha channel inline, removing the second
  full-frame RGB→RGBA pass (and its 6 MB intermediate at 1080p): measured
  10.84 ms/frame against 15.66 ms for decode-plus-conversion at 1080p, a
  31% cut. The texture provider now holds that buffer behind an `Arc`
  instead of cloning 8.3 MB per raster pull, and the viewer prints its
  decode rate and gap rate every ten seconds (`video: viewer sustaining …`)
  so a slump names its stage.
- **The AEC is its own cargo feature, one per backend.**
  `audio-device` is now device I/O alone; `aec` is the WebRTC APM (Unix)
  and `aec-rust` is the pure-Rust AEC3 port (Windows), with `aec.rs`
  exposing one API over both and refusing a build that enables them
  together. `aec-rust` is plain Rust, so the synthetic-echo test runs on
  every platform, not only where meson exists. Desktop builds enable one
  of them; on Linux, `screen-capture` without either is a compile error,
  so a release can never quietly lose echo cancellation.

## [0.3.5] — 2026-10-22

Smoother shares, a screens section that survives a small window, and
nothing playing until you ask it to.

### Added

- **A join/leave cue.** Somebody entering or leaving the voice channel
  you are in plays a short rising (join) or falling (leave) pair,
  mixed into this machine's render only — never sent to peers, never
  in the AEC reference, never in a screen share's audio. Silent when
  you are not in voice, which is the only time it would have
  somewhere to play.

### Changed

- **The sharer's own picture is the stream's own pixels.** The preview
  was a fixed 640×360 canvas with the capture letterboxed into it, so a
  3440×1440 screen became 640×268 inside black bars and was then scaled
  back up — soft in the tile, and unusable on the new fullscreen page,
  which blew 360p across the whole screen. The canvas now follows the
  encoder's output size (same aspect, up to 2560×1440), the tile and the
  fullscreen page use that shape instead of assuming 16:9, and the
  hand-off is a straight BGRA→RGBA swizzle when the encoder keeps the
  capture size: 3.3 ms/frame at 1080p and 4.3 ms at 2560×1070 on the
  preview thread (`preview_render_cost`), against a 16.7 ms slot. The
  preview also follows the share's own rate instead of a fixed 30 fps.
- **An unopened share shows a poster, not the stream.** A remote tile
  used to play the live picture behind its Watch button, so "watch"
  was a label rather than a choice. It is now a dark plate with the
  sharer's name, the stream's size and rate, and Watch; opening it is
  what starts the picture. The display bridge is told which senders
  are on screen, so a closed share costs no RGB conversion, no
  texture upload and no raster-thread hand-off per frame — on a 1080p
  stream that is 8 MB and a platform-thread hop, 30 times a second,
  per share nobody is watching. Decoding is deliberately not gated:
  opening a tile shows its next frame instead of waiting for the next
  IDR.

### Fixed

- **The join/leave cue fired on news that was not a join.** The server
  sends a mute as the same `VoiceState` a join uses (`joined: true`,
  the member's current channel), and any re-announce — the 10 s roster
  poll, a reconnect, a second device — repeats a membership that never
  moved. The cue now follows the *transition*: a member who was not in
  your channel and now is (or the reverse), never a mute, never a
  member re-announced, never your own events. `isVoiceMembershipCue`
  is the whole rule, and it is unit-tested.
- **Fullscreen froze the share it was showing.** The viewer's
  fullscreen button lives on an open tile and entered through the same
  call the Watch button uses — which is a toggle. So opening fullscreen
  CLOSED the share on the way in: the display bridge was told nobody
  was looking, stopped converting and uploading frames, and the
  fullscreen page painted the one frame it already had until the viewer
  was  dismissed. Opening is now idempotent, so the picture follows the
  same texture into fullscreen and keeps running.
- **Expanding your own share closed it.** Your tile's expand button ran
  the same toggle, so on your own share it did the worst possible pair:
  it closed the tile (back to *Watch*) and put the window into
  fullscreen showing the session. Your own share now gets the same
  fullscreen page as anyone else's, drawing the capture preview on its
  16:9 canvas (the preview switch is turned on first if it was off),
  with *Exit fullscreen* and no *Stop watching* — there is no watch
  state to stop. When the share ends, the page closes and the window
  leaves fullscreen on its own.
- **A hardware share could pace above the rate the encoder sustained.**
  The VAAPI self-test measures the same strided encode path the share
  uses, but the share paced at the full 60 fps profile ceiling. At
  1080p the RX 590 holds about 48 fps, so every slot the encoder could
  not make skipped a capture frame; at sizes where the driver is slower
  than 60 the stream stepped instead of staying smooth. Pacing now caps
  at 95% of the measured sustained rate (never above the 60 fps
  profile ceiling), lowered further by the capture's own rate and the
  dialog's cap. Software stays at its 30 fps ceiling.
- **Vega/Raven2 VAAPI emitted slice NALs with a zero header byte.**
  The driver's H.264 encoder can write a slice NAL unit with `nal_unit_type`
  0 instead of IDR (5) or non-IDR (1), so every decoder rejected the
  stream even though the SPS/PPS and payload were valid. The vendored
  encoder now repairs those headers (`0x65` for IDR, `0x41` for P),
  with a unit test. This is what made the laptop fall back to software
  while its encoder entrypoint was healthy.
- **A viewer kept feeding new frame sizes into one fixed-size mpv.**
  Adaptive resolution changes and the 60→30 high-rate transition now
  restart the rawvideo viewer at the new shape, instead of corrupting
  every frame the way the old fixed demuxer did.
- **The VAAPI upload copied every frame out of the surface before
  overwriting it.** `vaGetImage` is a full-frame read-back, and the
  upload path overwrote all of it a moment later (the image format
  was also re-queried from the driver on every frame). 720p encodes
  went from 16.8 to 14.8 ms per frame and 1080p from 33.6 to 30.1 ms
  (`crates/parley-core/tests/vaapi_encode_cost.rs`).

- **1080p30 software encoding now fits its frame budget.** openh264
  encoded each frame as one slice on one core: measured against a
  screen-content workload at 1080p, mean 23.5 ms with a 48 ms p95 and
  117 of 240 frames over the 33 ms slot, which the sender's
  skip-to-newest pacing turned into visible stepping. Frames are now
  split into ~4 KB slices across four threads — 19 ms mean, 34.5 ms
  p95, 17 of 240 over — and 720p has comfortable headroom (mean 9 ms).
  `crates/parley-core/tests/software_encode_cost.rs` reproduces the
  measurement.
- **The software encoder no longer accepts more than 1080p.** A
  *Source* share on a 1440p/4K display used to hand openh264 the whole
  frame; at 1440p the same test measures 35 ms mean / 62 ms p95, so
  more than half the frames missed their slot. Software shares are
  downscaled to 1080p (aspect preserved, even dimensions); hardware
  encoding is not capped. The sharer's tile reports the stream's real
  size, so a capped share never claims a resolution viewers do not get.
- **The own-share preview runs at the stream's own 30 fps.** At 15 fps
  the only place a sharer can judge smoothness looked like a
  stuttering stream; the scaling still happens on its own thread with
  a latest-wins hand-off, so the encoder never waits for it.
- **A short window keeps a usable chat.** With a share open the screens
  section took 84% of the pane regardless of its height, leaving the
  chat a header and an input under the floating bar. The chat now has
  a floor (200 px); the screens section takes what is left.
- **Speakers are easier to read.** One row per person is a little
  taller, with 13 px names and 15 px icons; channel names and the
  "N in voice" line grew with it, and the column's measured width
  follows the new sizes. The column is wider too — more padding per
  row, more room after the mic icon, and a floor of 420 px (near double
  the old 220) with the cap at 560, so the roster is a comfortable
  list rather than a strip of names fitted to their own width.

## [0.3.0] — 2026-10-21

A screens section that holds every share, settings that stick, and a
preview that costs the stream nothing.

### Added

- **A screens section that actually contains the screens.** Every share
  — yours included — is a 16:9 tile with the sharer's name, the stream's
  real resolution and frame rate, a live thumbnail and a *Watch* button.
  One share fills the section; two split it left/right; three put two on
  top and centre the third below; four make a cross, and so on. Opening
  a share makes it big and leaves the rest as thumbnails in a strip
  along the bottom, so watching one stream never hides that others are
  still sharing. Several can be open at once; each one's system audio
  has its own slider, and closing one mutes only that one.
- **See your own stream while sharing.** Your tile is fed by the capture
  tap (fixed 640×360 canvas, letterboxed) before encoding, so it shows
  exactly what is being sent. The switch on the tile turns it off — off
  means no capture-side scaling work at all, mid-share included. The
  preview is rendered on its own thread and shares the captured buffer
  with the encoder (one `Arc`, no copy), so it can never delay a frame.
- **Settings page.** Video: hardware (VAAPI) encode, default share
  resolution and frame rate. Audio: echo cancellation (speech channels;
  music channels never used it and still do not). Account: the connected
  server and account, and *Sign out*. Saved immediately to
  `~/.config/parley/settings.toml`; the hardware-encode preference is
  re-applied at launch, and the file is read with defaults for missing
  keys so an older file keeps working.
- **Share options dialog.** Starting a share asks for a resolution cap
  (source/1440p/1080p/720p/480p) and frame-rate cap (source/60/30/15)
  before the portal opens. Both are caps: the capture is downscaled with
  nearest-neighbour sampling (aspect preserved, even dimensions), never
  enlarged, and pacing never exceeds the rate the encoder can hold.
- **A roster that reads downwards, in a column sized to its names.**
  Speakers are one per row inside their channel instead of inline chips,
  and the channel column is measured from the longest name (with a floor
  and a ceiling) so screens and chat get the rest of the window.

### Changed

- The hardware-encode switch moved from the floating bar to Settings →
  Video. One persisted source of truth; it still applies on the next
  share.
- The own-preview switch lives on your screen tile, not in Settings, and
  the corner overlay is gone: your share is one of the tiles, big or
  small like everyone else's.
- Remote tiles keep up with the stream: a one-second arrival window
  measures the real frame rate (so a limping encoder shows what it is
  actually delivering), and a shared window resized mid-share updates
  the tile's resolution instead of showing the old one.

## [0.2.3] — 2026-10-20

Staying signed in, and a roster that shows what people are actually doing.

### Added

- **Closing the window no longer signs you out.** A login remembers the
  server-issued session token — never the password — in
  `~/.config/parley/session.toml` (owner-only). The next launch reconnects
  to the last server on its own, and *Reconnect as …* does the same after a
  dropped connection. *Disconnect* is the explicit sign-out and deletes the
  token; a token the server refuses falls back to the form with the server
  and account prefilled.
- **Per-user volume.** Click a name in a channel roster for a 0–200% voice
  slider, applied in the receive mix.
- **Per-stream volume.** A sharer's system audio has its own bar, both in
  the roster dialog and in the share pane, trimmed independently of their
  voice — two streams, two levels.
- **Muted badge.** Mute is announced (`SetMute`) and kept by the server per
  session, so every roster shows a muted mic, a late joiner's snapshot
  includes it, and a channel rejoin carries it.
- **Speaking indicator.** Roster chips light up while that person's decoded
  audio is non-silent, from per-sender peaks the mixer already computes
  (polled at 10 Hz and decayed so the glow fades), and the mic button
  lights with your own capture level. Peaks are measured before volume, so
  a turned-down person still lights up.

### Changed

- `VoiceState` gains `muted`; `ClientMessage` gains `SetMute`. The change is
  additive — an older client simply never announces a mute.

## [0.2.2] — 2026-10-18

A reconnection fix: a server whose certificate changed is now a question the
client asks, not a wall it hits.

### Fixed

- **A changed server certificate no longer dead-ends the login.** The app
  shows the fingerprint saved on the machine beside the one the server
  presents now and offers *Trust new certificate*; nothing is written until
  you accept, and a refused attempt never re-pins. The CLI names both
  digests and the pin file instead of burying the refusal in a transport
  error. This is the expected case after deploying onto a fresh volume,
  which generates a new identity.
- **One server, one pin.** Pins are keyed by `host:port`, so `your-server`
  and `your-server:4443` (and a differently-cased name) are the same trust
  decision. Retyping the default port used to bypass the existing pin.

### Added

- **Certificate probe across the bridge** — a TLS-only, credential-free
  handshake the app uses to fill the trust prompt, with an end-to-end test
  that refuses a stale pin, leaves it untouched, then trusts and connects.

## [0.2.1] — 2026-10-18

A small follow-up to 0.2.0: a presence bug fix, a simpler deploy download, and
layout/UX polish.

### Added

- **Microphone mute.** A *Mute* button next to *Share screen* (only while
  in voice) stops the mic at the capture callback — muted users send no
  packets at all, and the mute survives channel switches.
- **One-file deploy kit.** `parley-deploy-<version>.tar.gz` now carries
  the server image, so deploying is one download, one extract and one
  `docker load`. There is no separate image asset to fetch.

### Changed

- **Client layout.** Channels fill the left pane; chat moved to the right
  pane (the one shares used before). A screen share now appears above the
  chat and pushes it down instead of taking over half the page.
- **Brighter app bar**, a lifted blue-black instead of near-black.
- **Port 4443 is the deploy default** end to end (compose, env template,
  runbooks): `your-server` with no port just works. 443 still works by
  setting `PARLEY_PORT`.

### Fixed

- **A disconnected user no longer stays online.** Disconnecting closes
  the QUIC connection explicitly (and the viewer's report task exits
  with its session), so the server ends the session immediately instead
  of keeping the account in presence for the next login.

## [0.2.0] — 2026-10-18

First downloadable release: a Linux client tarball, a single-container
server, and the tooling to verify the pair.

### Added

- **Release pipeline.** Tagging `v*` runs the full test suite, builds the
  Linux client tarball, the terminal client, the static server binary and
  the OCI image, then boots the image and runs a real client handshake
  before publishing the GitHub release.
- **Deploy kit.** `deploy/compose.yaml` — one container, one UDP port,
  one named volume — plus `.env.example` and the VPS runbook. The image
  now carries `parley-adduser`, and `parley-server adduser <user> <pass>`
  creates accounts inside the container.
- **Functional test.** `tools/e2e-container.sh` boots the image, adds a
  second account, logs in as both users, and proves a wrong password is
  refused. The client's new `--check` does connect → TLS/TOFU → auth →
  channel list → heartbeat and exits 0, without opening any device;
  an unreachable UDP port fails within 10 s with a sentence instead of
  hanging.
- **Client toolbar.** The GTK header bar is gone (it was the white strip
  above the page on Wayland). A thin toolbar slides down when the pointer
  reaches the top of the window with minimise / maximise / close, and the
  window is undecorated. The GTK app id is now
  `io.github.dartlumix.Parley`.
- **DNS.** `host[:port]` is accepted everywhere (app and terminal client),
  port defaulting to 4443; bracketed IPv6 works. Previously only
  `IP:port` parsed.
- **Version display.** The login page shows the build version, injected
  with `--dart-define=PARLEY_VERSION=…` by the release build.
- **UI tests.** Flutter widget tests for the hover toolbar and the login
  form, and CI now compiles and tests the Flutter half.

### Changed

- WebRTC audio processing is linked statically (`bundled`). The old build
  depended on the system's `libwebrtc-audio-processing-2`, which most
  distributions do not ship — the prebuilt client would not start there.
- The Flutter app is split into `main.dart` (bootstrap), `app.dart`,
  `home_page.dart`, `theme.dart`, `window.dart` and `widgets/`; the
  `ping`/`pong` scaffold and its generated file are removed.
- `docker-compose.yml` builds from a checkout; `deploy/compose.yaml` runs
  the released image with a named volume.
- MIT license, changelog, and a `docs/` index; dead internal-document
  references in the ADRs were replaced with the measurement document.

### Fixed

- **Build portability.** See the bundled AEC above.
- **Container account creation.** The image previously had no way to add
  a second account; the only path was the first-boot admin.

[0.2.0]: https://github.com/DartLumix/Parley/releases/tag/v0.2.0
