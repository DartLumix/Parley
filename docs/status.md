# Status

Snapshot: **0.6.2** (2026-11-15). Self-hosted voice, video and screen
sharing with Linux and Windows desktop clients, an Android client, a
single-container server and a deploy kit.

Protocol 2 was introduced in 0.6.1 as a breaking media-plane change from
0.6.0: that upgrade requires the server, every desktop client and the
Android APK together. 0.6.2 keeps protocol 2 and is wire-compatible with
0.6.1. The server needs both UDP ports reachable: control/voice on 4443
and MoQ media on 4445.

## What works, and what proves it

| area | state | evidence |
|:--|:--|:--|
| QUIC control transport, TLS identity, TOFU pinning | shipping | transport tests; `--check` against a real container |
| Accounts, sessions, tokens, presence, heartbeat | shipping | server tests; container e2e (bootstrap, adduser, login, negative) |
| Text chat, history, files, per-channel broadcast | shipping | server tests; app UI |
| Voice: Opus 48 kHz, jitter buffer + PLC, FEC, loss ladder | shipping | core/app tests; digital latency 49.8 ms median (budget 150 ms) |
| AEC/NS (WebRTC APM; AEC3 port on Windows), per-user volume, music channels | shipping | synthetic-echo test (>10 dB), by-ear A/B; mixer tests for account/device gain mapping |
| MoQ media plane: authenticated relay, room broadcast, screen/camera/share audio | shipping | protocol/transport tests; live two-machine LAN run; server logs show the audio and video tracks and subscriptions |
| Screen share: portal capture (Linux), WGC (Windows), MediaProjection (Android) | shipping | core video/MoQ tests; Linux live run; Windows cross-target build; Android release build |
| Share audio: exactly the picked apps, locked by app key with no whole-output fallback (Linux/Windows); live list in the pre-share and manage dialogs; whole-output only on the CLI with the echo guard | shipping | pure tests for Parley filtering, app-key selection/DONT_RECONNECT and feed mixing; widget tests for live list/manage dialog; live Linux two-machine receiver run still manual |
| Manage-stream dialog (live resolution/fps/audio changes) and new-stream notification offer (Linux button, Windows balloon click, SnackBar fallback) | shipping | Rust unit tests, Dart widget tests, Linux native CMake build; native notification actions and live seamless renegotiation compile-checked only, not run on a live desktop in CI |
| Hardware encode: VA-API Linux, Media Foundation Windows, MediaCodec Android | shipping | VAAPI keyframe/rate tests; platform backend unit tests; Windows and Android release builds |
| Hardware decode: VA-API, Media Foundation, MediaCodec with software fallback | shipping | backend round-trip tests; Linux hardware stream run; cross-target builds |
| Adaptive publisher: capped VBR, 2 s IDR, FPS-first two-stage, snap-back | shipping | `parley-core` controller tests; live 1080p/30 screen share |
| Camera share (Linux V4L2, Android Camera2) | shipping | format conversion and device-node parsing unit tests; Linux all-node discovery with YUYV first then raw-format fallback; Android release build; a live Linux camera run is still the manual check |
| System notifications: chat messages (on by default) and opt-in pokes on Linux/Windows/Android, plus in-app poke notice and wheel volume on roster rows | shipping | server routing test; Dart widget/formatting tests; Linux GNotification/Windows balloon and Android notification runners are compile-checked only |
| Opt-in desktop tray quick-control dashboard (audio, sharing, channels, online users, poke) and desktop global shortcuts (mute, deafen, AFK, close own stream) | shipping | settings persistence and Dart combo/overlap/recorder widget tests; Linux runner built with AppIndicator (GtkStatusIcon fallback syntax-checked); Linux portal trigger unit test; Windows runner cross-build only — live tray menus and portal/WM_HOTKEY activations are manual checks |
| Flutter client: session, channels, chat, voice, share watch/send, fullscreen | shipping | widget tests, release bundle, live two-machine runs |
| Windows client: voice, chat, share send/watch, WGC + WASAPI audio, MF codecs | shipping, cross-built | CI cross-build; no live Windows desktop in this repository's CI |
| Android client: voice, chat, screen/camera share, MediaCodec, APK updater | shipping | release build; no live Android device in this repository's CI |
| Container + release automation | shipping | `tools/e2e-container.sh`; release workflow builds and tests before publishing |
| In-app updates, bundled release notes | shipping | unit/widget tests for the release decision, checksums, note popup and swap scripts' quoting; the swap itself is manual (see below) |

Performance budgets (server RSS, 10 talkers, login time, binary size)
were verified in 6g and have not regressed since; see the README table.
The server is a zero-transcode relay, so its CPU and codec surface no
longer scale with the number or resolution of shares.

## Limits and unverified things

- **Desktop notifications are native to each runner.** Linux uses
  GNotification, so the desktop's notification service draws, stores and
  routes a click; the share-audio offer carries an *Include* action button.
  Windows uses a notification-area balloon, which Windows 11 shows as a
  transient banner rather than keeping it in the notification centre (a
  real toast needs an MSIX identity the zip does not have); balloons cannot
  carry buttons, so clicking the balloon is the include action. Both
  runners' action callbacks are compile-checked only, not run live in CI.
  Android keeps the in-app notice and does not offer the switch or share
  audio.
