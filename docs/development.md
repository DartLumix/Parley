# Development

## Layout

```
proto/                  .proto files — protocol source of truth
crates/
  parley-proto/         wire types, framing, media and MoQ catalog glue
  parley-core/          shared session I/O, audio pipeline, encoder trait, H.264
  parley-server/        QUIC listener, TLS, config, routing (+ parley-adduser)
  parley-client/        terminal client + reusable capture/audio modules
app/                    Flutter desktop client (Rust bridge in app/rust)
deploy/                 the released compose file and env template
packaging/              install.sh, icon, quickstart shipped in the tarball
tools/                  hw-probe.sh, e2e-container.sh, package-*.sh
docs/                   see docs/README.md
vendor/moq-vaapi/       patched VA-API crate (see vendor/README.md)
```

## Dependencies

Arch / CachyOS:

```sh
sudo pacman -S --needed base-devel clang cmake meson ninja nasm pkgconf \
    gtk3 libva libva-utils pipewire alsa-lib rustup ffmpeg mpv git
```

Ubuntu 22.04+:

```sh
sudo apt install clang cmake ninja-build meson nasm pkg-config libclang-dev \
    libgtk-3-dev liblzma-dev libpipewire-0.3-dev libasound2-dev libva-dev
```

The WebRTC AEC is built from source (`bundled`) — hence meson, ninja,
a C++ toolchain and libclang — so the binaries carry no system WebRTC
dependency. The **server** is a zero-transcode relay and links no codec;
the Docker image still carries a C/C++ toolchain because `audiopus_sys`
builds Opus through CMake. One caveat: the crate prefers a **system abseil >= 20240722**
when pkg-config finds one (Arch ships it; Ubuntu does not) and otherwise
fetches abseil via a meson wrap during the build. A local packaging run
on such a machine produces a binary that links system absl; the release
CI has no system abseil, which is why released tarballs are
self-contained. `tools/package-client.sh` warns when it sees that.

The crate configures with `meson setup --reconfigure`, which Ubuntu
22.04's meson 0.61 rejects on a fresh build dir ("Directory does not
contain a valid build tree"). Install meson from pip (>= 1.0) on 22.04;
the release workflow does exactly that.

Opus follows the same rule: on glibc Linux `audiopus_sys` links the
system `libopus.so` unless `LIBOPUS_STATIC=1` is set. The release job
sets that plus `LIBOPUS_NO_PKG=1` so the bundled Opus is built (cmake
< 4 — its CMakeLists predates policy 3.5) and linked statically, which
24.04's non-PIC `libopus.a` cannot be.

