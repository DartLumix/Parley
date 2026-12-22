# The desktop client (Linux)

## Install

Download `parley-<version>-linux-x86_64.tar.gz` from the release page:

```sh
tar xf parley-<version>-linux-x86_64.tar.gz
cd parley-<version>-linux-x86_64
./install.sh
```

That copies the bundle to `~/.local/opt/parley`, links
`~/.local/bin/parley`, and installs a desktop entry and icon so the app
appears in launchers as **Parley**. It refuses to continue, naming the
packages, when a shared library is missing.

`PREFIX=/opt ./install.sh` installs elsewhere; `./install.sh --uninstall`
removes everything again.

Runtime requirements: GTK 3, PipeWire (`libpipewire-0.3`), ALSA
(`libasound`), a C++ runtime and a Wayland or X11 session. The bundle
is built on Ubuntu 24.04, so it needs **glibc 2.39** — Ubuntu 24.04+,
Debian 13+, Fedora 40+ — and a PipeWire new enough to carry
`spa_video_info_raw.flags` (0.3.65+, which 24.04 and everything newer
ships; Ubuntu 22.04's 0.3.48 cannot run this build).
Screen sharing on Linux additionally needs a ScreenCast portal backend
matching the desktop (`xdg-desktop-portal-hyprland`, `-wlr`, `-kde`,
`-gnome`). Global keyboard shortcuts use the desktop's GlobalShortcuts
portal (`xdg-desktop-portal-hyprland` and `-kde` support it); a desktop
without that portal leaves the shortcut fields inert. The opt-in tray
dashboard uses StatusNotifierItem (Ayatana AppIndicator) when built with
it (release bundles are), with a legacy GtkStatusIcon fallback; a desktop panel needs a tray host
for either.

**Windows.** Download `parley-<version>-windows-x86_64.zip`, extract it
anywhere and run `parley.exe` — nothing to install. Voice with echo
cancellation, chat, sharing (Windows Graphics Capture, with per-app
WASAPI audio locked to the selected apps), hardware Media Foundation encode/decode and
watching work; the zip is unsigned, so
SmartScreen warns on the first run. Capturing needs Windows 10 1903 or
newer; per-app audio uses process loopback, which needs 2004. Settings
and the remembered login live in `%APPDATA%\parley`; the in-app updater
works here too (extract the zip somewhere your user can write, and the
log of a swap is `%LOCALAPPDATA%\parley\update.log`).

## Connect

    Server:   host or IP, port optional — the default is 4443, so
              "your-server" is enough. The deploy kit publishes 4443
              (control/voice) and 4445 (MoQ media) by default;
              "your-server:443" only if you changed PARLEY_PORT.
    Username: created by the server owner — from Server management in
              their app, or `docker compose exec parley /parley-server
              adduser alice 'password'` for scripted setup
    Password: as created.

The first connection pins the server's certificate — the same TOFU
model as SSH. Compare the fingerprint shown after login with the one
the server printed at startup.

If the server's identity changes (a redeploy onto an empty volume, a
restored backup without the certificate), the next login is refused and
the app shows **both** fingerprints — the saved one and the one the
server presents now — with a *Trust new certificate* button. Nothing is
written until you accept, and accepting is only right after the new
fingerprint matches the one the server logs at startup. The pin is
keyed by `host:port`, so `your-server` and `your-server:4443` are the
same trust decision.

## Use

- **Voice** — click *Join* on a channel: joining opens the microphone
  and speakers (TeamSpeak shape, no separate listen toggle). *Leave*
  closes them. The channel card lists who is in voice.
- **Layout** — channels and their rosters fill the left pane (a wide
  column, 420 px at the default window size), screens and chat sit on the
  right. A screen share opens above the chat and pushes it down.
- **Chat** — the chat panel belongs to the joined channel; history
  loads on join. Each row carries the local date and time it was sent
  and the text is selectable/copyable. Channels are ephemeral by
  default: unpinned messages vanish after 24 hours. The pushpin on a row
  pins it (and unpins it) so it survives; mods and admins can turn
  disappearing chat off per channel in **Server management → Channels**.
  Live messages from other people also raise a system notification (Linux
  GNotification, Windows tray balloon, Android notification) while
  Settings → Notifications › *Chat notifications* is on; it is on by
  default and history replay or your own messages never notify.