- **Tray dashboard and global shortcuts are desktop-only and opt-in.**
  Linux shortcuts go through the XDG GlobalShortcuts portal, so a desktop
  without that portal backend cannot bind them; Windows uses
  `RegisterHotKey`. The tray is off by default, uses Ayatana AppIndicator
  when the build found it and falls back to GtkStatusIcon otherwise.
  Neither runner's live tray menu nor a live shortcut press is exercised
  in CI; the portal registration, menu callbacks and Windows hotkey path
  are compile-checked (plus Dart/Rust unit tests).
- **Linux is the reference client.** The live two-machine media runs in
  this repository use Linux on both ends. Windows is verified by the
  cross-target build and unit tests; Android by the release build and
  unit tests. Neither has a live device run in CI.
- **Hardware encode is opt-in on Linux** (VA-API), and one known driver
  window (the polaris box) must not enable it — the probe enforces that.
  Windows Media Foundation and Android MediaCodec are the normal path and
  fall back to software at runtime. A machine with no synchronous
  hardware MFT or no compatible MediaCodec encoder stays on openh264.
- **Camera sharing is Linux and Android only.** Windows needs a Media
  Foundation source reader before the choice can appear there. Android
  screen and camera shares are video-only: system share audio is not
  implemented on that platform. The Linux camera path has conversion and
  rotation tests; a live camera run is still manual.
- **Fullscreen state readback** was proven on one compositor
  (Hyprland). Other desktops are unverified.
- **The window toolbar's visual result** is verified by widget tests and
  the startup log (`decorations off`), not by watching it on every
  desktop.
- **The connected VPS path** is verified with the identical image and
  compose file locally; the actual remote host has not been booted from
  here.
- **Two-machine media runs are manual** (runbook in
  [two-machine-demo.md](two-machine-demo.md)); CI covers protocol, auth,
  relay authorization and routing, not pixels or audio.
- A local packaging build on a machine with system abseil >= 20240722
  links that abseil (the release CI does not; its tarball is
  self-contained).
- **The update swap is not covered by CI.** The release decision, the
  checksum check, the notes popup and the generated scripts are tested; the
  part that waits for the app to exit and moves directories runs on a real
  desktop. It is verified by hand on Linux; Windows execution is still
  unverified on this development machine, so the script now force-closes a
  stuck process, health-checks the new build, rolls back on failure and
  relaunches the old build. Every step is logged to `update.log` beside the
  download, and a failed handoff leaves a visible pending marker in
  Settings → Updates.
- **The updater reads published releases only.** It installs the asset for
  its platform from `releases/latest` and verifies it against that release's
  `SHA256SUMS`; an `-rc` tag is never offered, and a release that lacks the
  asset or the checksum file is reported in the settings card instead of
  being half-installed.

## Missing features

Product gaps, roughly in the order a small community would notice:

1. **Moderation depth** — accounts, three role tiers, channel CRUD and
   voice kicks are in the management page, but there are no bans,
   temporary mutes, per-channel ACLs or audit trail.
2. **Client robustness** — no automatic reconnect with backoff (a
   dropped connection waits for *Reconnect*), no deafen/push-to-talk, no
   notifications.
3. **Chat depth** — no DMs, mentions, rich text or search. File transfer
   and personal sounds are implemented.
4. **Share depth** — no remote control, and no per-window "watch this
   one" pinning: *Watch* opens a share, the tile itself is a poster (the
   stream is decoded and measured behind it, but not painted) before
   that. Your own stream is one of the tiles while you share, and its
   preview is live because it is your own capture.
5. **Operations** — no metrics endpoint or log rotation; one channel is
   created by default (`general`), the rest are managed in the app.
6. **Distribution** — no AppImage or Flatpak package, and the AUR
   package is prepared but not published; the tarball, the Windows zip
   and the signed Android APK are the client artifacts.
7. **Other platforms** — Windows now has the full desktop feature set
   except camera capture; Android has voice, chat, screen and camera
   sharing (video-only) and hardware codecs. iOS and macOS have not been
   built.

## Next milestone suggestions

- **8a — moderation depth:** bans and temporary mutes, per-channel
  permissions, and an audit trail on top of the management page.
- **8b — client polish:** reconnect with backoff, device pickers,
  mute/deafen, and a bounded connect timeout (the CLI's `--check` now has
  one; the app still waits).
- **8c — packaging:** AppImage or Flatpak build and the first AUR push,
  so a new device needs one download and no terminal (in-app updates are
  in).
- **8d — iOS/macOS bring-up** and the Windows camera source reader.
- **8e — verification depth:** property/fuzz tests on the wire and MoQ
  decoders, a two-client CI test that exchanges media groups, and a perf
  budget check in CI.

## Where the details live

- Deployment, accounts, backup, upgrades: [deploy.md](deploy.md)
- Client install and troubleshooting: [client.md](client.md)
- Cutting and verifying a release: [release.md](release.md)
- Build, features, tests: [development.md](development.md)
- Encoder measurements and transcripts: [hd-encode-runs.md](hd-encode-runs.md)
- Decisions: [adr/](adr/)