Bundled Opus and CMake 4: audiopus_sys builds Opus 1.3, whose
`CMakeLists.txt` says `cmake_minimum_required(VERSION 3.1)`, and CMake 4
refuses anything below 3.5 outright ("Compatibility with CMake < 3.5
has been removed"). Windows runners already ship CMake 4, and any
distribution rolling it forward will hit the same wall, so the builds
that use the bundled Opus set
`CMAKE_POLICY_VERSION_MINIMUM=3.5`. Both workflows set it in their
top-level `env`, so every job inherits it — including the ones that only
run tests and never install CMake themselves. Setting it yourself is
enough:

```sh
CMAKE_POLICY_VERSION_MINIMUM=3.5 LIBOPUS_NO_PKG=1 LIBOPUS_STATIC=1 \
    cargo build --release -p parley_flutter --features audio-device,aec
```

Building the shipping features also needs PipeWire >= 0.3.65 headers:
pipewire-rs uses `spa_video_info_raw.flags`, which 22.04's 0.3.48 does
not have. 24.04 (1.0.5) is therefore the build and runtime baseline for
the release client; 22.04 builds everything except `screen-capture`.

## Everyday commands

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# server (dev): listens on :4443, data/ holds cert+key+db
PARLEY_ADMIN_PASSWORD=secret cargo run -p parley-server

# terminal client
cargo run -p parley-client --features audio-device,aec,video,screen-capture \
    -- --server 127.0.0.1:4443 --user alice --password 'secret'
```

Feature flags (all default-off so CI and the musl server build never
link device libraries):

| feature | what it adds |
|:--|:--|
| `audio-device` | cpal I/O (WASAPI on Windows) |
| `aec` | WebRTC AEC/NS/HPF on the mic path — Unix-only build deps |
| `aec-rust` | the same DSP from the pure-Rust AEC3 port — what Windows builds |
| `video` | openh264 encode/decode + the video receive hub |
| `screen-capture` | capture + share audio: portal/PipeWire (Linux), WGC/WASAPI (Windows) |
| `vaapi` | Linux VA-API encode/decode via the vendored crate (`--hw-encode`); Windows Media Foundation and Android MediaCodec ride in `video` builds |

## Flutter client

```sh
cargo build --release -p parley_flutter \
    --features audio-device,aec,video,screen-capture,hw-encode
cd app
flutter pub get
flutter run --release -d linux        # or: flutter build linux --release
```

The Rust half must match the Flutter mode: the runner installs the
cargo `debug` cdylib for a debug Flutter build and `release` otherwise.
Mixing them bundles the wrong library — the failure mode is a stale or
broken app. A debug Rust build is also too slow for real-time 1080p
encoding (the pause/renegotiate loop documented in
[two-machine-demo.md](two-machine-demo.md)).

Codegen: after editing `app/rust/src/api/`, run
`flutter_rust_bridge_codegen generate` and commit the generated Dart.
Keep bridge signatures to plain types — opaque Rust types in a
signature break the generated code.

Checks: `flutter analyze`, `flutter test`, plus a launch (`flutter run`)
for anything touching the GTK window, the texture bridge or the audio
devices.

### Windows client

The second desktop target builds `audio-device` (WASAPI), `video` and
`aec-rust`. One feature is left off, and it is not a packaging choice:

- **`aec`** — `webrtc-audio-processing-sys` copies its sources with
  `cp -a` and configures them with meson into Unix-shaped install
  paths, so the C++ APM has never been built on Windows. Windows takes
  the other backend instead: **`aec-rust`**, Sonora's pure-Rust port of
  the same AEC3 pipeline (AEC3 + noise suppression + high-pass).
  `aec.rs` picks it by feature and keeps one API, so the call sites and
  the synthetic-echo test are the same on both platforms; what differs
  is the filter implementation. Pure Rust also means the Windows
  backend is testable on Linux:

  ```sh
  cargo test -p parley-client --features audio-device,aec-rust
  ```

  Enabling `aec` and `aec-rust` together is a compile error, so a build
  cannot compile one and silently run the other.
- **`screen-capture`** — one feature, two backends, chosen by target.
  Linux is the portal + PipeWire path; app share audio uses one
  `DONT_RECONNECT` capture stream per selected app node (locked by app
  key, reconciled live, never the default sink). Windows is Windows
  Graphics Capture (system picker, BGRA frames, 1 Hz keepalive for a
  still desktop) with WASAPI process loopback for share audio: one
  client per selected app PID, reconciled live (Windows 10 2004+). The
  CLI's `--share-audio` keeps the whole-output loopback tap with the
  echo guard; the app never uses it.
  `screen_share_supported()` is therefore true on both desktop targets;
  the flag still exists for builds that leave the feature out. Watching
  shares is `video`, a separate feature.

Hardware encode/decode uses the platform backend: Media Foundation on
Windows and MediaCodec on Android, both enabled by default and falling
back to openh264 when the machine has no usable encoder. The custom
title bar is Linux-only: the Windows runner keeps its native frame. The
window channel (`parley/window`) is implemented on both, so the
fullscreen viewer takes the real window fullscreen on Windows too.

```sh
cargo build --release -p parley_flutter --features audio-device,aec-rust,video,screen-capture
cd app
flutter config --enable-windows-desktop
flutter pub get
flutter build windows --release
# app/build/windows/x64/runner/Release/parley.exe, with
# parley_flutter.dll installed next to it (windows/runner/CMakeLists.txt)
```

The bundle must be built on Windows (MSVC + the Windows SDK); it cannot
be cross-compiled from Linux. CI builds it on `windows-latest`
(`.github/workflows/ci.yml`) and the release workflow attaches the zip.
The app's config (remembered session, TOFU pins) lives in
`%APPDATA%\parley`, not the current directory.

## Native / hardware

- `tools/hw-probe.sh` — driver and encoder probe, keyframe shape,
  per-profile rates; `--encode h264` prints a RESULT line.
- Measurements and transcripts: [hd-encode-runs.md](hd-encode-runs.md).
- VAAPI is opt-in on Linux; machines inside the known driver window must
  not enable hardware encoding (see the runbook). Windows Media
  Foundation and Android MediaCodec are the normal path and fall back at
  runtime.

## Container

```sh
docker build -t parley:local .
cargo build --release -p parley-client
tools/e2e-container.sh          # builds, boots both UDP listeners, adduser, two logins, negative
```

The root `docker-compose.yml` builds and runs from a checkout;
`deploy/compose.yaml` runs the released image.

## Tests worth knowing

| test | what it protects |
|:--|:--|
| `parley-core` video tests | MoQ/media framing, adaptive controller, hardware conversion and decoder fallback |
| `parley-core` `video_receive` tests | display hub: one stale frame after a stop (the ghost card) |
| `parley-server/tests/transport.rs` | SFU routing, scoping, presence, generations |
| `parley-client/tests/aec.rs` | synthetic echo cancellation, no hardware needed |
| `parley-client/tests/share_echo.rs` | share-audio digital guard: own playback subtracted, other audio preserved |
| `parley-core/tests/vaapi_*.rs` | hardware path (skipped without a capable GPU) |
| `app/test/` | window toolbar behaviour, login form |