- **Stays signed in** — closing the window is not signing out: the app
  keeps the server-issued session token in
  `~/.config/parley/session.toml` (owner-only, never the password) and
  reconnects to the last server by itself on the next launch. After a
  dropped connection the login screen offers *Reconnect as …*, which uses
  the same token. *Disconnect* is the explicit sign-out and deletes it; an
  expired token drops back to the form with the server and account
  prefilled.
- **Mute** — the mic button beside *Share screen* (available while in
  voice). A muted mic sends no audio at all, and the mute survives
  switching channels. Everyone else's roster shows a muted-mic badge as
  soon as you press it: the state is announced, not guessed from silence.
- **Mute all (headset)** — the slashed-headset button next to it silences
  both directions in one click: your mic goes muted (announced, like the
  mic button) and everything you hear — voices, share audio and the
  join/leave cues — goes silent at the mixer. Unmuting restores the exact
  per-user volumes you had; nothing is replayed from the backlog.
- **AFK** — once your mic is muted, an amber *AFK* button appears beside
  it. It asks for a note ("Coming back later…" is prefilled) that shows
  next to your name in the channel roster, then takes the mic button's
  place. Pressing it again — *Back* — unmutes, makes the output audible
  again and clears the note. Leaving the channel leaves AFK behind.
- **Speaking** — a name lights up in its channel while that person's audio
  is non-silent (measured from the decoded stream, ~10 Hz), and the mic
  button lights with your own capture level. Quiet people stay dark; a
  turned-down person still lights up, because the meter is taken before
  your volume is applied.
- **Volume** — click a name in a channel's roster for their voice slider
  (0–200%), or scroll while hovering that row to change it in 5% steps
  without opening the dialog. A screen sharer also gets a *Screen share
  audio* slider on their open tile: that stream is trimmed separately,
  so their voice keeps its level.
- **Poke** — the same user dialog has a *Poke* button for anyone online,
  in a channel or in the idle list. The server sends it to that user
  alone; their client plays a distinct cue and shows an in-app notice with
  a *Poke back* action. Settings → Notifications › *Poke notifications*
  additionally raises a system notification (GNotification on Linux, a
  notification-area banner on Windows, a notification on Android), which
  is what finds someone who is in another window; clicking it brings
  Parley back. It is off by default, and *Mute all* keeps the cue silent,
  like every other local sound.
- **Screen share** — *Share screen* in the floating bar asks for a
  resolution and frame-rate cap first (defaults from Settings, *Source*
  means the capture's own size and rate — caps never upscale), then the
  platform asks which monitor or window (the desktop portal on Linux,
  the Windows Graphics Capture picker on Windows). The dialog's *Source*
  choice switches to *Camera* on Linux: every `/dev/video*` node is
  checked (including virtual cameras and high indices), YUYV is preferred
  (1280x720, then 960x540/640x480 and driver-reported sizes), and raw
  formats such as UYVY, NV12/NV21, YU12/YV12, RGB/BGR and GREY are used
  when no YUYV mode works. Frames go through the same H.264 path and
  preview. A camera share has no share
  audio, and because one user has one video stream it replaces a screen
  share rather than running beside it. Windows hides the camera choice
  until a Media Foundation source exists. For a screen share the same
  dialog has a *Share audio* switch and the list of applications playing
  right now. The list stays live while the dialog is open (it refreshes
  about once a second), so an app that starts playing after the dialog
  opened appears as a selectable row; tick one or more and each is
  captured on its own (PipeWire apps on Linux, WASAPI process loopback on
  Windows), so Parley's playback (the voice channel, other shares) is
  never in the stream and a viewer cannot hear themselves back. No
  guard, no subtraction — the echo is excluded by construction.
  While sharing, the bar's button becomes *Manage stream*: the dialog
  shows the stream's source and camera overlay (read-only, fixed for the
  running share), resolution and frame rate, and the same live audio
  list with the audio switch. Every change applies immediately without
  closing or reopening the stream — the encoder renegotiates at the new
  size/rate with a fresh keyframe and watchers stay connected, and the
  audio capture reconciles its app taps live. *Stop sharing* is in that
  dialog (and on your own tile's fullscreen page). The selection locks
  onto the application, not one transient playback stream: if a selected
  app's audio node disappears (a paused browser, a game's music/ambient
  event), the share stops capturing that node, keeps the remaining
  selected apps, and re-attaches automatically when the app plays again.
  An empty selection or audio off is silence — the app path has no
  whole-output fallback, so it can never pick up Parley's own voice.
  For the first minute after a screen share starts, a newly spawned app
  stream (one that was not in the dialog) raises a Parley notification
  offering to include it: on Linux with an *Include* button, on Windows
  clicking the balloon is the include action; when no desktop banner is
  available an in-app SnackBar offers the same action. The software encoder (openh264) is capped
  at 1080p whatever *Source* says: measured at 1440p it needs ~35 ms per
  frame against a 33 ms slot, so half the frames would be dropped. With
  *Hardware encoding* on (VA-API on Linux, Media Foundation on Windows,
  MediaCodec on Android) the cap is gone and source 1440p60/1080p60 is
  reachable where the encoder holds it. The tile's resolution line is the stream
  viewers get, not the capture. A still desktop still streams: the
  Windows backend repeats the newest frame about once a second while
  nothing changes.
- **Screens** — everyone sharing in your channel (you included) is a 16:9
  tile in the section above the chat: name, resolution, measured frame
  rate, and a *Watch* button. A remote share is a poster until *Watch* is
  pressed — the stream is decoded and measured behind it (so the tile's
  numbers are real and opening is instant) but nothing is converted,
  uploaded or painted until somebody is looking. One share fills the
  section; two split it left/right; three put two on top and centre the
  third below; four make a cross, and so on. *Watch* makes that share big
  and leaves the others as posters in a strip along the bottom — click one
  to open it too. Several can be open: they split the big area, each keeps
  its own system-audio slider, and the close button mutes only that share.
  The big tile's expand button opens real window fullscreen.
- **Your own stream** — while sharing, your tile is fed by the capture tap
  and drawn at the stream's own size and shape (a 21:9 screen stays 21:9;
  the canvas follows the encoder up to 2560×1440), so it shows exactly what
  is being sent rather than a 360p thumbnail of it (a remote share's poster
  does not apply to it). The switch on the tile turns it off, and off stops
  the scaling work rather than just hiding the picture.
  It is an ordinary tile: open it to watch yourself big, expand it for
  the fullscreen page, or leave it small and keep an eye on the others. Its rate line is measured from the frames
  actually sent, so a 60 fps request on a machine that encodes 47 says 47.
- **Tray dashboard** — Settings → *System tray* turns on an opt-in desktop
  tray icon (off by default). Its menu mirrors the live app: a status line,
  Audio (mute microphone, deafen, AFK), Sharing (share screen, share
  camera, manage stream, stop sharing), Channels (switch or leave, with
  the current channel checked), Online (who is online, which channel each
  person is in, mute/AFK state, and Poke or Join actions) and Open Parley.
  Share camera starts immediately with the saved caps; actions that open a
  dialog bring the main window forward.
- **Keyboard shortcuts** — desktop only (Settings → *Keyboard shortcuts*,
  empty by default): *Toggle mute*, *Toggle deafen*, *Toggle AFK* and
  *Close my stream (sender)*. Click *Set shortcut*, press a combination
  (Esc cancels), and clear it with the × button. Combos need Ctrl, Alt or
  Super plus a letter, digit, F1–F12, arrow or navigation key; overlaps
  with another action are rejected. Shortcuts work system-wide while
  Parley is open, even when its window is not focused. Audio/AFK actions
  follow the same in-channel/deafen/AFK rules as the main controls; the
  close-stream action stops your own screen or camera share. Android has
  no shortcuts.
- **Settings** — the gear in the app bar: video (hardware encoding,
  default share resolution and frame rate), audio (echo cancellation,
  which applies to the next channel you join), chat files (the
  auto-download size threshold and folder), notifications (chat-message
  system notifications, on by default, and the opt-in poke banner),
  system tray (desktop only), keyboard shortcuts (desktop only), account
  (the connected server and account, plus
  *Sign out*) and updates. Every control saves immediately to
  `~/.config/parley/settings.toml`; a preference that only takes effect at
  encoder/AEC creation says so on the page.
- **Updates** — Settings → *Updates*: **Check for updates** asks the
  release channel (`github.com/DartLumix/Parley`), and when a
  newer version is published, *Install … and restart* downloads it, checks
  it against the release's `SHA256SUMS`, swaps the install directory and
  restarts Parley on the new build — the old copy is only removed after a
  successful unpack, so a failed update leaves a working app behind.
  *What's new* shows the release notes bundled with the build you are
  running, the same dialog that opens by itself on the first launch of a
  version. A copy installed by a package manager (the AUR package lives in
  `/opt/parley`) cannot be replaced by the app and says so: update it with
  `pacman`/`yay` instead. `install.sh` installs under `~/.local`, which the
  app owns and can update itself.
- **Fullscreen** — the expand button on an open share, your own
  included (yours draws the capture preview, and turning the preview
  switch back on first if it was off). It is real window fullscreen: the
  compositor's own shortcuts work, Esc exits. Opening it never
  interrupts the stream — it is the same open share, drawn on the
  fullscreen page — and only *Stop watching* closes somebody else's.
  Nothing is drawn over the picture except two fading controls.
- **Window bar** — on Linux the window has no title bar. Move the
  pointer to the very top edge and a thin toolbar slides down with
  minimise, maximise and close; it hides again after a moment. On tiling
  compositors a drag can be done with the compositor's own binding (e.g.
  Mod+drag on Hyprland) — the toolbar's drag area works where the
  protocol allows it. Windows keeps its native frame; the fullscreen
  viewer takes the real window fullscreen on both platforms.
- **Hardware encoding** — the switch in Settings → Video, shown when the
  build has a platform encoder. Linux uses the opt-in `hw-encode` build
  and VA-API; Windows Media Foundation and Android MediaCodec are part of
  every `video` build. It applies the next time an encoder is created (the
  next share); a share in flight keeps the backend it started with.

## Chat files and personal sounds

**Chat files.** The paperclip next to the chat composer uploads the
picked file into the joined channel (up to 100 MB). The message carries
the name, size and type; the bytes stay on the server until a reader
presses the card, which streams the file over its own QUIC stream.
Settings → *Chat files* sets the auto-download threshold: attachments
strictly smaller than the chosen size are fetched as soon as the message
arrives, into the download folder. That folder defaults to the Parley
folder itself and can be changed with *Choose folder…*; auto-download is
off by default. Pressing an attachment opens it — auto-downloaded images
show a thumbnail in the chat and open in a zoomable viewer, while videos
and other files open in the system's default app (downloading first if
needed). The small download button on the card, and *Save a copy…* in the
viewer, still ask where to save a copy. A complete existing copy is
reused, and a different file with the same name is never overwritten (a
suffixed name is used instead). Files live in the server's data volume
under `files/` and disappear with their message when an ephemeral
channel expires.

**Personal sounds.** The Profile page has a *Soundboard* with a switch
per event (join, leave, AFK). Put an MP3 named `join.mp3`, `leave.mp3` or
`afk.mp3` in the `sounds/` folder next to the app binary (the page shows
the exact path), switch it on and press *Apply sounds*. The file is
stored per account and every client fetches it once per revision into
its own cache, then plays it locally when you join, leave or go away —
it is never mixed into the voice stream. Without a custom sound the
built-in join/leave chime is used; AFK stays silent. *Mute everything*
silences personal sounds too. Installs and in-app updates keep the
folder.

## Troubleshooting

| symptom | meaning / fix |
|:--|:--|
| `Missing shared libraries` from install.sh | install the packages it names |
| "Server certificate changed" prompt | the pin no longer matches. Compare the fingerprint it shows against the server's startup log; *Trust new certificate* only if they agree |
| connect fails immediately | wrong port (remember it is UDP), or the server's firewall |
| join a channel, no sound | check the system mixer; joining opens the default devices |
| share asks nothing / `portal` error | install the ScreenCast backend for your desktop and restart `xdg-desktop-portal` |
| a watched share is black | sender side: the share's `encoder ready` line; receiver side: frames arriving but not decoding means keyframe/stream shape |
| hardware encoding switch missing | the build has no backend: Linux needs the `hw-encode` build feature and a VAAPI encoder (`vainfo`); Windows/Android `video` builds show it when the platform API exists |
| share starts but looks blocky after picking a cap | the cap scales the capture down on the CPU; pick *Source* or a larger height on a slow machine |
| *Source* on a 1440p/4K display streams 1080p | the software encoder's ceiling (see *Screen share*); enable *Hardware encoding* to send the full size |
| a share stutters while the sender's CPU is busy | software 1080p30 is near the limit on eight cores (~19 ms per frame, p95 ~35 ms). Lower the share height/frame rate, or use hardware encoding |
| a viewer hears their own voice in the shared stream | in the app this should not happen: share audio only captures the selected apps (never the whole output, never Parley), a vanished app stream waits for the app instead of falling back, and the app list is refreshed live in *Share screen* and *Manage stream*. Use *Manage stream* → *Share audio* to check which apps are ticked. The whole-output path remains only on the CLI's `--share-audio`, whose monitor includes our playback; its guard subtracts this client's own playback, but a **second** Parley instance playing to the same sink defeats it |
| a share stutters while the **viewer's** CPU is busy | the viewer drops stale incomplete groups and resumes at the next keyframe, and its five-second report steers the publisher's FPS-first adaptive controller. The server does not transcode. The `video: viewer sustaining … fps` line names the decode rate; if it stays low at a small share, the machine has no decode headroom left |
| own preview stays black | frames are only produced once capture delivers its first buffer — check the `share: encoder ready` line |
| a share's tile says "connecting…" | the first decoded frame has not reached the display yet; if it stays there, check the receiver's `video:` lines |
| *Check for updates* reports "no releases at …" | no `v*` release is published yet, or the GitHub API is rate-limiting. The check reads `releases/latest`, which needs no token and no account |
| the update card says this copy is not writable | it is a package-manager install (`/opt/parley`); update with `pacman`/`yay`. Only a `install.sh` copy under `~/.local` is the app's to replace |
| an update downloads, the app closes and the old version opens again | the swap script force-closes a stuck process, starts the new build, and rolls back to the old one if it exits immediately; the reason is in `~/.cache/parley/update.log` (`%LOCALAPPDATA%\parley\update.log` on Windows). Settings → Updates also shows that the last handoff did not finish. Send that log from Settings → Support › Report a problem |
| others hear me but I hear nothing | the native device thread watches the render callback and stream errors, and reopens the audio devices automatically after a device switch, driver reset or another application taking the output. If it persists, the `voice:` lines are in the report's `rust-current.log` |
| I deafened but can still unmute my mic | while deafened the mic/AFK buttons are replaced by a disabled *Deafened* label; only the headset button undeafens, restoring both directions |
| no system banner when someone pokes me | it is opt-in: Settings → Notifications › *Poke notifications*. Linux needs a running notification service; the in-app notice and the cue work without it |
| no system banner for new chat messages | check Settings → Notifications › *Chat notifications* (on by default). On Android 13+ allow notification permission; the system may also hide Parley's channel in its notification settings |
| no tray icon when the tray dashboard is on | check Settings → System tray is on and the desktop panel has a tray host (StatusNotifierItem/AppIndicator, or legacy tray icons); the app hides the icon immediately when the switch is off |
| a global shortcut does nothing | check the combo is saved in Settings → Keyboard shortcuts and not duplicated; on Linux the desktop needs a GlobalShortcuts portal backend (Hyprland and KDE provide one) — the desktop may also ask you to confirm or reassign the shortcut when it changes |
| Share screen › *Camera* says no usable camera | Parley checks every `/dev/video*` node, including virtual cameras, and supports raw formats beyond YUYV (UYVY, NV12/NV21, YU12/YV12, RGB/BGR, GREY). The error names each device and the formats it offers; an MJPEG-only camera is not supported |
| *Apply sounds* says a file is missing | the MP3 must be named exactly `join.mp3`/`leave.mp3`/`afk.mp3` in the folder the Profile page prints, and edited files need another *Apply* |
| a chat file card will not download | the message expired (24 h ephemeral, unless pinned) or the server's disk is full — the server log names the missing id |

Logs: run `~/.local/opt/parley/parley` from a terminal to see
`video:`/`voice:`/`window:` lines; the login page shows the build
version. The app also keeps `logs/session-current.log` under its data
directory (`%APPDATA%\parley` on Windows, `$XDG_CONFIG_HOME/parley` or
`~/.config/parley` elsewhere) and rotates the previous session to
`session-previous.log`, so a hard crash is still reportable. The native
voice log is `logs/rust-current.log` beside it. Settings → Support ›
*Report a problem* saves all of these with `system.txt` (distro, desktop,
audio/video drivers, PipeWire/Pulse state) and an optional screenshot in
`reports/parley-report-…`, then opens a prefilled GitHub issue. GitHub
requires an account to submit; use *Save report* or *Copy summary* when
signing in is not possible.
