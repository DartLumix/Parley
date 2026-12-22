//! Phase 5d/6a/6.9: real screen capture, with a full stop/restart
//! lifecycle — plus share audio.
//!
//! Two backends, one pipeline. Linux goes through the XDG ScreenCast
//! portal (ashpd + PipeWire). Windows (`screen/win.rs`) goes through
//! Windows Graphics Capture — the system picker, BGRA frames with a row
//! stride, and a 1 Hz keepalive for a still desktop — and WASAPI
//! loopback for share audio (the default render device, or one process
//! loopback client per picked app). Both produce the same messages to
//! the encoder thread and the same interleaved stereo to the mux, so
//! pacing, the adaptive MoQ publisher and the echo guard are shared and
//! behave identically.
//!
//! ashpd drives the portal (user picks a monitor or window in the
//! compositor's picker) and hands back a PipeWire node id + fd. A
//! dedicated thread runs the pipewire loop; its process callback only
//! memcpy's the frame and try_sends it into a bounded channel — if the
//! encoder falls behind, frames are dropped, the pw graph is never
//! stalled. A second thread owns the encoder (5e: a Box<dyn
//! VideoEncoder> from create_encoder — VA-API where available, OpenH264
//! otherwise): encode → capped-VBR H.264 access unit → the room's MoQ
//! broadcast. The server only fans out; it never decodes the picture.
//!
//! 6a lifecycle: `start()` runs the portal dance, spawns both threads,
//! hands the portal Session to a supervisor task, and returns a
//! ShareHandle (keyframe pokes) + ShareController (stop requests).
//! The supervisor is the single owner of the Session (it's not Clone):
//! it selects over stop requests and the portal's Closed signal (the
//! user hitting stop in the desktop's sharing indicator), then tears
//! down in order — pw loop stop → thread joins → session close — and
//! reports ShareEvent::Ended. Only after Ended does the client send
//! StopShare on the control stream, so no media group can follow the
//! stop notice.
//!
//! The pw thread runs the loop as iterate(Finite(100 ms)) + a stop
//! flag instead of run(): MainLoopBox is !Sync, so quit() can't be
//! called from another thread. A 100 ms poll costs nothing (the loop
//! is otherwise idle) and stop latency is bounded by one slice. All
//! Box wrappers (StreamBox/CoreBox/ContextBox/MainLoopBox) destroy
//! their C objects on Drop, in exactly the reverse of declaration
//! order — teardown is scope exit.
//!
//! Encoder-thread output discipline (learned the hard way):
//! - Rate pacing: mpv plays piped rawvideo at its declared fps (30);
//!   encoding faster than that accumulates unbounded queue drift
//!   (~3 s glass-to-glass measured over one session). Sleep to the
//!   interval — never drop for rate.
//! - Skip-to-newest: damage bursts queue stale captures; encoding one
//!   while a fresher sits behind it wastes ~30 ms of CPU on the past.
//!
//! Keyframe-on-join: main.rs holds a ShareHandle and pokes it when a
//! VoiceState says a viewer joined — drop-until-IDR would otherwise
//! cost a late joiner up to one full intra period (2 s). The request
//! rides an Arc<AtomicBool>, NOT the frame channel — a bounded media
//! channel silently swallows try_send'd control under saturation.
//!
//! Only BGRx and BGRA are requested — both are byte-compatible with
//! the BGRA input the encoders take. The wire format is untouched;
//! the negotiated size is whatever the compositor serves (the viewer
//! sizes itself from the H.264 SPS).
//!
//! 7j DMA-BUF capture (`--dmabuf`, behind the `vaapi` feature) is the
//! other half of that request: instead of asking for a shared-memory copy
//! and encoding it, the stream asks for the compositor's OWN buffers (a
//! `Buffers` param whose memory-type mask is `1 << SPA_DATA_DmaBuf`, plus
//! the format's modifier property) and the encoder imports the descriptor.
//! No pixels cross the CPU on that path.
//!
//! The catch that shapes the code: PipeWire guarantees a buffer only until
//! the process callback queues it back, and an import is read by the GPU
//! later. So in DMA-BUF mode the encoder lives ON THE CAPTURE THREAD
//! (`UserData::inline`) and the frame is encoded inside the callback — the
//! buffer cannot be handed to another thread and forgotten. That is also
//! why pacing there drops an early frame instead of sleeping: there is no
//! queue to sleep in front of. The memfd path keeps its channel and its
//! separate encoder thread, unchanged.
//!
//! A request this build or run cannot honor is refused before the portal
//! opens (`start`), because a silent downgrade would be measured as
//! zero-copy while copying.
//!
//! Share audio (6.9): `--share-audio` captures the DEFAULT OUTPUT via
//! PipeWire's native `stream.capture.sink` (no portal involvement —
//! the xdg ScreenCast spec has no audio; see the handoff ledger). The
//! capture is THIS OUTPUT'S audio, not a specific window's (PipeWire
//! monitor scope; documented product behavior). It rides the music
//! profile: stereo, 256 kbps, no FEC/ladder — share audio is
//! fidelity-class content. The mux ([system + mic] → one stream) lives
//! here too; main.rs routes the mic to it via a tee while sharing.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(target_os = "linux")]
use ashpd::desktop::{
    PersistMode,
    screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType},
};
#[cfg(target_os = "linux")]
use futures_util::StreamExt;
use parley_core::adaptive::{AdaptiveScreenController, EncoderDecision, FrameSample};
use parley_core::audio::pipeline::SendPipeline;
use parley_core::moq_media::{MoqEndpoint, MoqVideoPublisher, ShareKind};
use parley_core::video::{VideoEncoder, create_encoder_auto, target_fps};
#[cfg(target_os = "linux")]
use pipewire as pw;
#[cfg(target_os = "linux")]
use pw::properties::properties;
#[cfg(target_os = "linux")]
use pw::spa;
#[cfg(target_os = "linux")]
use std::os::fd::OwnedFd;

#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::{list_audio_players, start, start_camera, start_overlay};
#[cfg(target_os = "linux")]
mod camera;
#[cfg(target_os = "linux")]
pub use camera::{start_camera, start_overlay};
#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
pub use android::{
    android_capture_ended, android_capture_failed, android_push_frame, android_push_yuv_frame,
    list_audio_players, start, start_camera,
};

/// Whether this build has a camera source. Linux captures V4L2 directly;
/// Windows uses Media Foundation (beta: it can fail on a device whose
/// driver exposes no RGB32 mode, in which case the share continues with
/// the screen only).
pub fn camera_share_supported() -> bool {
    true
}

/// The newest camera frame for a screen share's overlay. The screen
/// encoder copies it into the bottom-right of every frame it sends; the
/// camera keeps running at its own rate, so a slow screen frame never
/// blocks the camera and a stalled camera simply stops updating the
/// overlay after one second.
#[derive(Clone)]
pub struct CameraOverlay {
    frame: Arc<Mutex<Option<OverlayFrame>>>,
}

struct OverlayFrame {
    data: Arc<Vec<u8>>,
    width: usize,
    height: usize,
    at: std::time::Instant,
}

#[cfg_attr(target_os = "android", allow(dead_code))]
impl CameraOverlay {
    pub fn new() -> Self {
        Self {
            frame: Arc::new(Mutex::new(None)),
        }
    }

    fn publish(&self, data: Arc<Vec<u8>>, width: usize, height: usize) {
        *self.frame.lock().unwrap() = Some(OverlayFrame {
            data,
            width,
            height,
            at: std::time::Instant::now(),
        });
    }

    fn clear(&self) {
        *self.frame.lock().unwrap() = None;
    }

    /// A frame younger than one second, or None. A camera that was
    /// unplugged must not leave its last picture frozen on the stream.
    fn latest(&self) -> Option<(Arc<Vec<u8>>, usize, usize)> {
        let slot = self.frame.lock().unwrap();
        let frame = slot.as_ref()?;
        (frame.at.elapsed() < Duration::from_secs(1))
            .then(|| (frame.data.clone(), frame.width, frame.height))
    }
}

impl Default for CameraOverlay {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "linux")]
use crate::ShareEvent;

/// Messages from the capture thread to the encoder thread. One channel
/// keeps them ordered — format always arrives before frames.
enum ToEncoder {
    /// Negotiated stream format.
    Negotiated { width: u32, height: u32, fps: f64 },
    /// 7g: one BGRx/BGRA frame AS MAPPED — row stride kept (bytes),
    /// padding bytes included. The encoder converts in place from the
    /// buffer via the strided SIMD path; no tight repack here.
    ///
    /// `Arc` because two sources feed this channel on Windows: the
    /// capture callback (on every change) and a 1 Hz keepalive that
    /// repeats the newest frame while the desktop is static. A repeated
    /// frame then costs an atomic increment, not a second copy of a
    /// 1440p buffer.
    Frame { data: Arc<Vec<u8>>, stride: usize },
}

/// Handle for poking the capture pipeline from the control reader
/// (keyframe-on-join). NOT a channel message: the frame channel is
/// saturated under load and try_send would silently drop the request —
/// an atomic flag cannot be lost.
#[derive(Clone)]
pub struct ShareHandle {
    flag: Arc<AtomicBool>,
    /// The MoQ publisher, shared with the share-audio mux so its Opus
    /// track lives on the same broadcast and clock as the video.
    pub moq: Option<MoqVideoPublisher>,
}

impl ShareHandle {
    /// Ask the encoder to emit an IDR next — a late viewer's
    /// drop-until-IDR wait collapses from up to 2 s to ~RTT.
    pub fn force_keyframe(&self) {
        self.flag.store(true, Ordering::Relaxed);
    }
}

/// What the sharer asked for before the portal opened (the app's
/// "share screen" dialog). Both are CAPS, never upscales: the encoder
/// is created at the capture's own size unless `max_height` lowers it,
/// and the stream paces at the compositor's rate unless `max_fps`
/// lowers it. A share that cannot honour the request still runs —
/// unlike `--dmabuf`, nothing here changes the pixels' route, only
/// their size and rate.
#[derive(Debug, Clone, Default)]
pub struct ShareOptions {
    /// Height cap for the encoded frame. The capture's aspect ratio is
    /// preserved; a capture already at or below it is untouched.
    pub max_height: Option<u32>,
    /// Frame rate cap for the encode/pacing loop.
    pub max_fps: Option<f64>,
    /// Put the camera in the bottom-right corner of a SCREEN share. A
    /// standalone camera share ignores this. The camera runs on its own
    /// thread; if it cannot open, the screen share still starts.
    pub camera_overlay: bool,
    /// Where the control plane said the room's MoQ listener lives.
    /// `None` keeps this build from offering a share (a server without
    /// the media plane has nowhere to fan out H.264).
    pub moq: Option<MoqEndpoint>,
    /// Broadcast room and kind (screen vs camera).
    pub channel_id: u64,
    pub share_kind: ShareKind,
}

/// One application's playback, as the platform's audio graph exposes
/// it. Capturing one of these taps THAT app's audio and nothing else —
/// which is why the echo cannot come back: Parley's own playback is a
/// different node/process, is never a target, and is filtered out of the
/// picker (see [`list_audio_players`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioPlayer {
    /// Capture target: a PipeWire global id on Linux, a process id on
    /// Windows (WASAPI process loopback). Unique even when two clients
    /// share a name, which is why the target is an id and not a name.
    pub id: u32,
    /// Stable identity of the application behind this playback stream.
    /// The share selects by THIS, not by the transient node id: when the
    /// app's audio node disappears (a paused browser, a game that splits
    /// its soundtrack) the selection stays and the capture re-attaches
    /// when the app creates a node again. Linux groups one app's streams
    /// under one key; Windows uses the process id.
    pub key: String,
    /// Platform node/process name, for logs (not unique: see `id`).
    pub name: String,
    /// What the picker shows: `application.name` on Linux (falling back
    /// to the process binary, then the node name), the executable on
    /// Windows.
    pub app: String,
    /// A second line that keeps two same-named players apart — the
    /// node description on Linux, the owning PID on Windows.
    pub description: String,
}

/// Where a share's audio comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareAudio {
    /// The default output: everything this machine plays (the PipeWire
    /// monitor on Linux, WASAPI render loopback on Windows), Parley
    /// included — the CLI builds use this with the echo guard. The
    /// Flutter app never does: it always selects application keys.
    Output,
    /// Applications from the live selection (`ShareAudioTap::selection`),
    /// locked by [`AudioPlayer::key`]. Parley's own node is never
    /// captured, and there is no whole-output fallback.
    Players,
}

/// The app-audio selection of a running share: on/off plus the stable
/// application keys to capture. Shared between the bridge (which edits
/// it from the manage-stream dialog) and the audio capture thread (which
/// reconciles its per-app taps against it while the share runs).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShareAudioSelection {
    pub enabled: bool,
    pub keys: Vec<String>,
}

/// A share's audio tap: the source, the channel the mux drains, and
/// (for `Players`) the live selection the capture thread follows.
/// Dropping the sender is what tells the mux the share's audio ended.
pub struct ShareAudioTap {
    pub source: ShareAudio,
    pub tx: SyncSender<Vec<f32>>,
    pub selection: Arc<Mutex<ShareAudioSelection>>,
}

impl ShareAudioTap {
    /// Whole-output tap (the CLI's `--share-audio`, echo-guarded).
    pub fn output(tx: SyncSender<Vec<f32>>) -> Self {
        Self {
            source: ShareAudio::Output,
            tx,
            selection: Arc::new(Mutex::new(ShareAudioSelection::default())),
        }
    }

    /// Per-application tap: captures whatever `selection` names, live.
    pub fn players(tx: SyncSender<Vec<f32>>, selection: Arc<Mutex<ShareAudioSelection>>) -> Self {
        Self {
            source: ShareAudio::Players,
            tx,
            selection,
        }
    }
}

/// One preview frame for the sharer's own view: RGBA, tightly packed,
/// in the stream's own shape (see [`preview_target`]). Borrowed from the
/// preview thread's reusable canvas — valid for the duration of the
/// callback only.
pub struct PreviewFrame<'a> {
    pub width: usize,
    pub height: usize,
    pub rgba: &'a [u8],
}

/// The shape of the running share — the STREAM's pixels, after the
/// profile's own size cap and the dialog's — and the rate it is really
/// being sent at. Sent on the encode thread at every format change and
/// then once a second while the measured rate differs from the last
/// one reported.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StreamInfo {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
}

/// What the app can observe about a running share: the sharer's own
/// preview, plus the metadata the UI shows. Implemented by the desktop
/// bridge; the terminal client passes `None`.
///
/// Everything here runs on the share's own threads. `stream_info` is
/// called at format negotiation; preview frames come from a DEDICATED
/// thread, never the encoder's, so a slow texture can never delay a
/// datagram.
pub trait ShareTap: Send + Sync {
    /// Whether the sharer wants their own frames right now. Checked on
    /// the encode thread before a frame is even cloned, so turning the
    /// preview off stops all of its work, not just its display.
    fn preview_enabled(&self) -> bool {
        true
    }

    /// The stream's shape, or the rate it is really being sent at:
    /// called at every format negotiation (and on a capture resize),
    /// then about once a second when the measured rate moves — a card
    /// that showed the negotiated ceiling would claim 60 fps while the
    /// encoder sent 47. Called even while the preview is off.
    fn stream_info(&self, _info: StreamInfo) {}

    /// One finished preview frame. Must not block: the preview thread
    /// is the only caller and drops a frame rather than queueing.
    fn preview_frame(&self, _frame: PreviewFrame<'_>) {}
}

/// The app's tap into a running share (see [`ShareTap`]).
pub type PreviewSink = Arc<dyn ShareTap>;

/// The preview canvas a texture is seeded with, before the stream's
/// first frame says what shape it really is. The provider carries each
/// frame's own dimensions, so this is a placeholder rather than a size:
/// a share started on a 21:9 window replaces it immediately.
pub const PREVIEW_WIDTH: usize = 640;
pub const PREVIEW_HEIGHT: usize = 360;

/// Ceiling for the preview canvas. The canvas FOLLOWS the stream (see
/// [`preview_target`]) so the sharer's own view is as sharp as what
/// viewers get; a fixed 640×360 canvas was cheap and stable but made
/// the sharer's own picture look soft in its own window and unusable on
/// a fullscreen page (a 3440×1440 capture was squeezed into 640×268
/// inside black bars, then blown back up to fill the screen). A 4K or
/// ultrawide stream stops here instead, at the same aspect: 2560×1440
/// is 14 MB, which the preview thread owns and reuses, and the picture
/// is as sharp as what the encoder actually sends.
pub const PREVIEW_MAX_WIDTH: usize = 2560;
pub const PREVIEW_MAX_HEIGHT: usize = 1440;

/// Preview cadence: the share's own rate, so the preview is the one
/// place a sharer can judge whether the stream is smooth. The scaling
/// runs on its own thread (see [`spawn_preview_thread`]) with a
/// latest-wins hand-off, so it costs the encode loop nothing and a slow
/// preview can only drop preview frames.
const PREVIEW_INTERVAL: Duration = Duration::from_millis(16);

/// How long a capture may deliver nothing before the encoder repeats its
/// last frame.
///
/// Screen capture is damage-driven, not clock-driven: xdg-desktop-portal /
/// PipeWire and Windows Graphics Capture both send a frame only when the
/// captured surface CHANGES. A still desktop legitimately emits nothing
/// for minutes. Viewers use packet arrival as the share's heartbeat (see
/// the bridge's watchdog), so without a repeat they would hide a perfectly
/// healthy stream after a few still seconds. One tiny P-frame a second
/// keeps the transport alive and costs almost nothing for the same image.
const FRAME_KEEPALIVE: Duration = Duration::from_millis(1000);

/// Wall-clock IDR cadence.
///
/// The encoder's `intra_frame_period` is counted in FRAMES, which is the
/// wrong clock for a damage-driven source: a still screen fed at the 1 Hz
/// keepalive above would only produce an IDR once a minute, so a viewer
/// that lost a packet could wait that long to recover. Forcing one every
/// two seconds keeps the recovery window bounded in real time.
const KEYFRAME_EVERY: Duration = Duration::from_secs(2);

/// Live controls for a running share, shared with the encoder thread
/// and the audio capture thread. The manage-stream dialog writes these;
/// nothing here restarts the broadcast or the capture session.
#[derive(Clone)]
pub struct ShareControls {
    /// Height cap, 0 = the capture's own size.
    pub max_height: Arc<AtomicU32>,
    /// Frame-rate cap, 0 = the capture's own rate.
    pub max_fps: Arc<AtomicU32>,
    /// Live app-audio selection; `None` on a camera share (no audio).
    pub audio: Option<Arc<Mutex<ShareAudioSelection>>>,
}

impl ShareControls {
    pub fn new(options: &ShareOptions, audio: Option<Arc<Mutex<ShareAudioSelection>>>) -> Self {
        Self {
            max_height: Arc::new(AtomicU32::new(options.max_height.unwrap_or(0))),
            max_fps: Arc::new(AtomicU32::new(
                options
                    .max_fps
                    .filter(|f| *f > 0.0)
                    .map_or(0, |f| f.round() as u32),
            )),
            audio,
        }
    }
}

/// Stop switch for a running share, plus the live controls used to
/// change its caps and app-audio selection without stopping it.
///
/// `request_stop` only ASKS: completion is reported later as
/// ShareEvent::Ended (after full teardown), and only then does the
/// client send StopShare — so no video datagram can follow the stop
/// notice. Returns false if the supervisor is already gone (Ended was
/// sent or is on its way).
#[derive(Clone)]
pub struct ShareController {
    stop_tx: tokio::sync::mpsc::UnboundedSender<()>,
    controls: ShareControls,
}

impl ShareController {
    pub fn request_stop(&self) -> bool {
        self.stop_tx.send(()).is_ok()
    }

    /// Change the running share's caps. The encoder thread picks them up
    /// on its next frame and rebuilds the encoder at the new size/rate
    /// with a fresh IDR; the MoQ broadcast and watchers stay connected.
    pub fn set_video_caps(&self, max_height: Option<u32>, max_fps: Option<f64>) {
        self.controls
            .max_height
            .store(max_height.unwrap_or(0), Ordering::Relaxed);
        self.controls.max_fps.store(
            max_fps.filter(|f| *f > 0.0).map_or(0, |f| f.round() as u32),
            Ordering::Relaxed,
        );
    }

    /// Replace the app-audio selection of the running share. Returns
    /// false on a share with no audio controls (a camera share).
    pub fn set_share_audio(&self, enabled: bool, keys: Vec<String>) -> bool {
        let Some(audio) = &self.controls.audio else {
            return false;
        };
        let mut selection = audio.lock().unwrap();
        selection.enabled = enabled;
        selection.keys = keys;
        true
    }

    /// Whether this share carries a share-audio participant (screen
    /// shares do; camera shares do not).
    pub fn has_audio(&self) -> bool {
        self.controls.audio.is_some()
    }
}

/// Listener user data, owned by the pw loop thread.
#[cfg(target_os = "linux")]
#[cfg_attr(not(feature = "vaapi"), allow(dead_code))]
struct UserData {
    format: spa::param::video::VideoInfoRaw,
    accepted: bool,
    width: u32,
    height: u32,
    tx: SyncSender<ToEncoder>,
    /// True while a copied frame is queued or being encoded. Checked
    /// BEFORE the pixel copy so a 144 Hz compositor cannot make the
    /// capture thread copy frames the bounded channel will discard.
    pending: Arc<AtomicBool>,
    /// Cumulative capture frames skipped because the encoder was busy.
    /// Read by the governor as the "source is active and the encoder is
    /// behind" signal; a still screen never increments it.
    capture_drops: Arc<AtomicU64>,
    drops: u64,
    /// Wakes the share supervisor when PipeWire reports an error state.
    /// A proof-of-life timer is not enough: an errored stream can keep
    /// the thread alive while producing nothing, which used to look like
    /// a share that silently stopped.
    die: tokio::sync::mpsc::UnboundedSender<()>,
    /// 7j: DMA-BUF capture. Some ONLY in that mode, and in that mode it
    /// also holds the encoder: the producer's buffer is guaranteed valid
    /// only until this callback queues it back, so the GPU has to be done
    /// with it before we return — which means encoding here, not on the
    /// encoder thread. `None` keeps the proven memfd + channel path.
    inline: Option<ShareEncoder>,
    /// Pixel format of the DMA-BUF the producer negotiated, as a
    /// `DRM_FORMAT_*` code. Only meaningful with `inline`.
    drm_format: u32,
    /// The negotiated format modifier, passed through to the importer.
    modifier: u64,
}

/// Everything the sender half needs, shared by both capture paths.
///
/// The memfd path owns one on `encoder_thread`; the DMA-BUF path owns one
/// inside the PipeWire listener (see `UserData::inline`). One
/// implementation, so a fix to pacing, the ladder, timestamps or
/// fragmentation reaches both.
struct ShareEncoder {
    conn: quinn::Connection,
    /// Shared MoQ publisher. Screen video and share audio live in this one
    /// broadcast; the server only fans it out.
    moq: Option<MoqVideoPublisher>,
    /// FPS-first, resolution-second, bitrate-third adaptation.
    adaptive: AdaptiveScreenController,
    /// Decision from the previous frame, applied before this one encodes.
    pending_decision: Option<EncoderDecision>,
    /// A Stage-2 rebuild that failed and must be retried. Without this the
    /// controller has already moved to the new tier while the old encoder
    /// keeps running at the old size, and no later decision requests another
    /// rebuild.
    pending_resolution: Option<(u32, u32)>,
    /// This share's capture source produces DMA-BUF frames. Every encoder
    /// created for it must accept DMA-BUF directly; silently choosing the
    /// software backend would make every subsequent frame fail.
    requires_dmabuf: bool,
    /// A hardware encoder failed mid-stream and this share moved to the
    /// software backend; later rebuilds stay on software.
    software_fallback: bool,
    /// The previous capture buffer. The 1 Hz keepalive repeats the same
    /// `Arc`, which is exactly what “static screen” means here.
    last_capture: Option<Arc<Vec<u8>>>,
    static_scene: bool,
    encoder: Option<Box<dyn VideoEncoder>>,
    fps: f64,
    frame_id: u32,
    annexb: Vec<u8>,
    encoded: u64,
    stale_skipped: u64,
    window: std::time::Instant,
    /// Start of the last encode — what both pacing rules measure from.
    last_encode: Option<std::time::Instant>,
    /// When a keyframe was last put on the wire, for [`KEYFRAME_EVERY`].
    last_keyframe: std::time::Instant,
    die: tokio::sync::mpsc::UnboundedSender<()>,
    force_idr: Arc<AtomicBool>,
    /// The pre-share dialog's caps (see [`ShareOptions`]).
    options: ShareOptions,
    /// Live caps written by the manage-stream dialog.
    controls: ShareControls,
    /// The camera composited into the bottom-right corner, when this is
    /// a screen share with the overlay switched on.
    overlay: Option<CameraOverlay>,
    /// Reused canvas for the overlay composite: one copy of the capture
    /// per frame only while the overlay is on.
    overlay_buf: Vec<u8>,
    /// The sharer's own tap, when the app asked for one. Frames are
    /// handed to [`PreviewJob`], never scaled here.
    tap: Option<PreviewSink>,
    /// Hand-off to the preview thread (depth 1: a busy preview drops a
    /// frame instead of delaying the encoder).
    preview_tx: Option<SyncSender<PreviewJob>>,
    /// Capture dimensions of the frame currently being encoded (set by
    /// `negotiate`); the encoder may be smaller when `options` capped it.
    source: (usize, usize),
    /// Reused downscale target for a capped encode.
    scaled: Vec<u8>,
    /// When the last preview frame was handed off.
    last_preview: Option<std::time::Instant>,
    /// Capture frames the pw callback skipped because this encoder was
    /// busy (see `UserData::pending`). Cumulative.
    capture_drops: Arc<AtomicU64>,
    /// Frames sent in the last one-second measurement window, and the
    /// capture skips in that same window. The window is what keeps an
    /// old slow period from making a later still screen look overloaded.
    sent_last_second: u64,
    capture_skips_last_second: u64,
    last_capture_skips: u64,
    /// The encoder's own size, for the sharer's card (see
    /// [`StreamInfo`]) — the STREAM's shape, not the capture's.
    stream: (u32, u32),
    /// The rate the sharer's own card currently shows.
    shown_fps: f64,
    /// Frames this encoder actually sent over the last measurement
    /// second. The pace governor compares viewer reports to this, so a
    /// still source is not mistaken for a struggling viewer.
    sent_fps: f64,
    /// Frames sent, and when the current measurement second began: the
    /// card reports what this machine ACTUALLY delivers, not the profile
    /// it hoped for (a hardware share paced at 60 that encodes 47 must
    /// say 47).
    report_start: std::time::Instant,
    report_frames: u32,
}

/// One captured frame on its way to the preview thread. The pixels are
/// shared with the encoder (an `Arc` clone, not a copy), so a preview
/// costs the encode loop one atomic increment per frame and nothing
/// else.
struct PreviewJob {
    data: Arc<Vec<u8>>,
    stride: usize,
    width: usize,
    height: usize,
    /// The encoder's output size: the preview is drawn in the shape of
    /// what viewers receive, not in the shape of a fixed canvas.
    target: (usize, usize),
}

/// The preview thread: BGRA capture → RGBA canvas → tap, off the
/// encoder's timeline.
///
/// This is the whole point of the separate thread. Preview work used to
/// run inside `ShareEncoder::encode_bgra`, i.e. between two datagrams of
/// a 30 fps stream: a 1440p capture scaled to the canvas could push a
/// frame past its pacing deadline every 100 ms, which reads as a small
/// hitch. Here a slow preview can only drop preview frames.
fn spawn_preview_thread(tap: PreviewSink) -> SyncSender<PreviewJob> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<PreviewJob>(1);
    let spawned = std::thread::Builder::new()
        .name("parley-share-preview".into())
        .spawn(move || {
            // Opaque-black canvas, (re)allocated when the stream's shape
            // changes — the letterbox bars (a capture whose aspect the
            // encoder rounded) stay black without being rewritten per
            // frame, and a share that never changes size allocates once.
            let mut canvas: Vec<u8> = Vec::new();
            let mut size = (0usize, 0usize);
            while let Ok(job) = rx.recv() {
                if !tap.preview_enabled() {
                    continue;
                }
                let target = preview_target(job.target.0, job.target.1);
                if target != size {
                    canvas.clear();
                    canvas.resize(target.0 * target.1 * 4, 0);
                    for px in canvas.as_chunks_mut::<4>().0 {
                        px[3] = 255;
                    }
                    size = target;
                }
                if !render_preview(
                    &job.data,
                    job.width,
                    job.height,
                    job.stride,
                    &mut canvas,
                    target.0,
                    target.1,
                ) {
                    continue;
                }
                tap.preview_frame(PreviewFrame {
                    width: target.0,
                    height: target.1,
                    rgba: &canvas,
                });
            }
        });
    if let Err(e) = spawned {
        // No preview is a degraded UI, not a broken share: the encoder
        // keeps going and the sender just gets an empty channel.
        eprintln!("share: preview thread failed: {e}");
        let (tx, _rx) = std::sync::mpsc::sync_channel::<PreviewJob>(1);
        return tx;
    }
    tx
}

/// Dial the room's MoQ listener for one share. Screen audio is an Opus
/// track on the same broadcast; a camera share carries video only.
///
async fn connect_publisher(
    options: &ShareOptions,
    kind: ShareKind,
    with_audio: bool,
) -> Result<Option<MoqVideoPublisher>, String> {
    let Some(endpoint) = options.moq.as_ref() else {
        // A share has no second transport now: every screen/camera picture
        // and share-audio packet goes through the MoQ plane. Returning an
        // encoder with no destination made `start` report success and then
        // end on the first frame, which the UI read as a mysterious stop.
        return Err("server has no MoQ media plane".to_string());
    };
    let url = endpoint
        .publisher_url(options.channel_id, endpoint.user_id, kind)
        .map_err(|e| format!("moq publisher url: {e}"))?;
    let fps = options
        .max_fps
        .filter(|f| *f > 0.0)
        .map_or(60, |f| f.round() as u32);
    let controller = AdaptiveScreenController::new(1920, 1080, fps);
    let publisher = MoqVideoPublisher::connect(
        &url,
        &endpoint.fingerprint,
        &format!(
            "room/{}/user/{}/{}",
            options.channel_id,
            endpoint.user_id,
            kind_label(kind)
        ),
        controller,
        with_audio,
    )
    .await?;
    Ok(Some(publisher))
}

fn kind_label(kind: ShareKind) -> &'static str {
    match kind {
        ShareKind::Screen => "screen",
        ShareKind::Camera => "camera",
    }
}

/// The connection-side handles the capture thread needs when it owns the
/// encoder (DMA-BUF mode). Cloned from `start`'s arguments rather than
/// shared through a channel, because in that mode the capture thread IS the
/// encoding thread.
#[cfg_attr(not(feature = "vaapi"), allow(dead_code))]
struct ShareSenderArgs {
    conn: quinn::Connection,
    moq: Option<MoqVideoPublisher>,
    die: tokio::sync::mpsc::UnboundedSender<()>,
    force_idr: Arc<AtomicBool>,
    /// Capture frames dropped because the encoder was busy.
    capture_drops: Arc<AtomicU64>,
    options: ShareOptions,
    /// Live caps written by `ShareController::set_video_caps`.
    controls: ShareControls,
    /// The camera overlay's latest-frame slot, when the dialog asked for
    /// one and the camera opened. `None` on a camera-only share.
    overlay: Option<CameraOverlay>,
    /// Metadata + preview tap. Only the non-DMA-BUF path spawns the
    /// preview thread; the capture thread keeps the tap for `negotiate`.
    tap: Option<PreviewSink>,
    /// Set on the encoder thread by [`spawn_preview_thread`]; `None` on
    /// the DMA-BUF path, which has no CPU frame to preview.
    preview_tx: Option<SyncSender<PreviewJob>>,
}

/// The pipewire side, on its own thread: loop, stream, listener.
///
/// Setup outcome is reported through `setup` (a oneshot) so `start()`
/// can surface failures instead of stranding a live portal session.
/// After setup the loop polls in 100 ms slices until the stop flag is
/// set, then disconnects and returns (scope exit drops stream, core,
/// context, mainloop — in reverse declaration order, which is the
/// required C teardown order).
#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
fn pw_thread(
    node_id: u32,
    fd: OwnedFd,
    tx: SyncSender<ToEncoder>,
    pending: Arc<AtomicBool>,
    capture_drops: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    setup: tokio::sync::oneshot::Sender<Result<(), pw::Error>>,
    dmabuf: bool,
    sender: ShareSenderArgs,
) {
    let die = sender.die.clone();
    // MainLoopBox::new calls pw::init() itself (refcounted in C, no
    // deinit exists — repeated init across share restarts is the
    // designed pattern).
    let mainloop = match pw::main_loop::MainLoopBox::new(None) {
        Ok(m) => m,
        Err(e) => {
            let _ = setup.send(Err(e));
            return;
        }
    };
    let context = match pw::context::ContextBox::new(mainloop.loop_(), None) {
        Ok(c) => c,
        Err(e) => {
            let _ = setup.send(Err(e));
            return;
        }
    };
    let core = match context.connect_fd(fd, None) {
        Ok(c) => c,
        Err(e) => {
            let _ = setup.send(Err(e));
            return;
        }
    };

    // 7j: DMA-BUF mode builds its encoder HERE, on the thread that will
    // use it (libva contexts are thread-bound), and the format pod below
    // asks for the producer's own buffers. A request this build cannot
    // honor — no `vaapi` feature — was already refused by `start`.
    #[cfg(feature = "vaapi")]
    let inline = dmabuf.then(|| ShareEncoder::new(sender, true));
    #[cfg(not(feature = "vaapi"))]
    let inline = {
        let _ = (dmabuf, sender);
        None::<ShareEncoder>
    };

    let data = UserData {
        format: Default::default(),
        accepted: false,
        width: 0,
        height: 0,
        tx,
        pending: pending.clone(),
        capture_drops: capture_drops.clone(),
        drops: 0,
        die,
        inline,
        drm_format: 0,
        modifier: 0,
    };

    let stream = match pw::stream::StreamBox::new(
        &core,
        "parley-share",
        properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    ) {
        Ok(s) => s,
        Err(e) => {
            let _ = setup.send(Err(e));
            return;
        }
    };

    let _listener = match stream
        .add_local_listener_with_user_data(data)
        .state_changed(|_, user_data, old, new| {
            println!("share: pw stream {:?} -> {:?}", old, new);
            if matches!(new, pw::stream::StreamState::Error(_)) {
                eprintln!("share: pipewire stream failed — ending the share");
                let _ = user_data.die.send(());
            }
        })
        .param_changed(|_, user_data, id, param| {
            let Some(param) = param else {
                // The producer withdrew the format: stop treating the
                // buffers that follow as valid capture input.
                user_data.accepted = false;
                return;
            };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            let (media_type, media_subtype) = match spa::param::format_utils::parse_format(param) {
                Ok(v) => v,
                Err(_) => {
                    user_data.accepted = false;
                    return;
                }
            };
            if media_type != spa::param::format::MediaType::Video
                || media_subtype != spa::param::format::MediaSubtype::Raw
            {
                user_data.accepted = false;
                return;
            }
            if user_data.format.parse(param).is_err() {
                user_data.accepted = false;
                return;
            }
            let raw = user_data.format.format().as_raw();
            let bgra = raw == spa::param::video::VideoFormat::BGRA.as_raw();
            if !bgra && raw != spa::param::video::VideoFormat::BGRx.as_raw() {
                user_data.accepted = false;
                eprintln!("share: negotiated unsupported pixel format — refusing");
                return;
            }
            user_data.accepted = true;
            user_data.width = user_data.format.size().width;
            user_data.height = user_data.format.size().height;
            let fr = user_data.format.framerate();
            // Portals report 0/1 (unspecified) — treat as 30: the
            // encoder is rate-bound anyway and only timestamps use it.
            let fps = if fr.num > 0 && fr.denom > 0 {
                fr.num as f64 / fr.denom as f64
            } else {
                30.0
            };
            #[cfg(feature = "vaapi")]
            if user_data.inline.is_some() {
                // DRM names the packed word, so the byte order decides:
                // BGRA in memory is DRM_FORMAT_ARGB8888 ("AR24"), BGRx is
                // DRM_FORMAT_XRGB8888 ("XR24"). Getting this wrong feeds
                // the importer a format whose channel order is not the
                // buffer's.
                user_data.drm_format = if bgra {
                    u32::from_le_bytes(*b"AR24")
                } else {
                    u32::from_le_bytes(*b"XR24")
                };
                user_data.modifier = user_data.format.modifier();
                let (w, h) = (user_data.width, user_data.height);
                println!(
                    "share: negotiated {w}x{h} {} @ {fps:.0} fps (dma-buf, modifier {:#x})",
                    if bgra { "BGRA" } else { "BGRx" },
                    user_data.modifier
                );
                if let Some(share) = user_data.inline.as_mut() {
                    share.negotiate(w, h, fps);
                }
                return;
            }
            println!(
                "share: negotiated {}x{} {} @ {:.0} fps (source-paced)",
                user_data.width,
                user_data.height,
                if bgra { "BGRA" } else { "BGRx" },
                fps
            );
            // A format change must not be dropped behind a full frame
            // queue: the next buffer is already in the new geometry, and
            // an encoder that missed this message would interpret it with
            // the old dimensions. Block briefly for this rare event.
            let _ = user_data.tx.send(ToEncoder::Negotiated {
                width: user_data.width,
                height: user_data.height,
                fps,
            });
        })
        .process(|stream, user_data| {
            if !user_data.accepted {
                return;
            }
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let datas = buffer.datas_mut();
            if datas.is_empty() {
                return;
            }
            let data = &mut datas[0];
            let chunk = data.chunk();
            let size = chunk.size() as usize;
            if size == 0 {
                return;
            }
            let offset = chunk.offset() as usize;
            let stride = chunk.stride() as usize;
            let (w, h) = (user_data.width as usize, user_data.height as usize);

            // 7j: DMA-BUF mode. The producer's buffer is valid only until
            // this callback queues it back, so the GPU has to be done with
            // it before we return: encode here, on this thread, and let the
            // buffer go at the end of the call. `due()` drops a frame that
            // arrives ahead of the pacing interval — this path cannot
            // queue, so dropping is the pacing.
            #[cfg(feature = "vaapi")]
            let dmabuf_state = (
                user_data.drm_format,
                user_data.modifier,
                user_data.width,
                user_data.height,
            );
            #[cfg(feature = "vaapi")]
            if let Some(share) = user_data.inline.as_mut() {
                let (drm_format, modifier, width, height) = dmabuf_state;
                // Pace by waiting, holding the producer's buffer (see
                // `wait_for_slot`). A frame that is more than one interval
                // late means the encoder cannot keep up: drop it rather than
                // stack latency, which is what the memfd path's
                // skip-to-newest does on the other side of its channel.
                let wait = share.wait_for_slot();
                if !wait.is_zero() {
                    if wait < share.interval() {
                        std::thread::sleep(wait);
                    } else {
                        return;
                    }
                }
                if data.type_() == spa::buffer::DataType::DmaBuf {
                    // A dupped descriptor is what the encoder takes; the
                    // buffer itself stays dequeued (and therefore unwritten)
                    // until this callback returns.
                    let borrowed = unsafe { std::os::fd::BorrowedFd::borrow_raw(data.fd()) };
                    let Ok(fd) = borrowed.try_clone_to_owned() else {
                        eprintln!(
                            "share: could not dup the producer's DMA-BUF fd — skipping frame"
                        );
                        return;
                    };
                    let frame = parley_core::video::DmaBufFrame {
                        fd,
                        drm_format,
                        modifier,
                        width,
                        height,
                        planes: vec![parley_core::video::DmaBufPlane {
                            offset: offset as u32,
                            pitch: stride as u32,
                        }],
                    };
                    if !share.encode_dmabuf(frame) {
                        let _ = share.die.send(());
                    }
                } else if let Some(mapped) = data.data() {
                    // The producer gave us a mapped buffer despite the
                    // negotiation. Encode it inline rather than dropping
                    // frames; the encoder takes either form.
                    let stride = if stride == 0 { w * 4 } else { stride };
                    let mut padded = Vec::with_capacity(stride * h);
                    for y in 0..h {
                        let start = offset + y * stride;
                        let Some(row) = mapped.get(start..start + w * 4) else {
                            return;
                        };
                        let dst = y * stride;
                        padded.resize(dst + row.len(), 0);
                        padded[dst..dst + row.len()].copy_from_slice(row);
                    }
                    if !share.encode_bgra(&Arc::new(padded), stride) {
                        let _ = share.die.send(());
                    }
                }
                return;
            }

            let Some(mapped) = data.data() else {
                return;
            };
            // Row-wise repack: handles both padded strides and the
            // tightly-packed case, and never panics on short buffers.
            let stride = if stride == 0 { w * 4 } else { stride };
            // Do not copy a frame the encoder cannot consume: the
            // channel is bounded, so a busy encoder already has one
            // queued or in flight. The encoder clears this after every
            // encode. Without this check a 144 Hz compositor copies a
            // 1440p frame ~144 times a second just for try_send to drop
            // almost all of them.
            if user_data.pending.swap(true, Ordering::AcqRel) {
                user_data.capture_drops.fetch_add(1, Ordering::Relaxed);
                user_data.drops += 1;
                if user_data.drops.is_multiple_of(128) {
                    eprintln!(
                        "share: encoder behind — {} frames dropped so far",
                        user_data.drops
                    );
                }
                return;
            }
            // 7g: copy the frame ONCE, as mapped (stride intact), then
            // hand the padded buffer to the encoder — the strided SIMD
            // path walks the rows directly (bench: ~2× the old path).
            let mut data = Vec::with_capacity(stride * h);
            for y in 0..h {
                let start = offset + y * stride;
                let Some(row) = mapped.get(start..start + w * 4) else {
                    user_data.pending.store(false, Ordering::Release);
                    return; // truncated buffer: skip the frame
                };
                let dst = y * stride;
                data.resize(dst + row.len(), 0);
                data[dst..dst + row.len()].copy_from_slice(row);
            }
            match user_data.tx.try_send(ToEncoder::Frame {
                data: Arc::new(data),
                stride,
            }) {
                Ok(()) => {}
                Err(std::sync::mpsc::TrySendError::Full(_)) => {
                    // The channel has a frame queued, so the encoder is
                    // already busy and will clear `pending` when it
                    // finishes. Keep the gate closed; reopening it here
                    // would let the next capture callback copy another
                    // frame only to hit the same full channel.
                    user_data.capture_drops.fetch_add(1, Ordering::Relaxed);
                    user_data.drops += 1;
                    if user_data.drops.is_multiple_of(128) {
                        eprintln!(
                            "share: encoder behind — {} frames dropped so far",
                            user_data.drops
                        );
                    }
                }
                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                    user_data.pending.store(false, Ordering::Release);
                    let _ = user_data.die.send(());
                }
            }
        })
        .register()
    {
        Ok(l) => l,
        Err(e) => {
            let _ = setup.send(Err(e));
            return;
        }
    };

    // 7j: the DMA-BUF offer — two parameter objects, because SPA puts the
    // memory type in the buffer configuration, not the format:
    //
    // * `EnumFormat` describing packed BGRx plus a MANDATORY modifier. The
    //   modifier property is what marks the negotiation as DMA-BUF, and it
    //   offers only DRM_FORMAT_MOD_LINEAR: the importer can address linear
    //   memory, and a screencast producer can always allocate it.
    // * `Buffers` with a data-type mask of exactly `1 << SPA_DATA_DmaBuf`,
    //   so the producer allocates the compositor's own buffers rather than
    //   a shared-memory copy.
    //
    // Both are built by hand where the `object!` macro cannot express them:
    // numeric choices (the modifier, the mask) have no macro arm in this
    // version of libspa, and the buffers keys have no typed constants.
    #[cfg(feature = "vaapi")]
    let dmabuf_objects = dmabuf.then(|| {
        use spa::param::ParamType;
        use spa::pod::Object;
        use spa::utils::SpaTypes;

        let mut properties = vec![
            spa::pod::property!(
                spa::param::format::FormatProperties::MediaType,
                Id,
                spa::param::format::MediaType::Video
            ),
            spa::pod::property!(
                spa::param::format::FormatProperties::MediaSubtype,
                Id,
                spa::param::format::MediaSubtype::Raw
            ),
            // BGRA is the default because that is what the DMA-BUF
            // producers offer first (xdg-desktop-portal-hyprland offers
            // BGRA alone under a modifier, BGRx only without one); the
            // alpha is ignored by the encoder.
            spa::pod::property!(
                spa::param::format::FormatProperties::VideoFormat,
                Choice,
                Enum,
                Id,
                spa::param::video::VideoFormat::BGRA,
                spa::param::video::VideoFormat::BGRA,
                spa::param::video::VideoFormat::BGRx
            ),
            spa::pod::property!(
                spa::param::format::FormatProperties::VideoSize,
                Choice,
                Range,
                Rectangle,
                spa::utils::Rectangle {
                    width: 1280,
                    height: 720
                },
                spa::utils::Rectangle {
                    width: 1,
                    height: 1
                },
                spa::utils::Rectangle {
                    width: 4096,
                    height: 4096
                }
            ),
            spa::pod::property!(
                spa::param::format::FormatProperties::VideoFramerate,
                Choice,
                Range,
                Fraction,
                spa::utils::Fraction { num: 30, denom: 1 },
                spa::utils::Fraction { num: 0, denom: 1 },
                spa::utils::Fraction { num: 60, denom: 1 }
            ),
        ];
        properties.push(modifier_property());

        let format = Object {
            type_: SpaTypes::ObjectParamFormat.as_raw(),
            id: ParamType::EnumFormat.as_raw(),
            properties,
        };
        let buffers = Object {
            type_: SpaTypes::ObjectParamBuffers.as_raw(),
            id: ParamType::Buffers.as_raw(),
            properties: vec![buffers_data_type_property()],
        };
        vec![format, buffers]
    });

    // EnumFormat: BGRx preferred (alpha is meaningless for encoding),
    // BGRA accepted; size/framerate ranges let the source pick native.
    let obj = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaType,
            Id,
            spa::param::format::MediaType::Video
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaSubtype,
            Id,
            spa::param::format::MediaSubtype::Raw
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            spa::param::video::VideoFormat::BGRx,
            spa::param::video::VideoFormat::BGRx,
            spa::param::video::VideoFormat::BGRA,
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            spa::utils::Rectangle {
                width: 1280,
                height: 720
            },
            spa::utils::Rectangle {
                width: 1,
                height: 1
            },
            spa::utils::Rectangle {
                width: 4096,
                height: 4096
            }
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            spa::utils::Fraction { num: 30, denom: 1 },
            spa::utils::Fraction { num: 0, denom: 1 },
            spa::utils::Fraction { num: 60, denom: 1 }
        ),
    );
    #[cfg(feature = "vaapi")]
    let objects = dmabuf_objects.unwrap_or_else(|| vec![obj]);
    #[cfg(not(feature = "vaapi"))]
    let objects = [obj];

    // The serialized bytes must outlive the Pods that borrow them.
    let values: Vec<Vec<u8>> = objects
        .iter()
        .map(|object| {
            spa::pod::serialize::PodSerializer::serialize(
                std::io::Cursor::new(Vec::new()),
                &spa::pod::Value::Object(object.clone()),
            )
            .expect("static pod serialization cannot fail")
            .0
            .into_inner()
        })
        .collect();
    let mut params: Vec<&spa::pod::Pod> = values
        .iter()
        .map(|bytes| spa::pod::Pod::from_bytes(bytes).expect("serialized pod is valid"))
        .collect();

    // MAP_BUFFERS asks PipeWire to map every buffer into our address
    // space. A DMA-BUF is not mapped here — the GPU reads it — and asking
    // for both at once is not a combination the stream accepts.
    let flags = if dmabuf {
        pw::stream::StreamFlags::AUTOCONNECT
    } else {
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS
    };
    if let Err(e) = stream.connect(
        spa::utils::Direction::Input,
        Some(node_id),
        flags,
        &mut params,
    ) {
        let _ = setup.send(Err(e));
        return;
    }
    println!("share: pipewire stream connected");
    let _ = setup.send(Ok(()));

    // Poll loop instead of run(): MainLoopBox is !Sync so quit() from
    // another thread is impossible — a stop flag + 100 ms slices is
    // the designed alternative. See the module docs.
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        mainloop
            .loop_()
            .iterate(pw::loop_::Timeout::Finite(Duration::from_millis(100)));
    }
    if let Err(e) = stream.disconnect() {
        eprintln!("share: pw disconnect error: {e}");
    }
    println!("share: pipewire stream disconnected");
}

/// The `VideoModifier` property of a DMA-BUF format offer: MANDATORY, and
/// offering the two tilings that are always importable —
/// [`DRM_FORMAT_MOD_INVALID`](0x00ffffffffffffff), which is what a portal
/// advertises for its own buffers (xdg-desktop-portal-hyprland offers
/// exactly this and nothing else), and `DRM_FORMAT_MOD_LINEAR` (0), which
/// is what a compositor allocating through GBM picks.
///
/// This must match the producer's advertisements: offering LINEAR alone
/// against a portal that only speaks `INVALID` fails the negotiation
/// outright — `pw stream ... Error("no more input formats")`, measured
/// against xdg-desktop-portal-hyprland.
///
/// Built by hand because the `object!`/`property!` macros have no arm for a
/// numeric choice in this version of libspa (`Choice, Enum, Long, ..` looks
/// for a type named `utils::Long`, which is a pod type tag, not a type).
#[cfg(all(feature = "vaapi", not(windows)))]
fn modifier_property() -> spa::pod::Property {
    use spa::pod::{ChoiceValue, PropertyFlags, Value};
    use spa::utils::{Choice, ChoiceEnum, ChoiceFlags};
    const MOD_INVALID: i64 = 0x00ff_ffff_ffff_ffff;
    const MOD_LINEAR: i64 = 0;
    spa::pod::Property {
        key: spa::param::format::FormatProperties::VideoModifier.as_raw(),
        flags: PropertyFlags::MANDATORY,
        value: Value::Choice(ChoiceValue::Long(Choice::<i64>(
            ChoiceFlags::empty(),
            ChoiceEnum::<i64>::Enum {
                default: MOD_INVALID,
                alternatives: vec![MOD_INVALID, MOD_LINEAR],
            },
        ))),
    }
}

/// The `SPA_PARAM_BUFFERS_dataType` property of a DMA-BUF request: a flags
/// choice whose only member is the DMA-BUF bit, so the producer allocates
/// its own buffers instead of a shared-memory copy.
///
/// `SPA_PARAM_BUFFERS_dataType` has no typed constant in libspa, so the raw
/// key comes from the generated bindings.
#[cfg(all(feature = "vaapi", not(windows)))]
fn buffers_data_type_property() -> spa::pod::Property {
    use spa::pod::{ChoiceValue, PropertyFlags, Value};
    use spa::utils::{Choice, ChoiceEnum, ChoiceFlags};
    let dma_buf_bit = 1i32 << spa::buffer::DataType::DmaBuf.as_raw();
    spa::pod::Property {
        key: spa::sys::SPA_PARAM_BUFFERS_dataType,
        flags: PropertyFlags::empty(),
        value: Value::Choice(ChoiceValue::Int(Choice::<i32>(
            ChoiceFlags::empty(),
            ChoiceEnum::<i32>::Flags {
                default: dma_buf_bit,
                flags: vec![dma_buf_bit],
            },
        ))),
    }
}

/// Encoder dimensions for a capture, given the dialog's height cap.
///
/// Aspect ratio is preserved and the frame is never grown: a 2560x1080
/// capture capped at 720 becomes 1706x720. Even dimensions only —
/// openh264 requires them, and a VAAPI surface with an odd width is a
/// driver-dependent failure. A cap at or above the capture's height
/// returns the capture untouched.
fn fit_encoder_dims(width: usize, height: usize, max_height: Option<u32>) -> (usize, usize) {
    let even = |v: usize| (v & !1).max(2);
    if width == 0 || height == 0 {
        return (width, height);
    }
    let Some(cap) = max_height.map(|h| h as usize).filter(|h| *h > 0) else {
        // The cap is absent, but every encoder still needs even dimensions:
        // openh264 rejects an odd width and hardware surfaces are 4:2:0.
        return (even(width), even(height));
    };
    if height <= cap {
        return (even(width), even(height));
    }
    let scaled = (width * cap) / height;
    (even(scaled), even(cap))
}

/// Nearest-neighbour BGRA downscale (strided source → tight dest).
///
/// Nearest, not bilinear, on purpose: this runs for text-heavy screen
/// content, where averaging neighbouring pixels is what makes a
/// downscaled screenshot unreadable — and it keeps the hot path to one
/// load and one store per pixel. Returns false on a truncated buffer.
fn scale_bgra(
    src: &[u8],
    sw: usize,
    sh: usize,
    stride: usize,
    dw: usize,
    dh: usize,
    out: &mut Vec<u8>,
) -> bool {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return false;
    }
    out.clear();
    out.resize(dw * dh * 4, 0);
    for y in 0..dh {
        let sy = (y * sh / dh).min(sh - 1);
        let Some(row) = src.get(sy * stride..sy * stride + sw * 4) else {
            return false;
        };
        let dst_row = &mut out[y * dw * 4..(y + 1) * dw * 4];
        for x in 0..dw {
            let sx = (x * sw / dw).min(sw - 1);
            dst_row[x * 4..x * 4 + 4].copy_from_slice(&row[sx * 4..sx * 4 + 4]);
        }
    }
    true
}

/// The canvas a stream of `w`×`h` is previewed in: the stream's own
/// shape, scaled down only past [`PREVIEW_MAX_WIDTH`]/
/// [`PREVIEW_MAX_HEIGHT`] (both axes by the same factor, or the preview
/// would distort what is being sent). Dimensions are even and at least
/// 2 px.
fn preview_target(w: usize, h: usize) -> (usize, usize) {
    if w < 2 || h < 2 {
        return (PREVIEW_WIDTH, PREVIEW_HEIGHT);
    }
    if w <= PREVIEW_MAX_WIDTH && h <= PREVIEW_MAX_HEIGHT {
        return (w, h);
    }
    let scale = (PREVIEW_MAX_WIDTH as f64 / w as f64).min(PREVIEW_MAX_HEIGHT as f64 / h as f64);
    let tw = ((w as f64 * scale) as usize).max(2) & !1;
    let th = ((h as f64 * scale) as usize).max(2) & !1;
    (tw, th)
}

/// The region of the preview canvas a capture fills, preserving the
/// aspect ratio and centring it on black (letterbox/pillarbox). Only a
/// rounding difference between the capture and the encoder normally
/// shows bars at all — the canvas follows the stream's shape. `None`
/// when the capture is unusable (an empty frame).
fn preview_region(
    sw: usize,
    sh: usize,
    tw: usize,
    th: usize,
) -> Option<(usize, usize, usize, usize)> {
    if sw == 0 || sh == 0 || tw < 2 || th < 2 {
        return None;
    }
    let (pw, ph);
    if sw * th > sh * tw {
        // Wider than the canvas: fit by width.
        pw = tw;
        ph = (pw * sh / sw).max(2);
    } else {
        // Taller than the canvas: fit by height, keep the source's shape.
        ph = th;
        pw = (ph * sw / sh).max(2);
    }
    if pw > tw || ph > th {
        return None;
    }
    Some(((tw - pw) / 2, (th - ph) / 2, pw, ph))
}

/// Render a capture frame into the preview canvas as RGBA.
///
/// The common case is a capture the encoder did not touch: same shape,
/// so this is one BGRA→RGBA swizzle pass with no sampling at all — the
/// picture the sharer sees is the picture that is sent. A capped stream
/// (a 4K capture encoded at 1440p) is nearest-neighbour scaled, the
/// same sampling the encoder itself uses. `canvas` is reused across
/// frames; the letterbox bars were primed opaque black at creation.
fn render_preview(
    src: &[u8],
    sw: usize,
    sh: usize,
    stride: usize,
    canvas: &mut [u8],
    tw: usize,
    th: usize,
) -> bool {
    let Some((x0, y0, pw, ph)) = preview_region(sw, sh, tw, th) else {
        return false;
    };
    if canvas.len() < tw * th * 4 {
        return false;
    }
    if (sw, sh) == (pw, ph) {
        // Unscaled: one load and one store per pixel, rows only.
        for y in 0..ph {
            let Some(row) = src.get(y * stride..y * stride + pw * 4) else {
                return false;
            };
            let start = ((y + y0) * tw + x0) * 4;
            let dst_row = &mut canvas[start..start + pw * 4];
            for (d, s) in dst_row
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(row.as_chunks::<4>().0)
            {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = 255;
            }
        }
        return true;
    }
    for y in 0..ph {
        let sy = (y * sh / ph).min(sh - 1);
        let Some(row) = src.get(sy * stride..sy * stride + sw * 4) else {
            return false;
        };
        let dst_row = &mut canvas[((y + y0) * tw + x0) * 4..((y + y0) * tw + x0 + pw) * 4];
        for x in 0..pw {
            let sx = (x * sw / pw).min(sw - 1) * 4;
            let (b, g, r) = (row[sx], row[sx + 1], row[sx + 2]);
            let d = &mut dst_row[x * 4..x * 4 + 4];
            d[0] = r;
            d[1] = g;
            d[2] = b;
            d[3] = 255;
        }
    }
    true
}

impl ShareEncoder {
    fn new(sender: ShareSenderArgs, requires_dmabuf: bool) -> Self {
        Self {
            conn: sender.conn,
            moq: sender.moq,
            adaptive: AdaptiveScreenController::new(1920, 1080, 60),
            pending_decision: None,
            pending_resolution: None,
            requires_dmabuf,
            software_fallback: false,
            last_capture: None,
            static_scene: false,
            encoder: None,
            fps: 30.0,
            frame_id: 0,
            annexb: Vec::with_capacity(1 << 20),
            encoded: 0,
            stale_skipped: 0,
            window: std::time::Instant::now(),
            die: sender.die,
            force_idr: sender.force_idr,
            options: sender.options,
            controls: sender.controls,
            overlay: sender.overlay,
            overlay_buf: Vec::new(),
            tap: sender.tap,
            preview_tx: sender.preview_tx,
            source: (0, 0),
            scaled: Vec::new(),
            last_preview: None,
            capture_drops: sender.capture_drops,
            sent_last_second: 0,
            capture_skips_last_second: 0,
            last_capture_skips: 0,
            stream: (0, 0),
            shown_fps: 0.0,
            sent_fps: 0.0,
            report_start: std::time::Instant::now(),
            report_frames: 0,
            last_encode: None,
            last_keyframe: std::time::Instant::now(),
        }
    }

    /// The rate the share actually encodes and paces at: the compositor's,
    /// clamped by the encoder's profile ceiling (30 fps software, 60 fps
    /// hardware) and by what the sharer picked in the dialog. Both the
    /// pacing interval and the frame timestamps read this, so a 60 Hz
    /// compositor on a software encoder cannot stretch every timestamp
    /// to 1/60 s.
    fn base_fps(&self) -> f64 {
        let cap = self.options.max_fps.filter(|f| *f > 0.0);
        let fps = match cap {
            Some(f) => self.fps.min(f64::from(target_fps())).min(f),
            None => self.fps.min(f64::from(target_fps())),
        };
        // A compositor is allowed to report 0/NaN for an unknown format;
        // that must not become an infinite pacing interval.
        if fps.is_finite() { fps.max(1.0) } else { 1.0 }
    }

    /// What the stream is paced at: the profile/dialog ceiling, lowered
    /// by the viewer's reported decode rate when it cannot hold that.
    fn paced_fps(&self) -> f64 {
        self.base_fps()
    }

    /// The pacing interval the stream is being held to.
    fn interval(&self) -> Duration {
        Duration::from_nanos((1_000_000_000.0 / self.paced_fps()) as u64)
    }

    /// How long until the next frame is due (zero when it already is).
    ///
    /// The DMA-BUF path sleeps this out while still holding the producer's
    /// buffer — holding it is exactly the backpressure PipeWire expects, and
    /// dropping instead costs frames the source did send (measured: 24.7 of a
    /// 30 fps source when every early frame was dropped).
    #[cfg(feature = "vaapi")]
    fn wait_for_slot(&mut self) -> Duration {
        let interval = self.interval();
        match self.last_encode {
            Some(t) => interval.saturating_sub(t.elapsed()),
            None => Duration::ZERO,
        }
    }

    fn note_stale(&mut self) {
        self.stale_skipped += 1;
    }

    /// Apply a negotiated format: (re)create the encoder, record the fps,
    /// and move the loss ladder's rungs to the new resolution's rate.
    ///
    /// 7h HD: the ladder's rungs were absolute (2.5 Mbps clean / 1 Mbps
    /// robust), which is a 720p30 budget — on a 1080p60 stream that is
    /// the same as always running degraded. `bitrate_for` scales them
    /// with the pixels and rate the encoder is actually being asked for.
    fn negotiate(&mut self, width: u32, height: u32, f: f64) {
        self.fps = f;
        self.source = (width as usize, height as usize);
        // A capture format change replaces both the encoder and the
        // adaptive controller. Decisions produced against the old one must
        // not be replayed onto the new one.
        self.pending_decision = None;
        self.pending_resolution = None;
        // Two caps compose here: the dialog/profile ceiling
        // (`options.max_height`) and the governor's current height rung.
        // Every rebuild goes through this one rule, so a probe, a capture
        // format change and a stop/start all size the encoder the same.
        let (_, base_h) =
            fit_encoder_dims(width as usize, height as usize, self.options.max_height);
        let (wanted_w, wanted_h) =
            fit_encoder_dims(width as usize, height as usize, Some(base_h as u32));
        // Release the old encoder BEFORE creating its replacement. On
        // Android two live MediaCodec AVC encoders can exceed the device's
        // simultaneous-codec limit, so creating the new one first made the
        // adaptive rebuild fail on every phone (both camera and screen).
        self.encoder = None;
        let created = if self.requires_dmabuf {
            parley_core::video::create_encoder_auto_dmabuf(wanted_w, wanted_h)
        } else if self.software_fallback {
            parley_core::video::create_software_encoder(wanted_w, wanted_h)
        } else {
            create_encoder_auto(wanted_w, wanted_h)
        };
        match created {
            Ok(mut e) => {
                // The backend has the last word on dimensions: software
                // fits itself into the profile it can actually encode in
                // real time (see `SOFTWARE_MAX_HEIGHT`). Everything below
                // — the bitrate ladder, the timestamp clock, what the
                // sharer's tile reports — is about the STREAM, so it is
                // the encoder's size, never the capture's.
                let (enc_w, enc_h) = e.dimensions();
                let eff = self.paced_fps();
                let target_fps = eff.round().max(1.0) as u32;
                self.adaptive =
                    AdaptiveScreenController::new(enc_w as u32, enc_h as u32, target_fps);
                let applied = self.adaptive.nominal_bitrate().min(u64::from(u32::MAX)) as u32;
                println!(
                    "share: encoder ready ({enc_w}x{enc_h}, source {width}x{height} @ {f:.0} fps \
                     → paced {eff:.0} fps, nominal {applied} bps); hardware={}",
                    parley_core::video::hardware_encoder_active()
                );
                // Apply the target even when it equals the ladder's base:
                // the encoder was created with a PROFILE default (60 fps
                // for hardware, 30 for software), which can be twice the
                // rate this particular share was asked for. Leaving that
                // untouched was a second source of over-budget bursts on
                // a 30 fps hardware share.
                e.set_bitrate(applied);
                // A new encoder is a new H.264 stream. Always start it with
                // an IDR, even if its first input is not marked as one.
                e.force_keyframe();
                self.encoder = Some(e);
                self.stream = (enc_w as u32, enc_h as u32);
                self.last_keyframe = std::time::Instant::now();
                if let Some(moq) = self.moq.as_mut() {
                    moq.set_video_dimensions(enc_w as u32, enc_h as u32);
                    moq.set_video_framerate(eff.round().max(1.0));
                }
                self.shown_fps = eff;
                self.report_start = std::time::Instant::now();
                self.report_frames = 0;
                // Metadata after the encoder exists, so the sharer's own
                // tile shows the size viewers get ("1440p source, 1080p
                // stream" must not look like 1440p). The rate is the
                // negotiated ceiling until the first measured second
                // replaces it with what the encoder really delivers.
                if let Some(tap) = &self.tap {
                    tap.stream_info(StreamInfo {
                        width: enc_w as u32,
                        height: enc_h as u32,
                        fps: eff,
                    });
                }
            }
            Err(e) => {
                eprintln!("share: encoder init failed: {e}");
                // With no previous encoder there is nothing to keep
                // sending: the share would sit "active" forever with a
                // black tile. End it instead of lying to the UI.
                if self.encoder.is_none() {
                    let _ = self.die.send(());
                }
            }
        }
    }

    /// Apply the previous frame's adaptive decision and pending IDR
    /// requests before this frame is encoded.
    fn prepare(&mut self) -> Option<&mut Box<dyn VideoEncoder>> {
        let mut force_idr = false;
        let mut bitrate = None;
        if let Some(decision) = self.pending_decision.take() {
            if decision.changed_resolution {
                self.pending_resolution = Some((decision.width, decision.height));
            }
            bitrate = Some(decision.bitrate_bps.min(u64::from(u32::MAX)) as u32);
            force_idr = decision.force_idr;
        }
        if let Some((width, height)) = self.pending_resolution
            && self.rebuild_encoder(width, height)
        {
            self.pending_resolution = None;
            // A replacement encoder starts a new H.264 stream and needs an
            // IDR even when the decision that requested the resize was not
            // itself flagged for one.
            force_idr = true;
        }
        if let Some(enc) = self.encoder.as_mut() {
            if let Some(bps) = bitrate {
                enc.set_bitrate(bps);
            }
            if force_idr {
                enc.force_keyframe();
            }
        }
        let enc = self.encoder.as_mut()?;
        if self.last_keyframe.elapsed() >= KEYFRAME_EVERY {
            enc.force_keyframe();
            self.last_keyframe = std::time::Instant::now();
        }
        if self.force_idr.swap(false, Ordering::Relaxed) {
            enc.force_keyframe();
            println!("share: forced keyframe (viewer joined)");
        }
        if self
            .moq
            .as_ref()
            .is_some_and(MoqVideoPublisher::join_idr_pending)
            && self.adaptive.request_join_idr(std::time::Instant::now())
        {
            // Only clear the publisher's flag once the controller accepts
            // the request. If the join fell inside the debounce window,
            // leave it pending so a later frame can still send the keyframe
            // the new viewer needs.
            if let Some(moq) = self.moq.as_ref() {
                let _ = moq.take_join_idr_request();
            }
            enc.force_keyframe();
            println!("share: forced keyframe (MoQ subscriber joined)");
        }
        Some(enc)
    }

    /// Recreate the encoder at a Stage-2 resolution tier. Bitrate-only
    /// changes never come here, so the common adaptation path has no
    /// teardown.
    fn rebuild_encoder(&mut self, width: u32, height: u32) -> bool {
        // Drop the old codec first for the same reason as `negotiate`: the
        // replacement must not need two hardware encoder instances at once.
        self.encoder = None;
        let created = if self.requires_dmabuf {
            parley_core::video::create_encoder_auto_dmabuf(width as usize, height as usize)
        } else if self.software_fallback {
            parley_core::video::create_software_encoder(width as usize, height as usize)
        } else {
            create_encoder_auto(width as usize, height as usize)
        };
        match created {
            Ok(mut enc) => {
                let (w, h) = enc.dimensions();
                enc.set_bitrate(self.adaptive.nominal_bitrate().min(u64::from(u32::MAX)) as u32);
                self.encoder = Some(enc);
                self.stream = (w as u32, h as u32);
                if let Some(moq) = self.moq.as_mut() {
                    moq.set_video_dimensions(w as u32, h as u32);
                }
                if let Some(tap) = &self.tap {
                    tap.stream_info(StreamInfo {
                        width: w as u32,
                        height: h as u32,
                        fps: self.paced_fps(),
                    });
                }
                println!("share: Stage 2 resolution → {w}x{h}");
                true
            }
            Err(e) => {
                eprintln!("share: Stage 2 encoder rebuild failed: {e}");
                false
            }
        }
    }

    /// A hardware encoder that fails mid-stream must not end the share:
    /// drop it, create the software encoder, and continue with an IDR on
    /// the next frame. Returns false when no fallback is possible (DMA-BUF
    /// capture needs a hardware encoder, or software already failed).
    fn switch_to_software(&mut self) -> bool {
        if self.requires_dmabuf || self.software_fallback {
            return false;
        }
        self.software_fallback = true;
        self.encoder = None;
        self.pending_decision = None;
        self.pending_resolution = None;
        let (sw, sh) = self.source;
        if sw == 0 || sh == 0 {
            return false;
        }
        let (_, base_h) = fit_encoder_dims(sw, sh, self.options.max_height);
        let (wanted_w, wanted_h) = fit_encoder_dims(sw, sh, Some(base_h as u32));
        match parley_core::video::create_software_encoder(wanted_w, wanted_h) {
            Ok(mut enc) => {
                let (w, h) = enc.dimensions();
                let bps = self.adaptive.nominal_bitrate().min(u64::from(u32::MAX)) as u32;
                enc.set_bitrate(bps);
                enc.force_keyframe();
                let eff = self.paced_fps();
                self.encoder = Some(enc);
                self.stream = (w as u32, h as u32);
                self.last_keyframe = std::time::Instant::now();
                if let Some(moq) = self.moq.as_mut() {
                    moq.set_video_dimensions(w as u32, h as u32);
                    moq.set_video_framerate(eff.round().max(1.0));
                }
                if let Some(tap) = &self.tap {
                    tap.stream_info(StreamInfo {
                        width: w as u32,
                        height: h as u32,
                        fps: eff,
                    });
                }
                eprintln!("share: continuing with software encoder {w}x{h}");
                true
            }
            Err(e) => {
                eprintln!("share: software fallback failed: {e}");
                false
            }
        }
    }

    /// Apply live cap changes from the manage-stream dialog. A cap change
    /// re-negotiates the encoder at the new size/rate inside this share:
    /// the adaptive controller, encoder and MoQ catalog move together and
    /// the new encoder starts with an IDR, so watchers see a seam-free
    /// refresh instead of a closed stream.
    fn apply_live_controls(&mut self) {
        let height = self.controls.max_height.load(Ordering::Relaxed);
        let fps = self.controls.max_fps.load(Ordering::Relaxed);
        let max_height = (height > 0).then_some(height);
        let max_fps = (fps > 0).then(|| f64::from(fps));
        if max_height == self.options.max_height && max_fps == self.options.max_fps {
            return;
        }
        self.options.max_height = max_height;
        self.options.max_fps = max_fps;
        if self.source.0 > 0 && self.source.1 > 0 {
            let (width, height) = (self.source.0 as u32, self.source.1 as u32);
            let fps = self.fps;
            println!("share: live caps → height {max_height:?}, fps {max_fps:?}");
            self.negotiate(width, height, fps);
        }
    }

    /// Encode one BGRA frame (strided) and send it. Returns false when the
    /// connection is gone; a dropped frame returns true.
    fn encode_bgra(&mut self, data: &Arc<Vec<u8>>, stride: usize) -> bool {
        self.apply_live_controls();
        if self.encoder.is_none() {
            return true;
        }
        // A capture buffer is trusted input only after this check. The
        // strided conversion walks `stride` bytes per row straight into
        // openh264's SIMD path, which cannot bounds-check a slice it was
        // handed as a raw view; a short mapping (a compositor race, a
        // truncated memfd) would otherwise read past it. Skipping one
        // frame is always better than a segfault in a share.
        if self.source.0 == 0
            || self.source.1 == 0
            || stride < self.source.0.saturating_mul(4)
            || data.len()
                < stride
                    .saturating_mul(self.source.1.saturating_sub(1))
                    .saturating_add(self.source.0.saturating_mul(4))
        {
            return true;
        }
        self.last_encode = Some(std::time::Instant::now());
        self.static_scene = self
            .last_capture
            .as_ref()
            .is_some_and(|previous| Arc::ptr_eq(previous, data));
        self.last_capture = Some(data.clone());
        // The preview sees the CAPTURE, before any resolution cap — it is
        // the sharer checking "is the right window in the frame", not a
        // second viewer of the stream. Handing the shared buffer to the
        // preview thread is all the encode loop does for it.
        self.preview_tick(data, stride);
        let (sw, sh) = self.source;
        // The camera is composited at the ENCODER's size, so the overlay
        // is the same physical fraction of the picture at every rung.
        // The copy is only paid while a camera frame is actually live: a
        // camera that failed to open leaves the screen path untouched.
        if let Some((cam, cw, ch)) = self.overlay.as_ref().and_then(CameraOverlay::latest) {
            let mut canvas = std::mem::take(&mut self.overlay_buf);
            let alive = self.frame_encode(|enc, out| {
                // Read the size AFTER `prepare`: a governor step or a
                // format change can rebuild the encoder on this very
                // frame. Using the pre-rebuild size here is what handed
                // a 1080p buffer to a 720p openh264 encoder and panicked
                // in the RGB conversion.
                let (w, h) = enc.dimensions();
                if w == 0 || h == 0 {
                    return Ok(true);
                }
                let need = w * h * 4;
                canvas.resize(need, 0);
                let copied = if (sw, sh) == (w, h) && stride == w * 4 {
                    data.get(..need).is_some_and(|src| {
                        canvas.copy_from_slice(src);
                        true
                    })
                } else {
                    scale_bgra(data, sw, sh, stride, w, h, &mut canvas)
                };
                if !copied {
                    return Ok(true); // truncated capture: skip this frame
                }
                Self::draw_camera_overlay(&mut canvas, w, h, &cam, cw, ch);
                enc.encode_bgra_strided(&canvas, w, h, w * 4, out)
            });
            self.overlay_buf = canvas;
            return alive;
        }
        // Resolution cap: nearest-neighbour downscale into the reused
        // buffer, then the tight encode path. A capped stream is a lower
        // bar for the ladder, so this runs once per sent frame, not per
        // captured one. The size is read inside the closure, after
        // `prepare` has applied any rebuild, for the same reason as the
        // overlay path above.
        let mut scaled = std::mem::take(&mut self.scaled);
        let alive = self.frame_encode(|enc, out| {
            let (w, h) = enc.dimensions();
            if w == 0 || h == 0 {
                return Ok(true);
            }
            if (sw, sh) == (w, h) {
                enc.encode_bgra_strided(data, w, h, stride, out)
            } else if scale_bgra(data, sw, sh, stride, w, h, &mut scaled) {
                let tight = w * 4;
                enc.encode_bgra_strided(&scaled, w, h, tight, out)
            } else {
                Ok(true) // truncated capture: skip this frame
            }
        });
        self.scaled = scaled;
        alive
    }

    /// Draw a camera frame in the bottom-right corner of a tightly packed
    /// BGRA canvas, with a two-pixel dark border so it reads as an inset on
    /// any content. Nearest-neighbour is deliberate: the camera is small, the
    /// encode is real time, and a box filter here would cost more than it
    /// gains on a 160–480 px overlay.
    fn draw_camera_overlay(
        dst: &mut [u8],
        width: usize,
        height: usize,
        cam: &[u8],
        cam_w: usize,
        cam_h: usize,
    ) {
        if width == 0 || height == 0 || cam_w == 0 || cam_h == 0 {
            return;
        }
        if cam.len() < cam_w.saturating_mul(cam_h).saturating_mul(4) {
            return;
        }
        if dst.len() < width.saturating_mul(height).saturating_mul(4) {
            return;
        }
        let max_ow = (width / 2).max(1);
        let min_ow = 160.min(width).min(max_ow);
        let ow = (width / 4).clamp(min_ow, max_ow).max(1);
        let oh = (ow * cam_h / cam_w).min(height / 2).max(1);
        let margin = (width / 64).max(8);
        let x0 = width.saturating_sub(ow + margin);
        let y0 = height.saturating_sub(oh + margin);
        // Border first, then the picture inset by two pixels.
        let border = 2usize;
        for y in y0.saturating_sub(border)..(y0 + oh + border).min(height) {
            for x in x0.saturating_sub(border)..(x0 + ow + border).min(width) {
                let i = (y * width + x) * 4;
                dst[i..i + 4].copy_from_slice(&[24, 24, 24, 255]);
            }
        }
        for oy in 0..oh {
            let sy = oy * cam_h / oh;
            for ox in 0..ow {
                let sx = ox * cam_w / ow;
                let si = (sy * cam_w + sx) * 4;
                let di = ((y0 + oy) * width + x0 + ox) * 4;
                dst[di..di + 4].copy_from_slice(&cam[si..si + 4]);
            }
        }
    }

    /// Hand the shared capture buffer to the preview thread, at most
    /// every [`PREVIEW_INTERVAL`]. The throttle and the on/off switch are
    /// both checked HERE, on the encode thread, so a preview nobody is
    /// looking at costs a `RwLock` read and nothing else; when it is on,
    /// the cost is one `Arc` clone (no pixel is touched on this thread).
    fn preview_tick(&mut self, data: &Arc<Vec<u8>>, stride: usize) {
        let (Some(tap), Some(tx)) = (&self.tap, &self.preview_tx) else {
            return;
        };
        if let Some(t) = self.last_preview
            && t.elapsed() < PREVIEW_INTERVAL
        {
            return;
        }
        if !tap.preview_enabled() {
            return;
        }
        let (sw, sh) = self.source;
        if sw == 0 || sh == 0 {
            return;
        }
        self.last_preview = Some(std::time::Instant::now());
        // Depth 1 + try_send: a preview thread that is still rendering
        // the last frame drops this one instead of queueing frames the
        // sharer would see seconds later.
        let _ = tx.try_send(PreviewJob {
            data: data.clone(),
            stride,
            width: sw,
            height: sh,
            target: (self.stream.0 as usize, self.stream.1 as usize),
        });
    }

    /// 7j: encode one frame in the producer's DMA-BUF. The descriptor is
    /// consumed by the encoder, and the capture thread holds the producer's
    /// buffer until this returns.
    #[cfg(feature = "vaapi")]
    fn encode_dmabuf(&mut self, frame: parley_core::video::DmaBufFrame) -> bool {
        self.apply_live_controls();
        self.last_encode = Some(std::time::Instant::now());
        self.frame_encode(move |enc, out| enc.encode_dmabuf(frame, out))
    }

    /// The shared hot path: prepare, encode into the reused buffer, send.
    fn frame_encode(
        &mut self,
        encode: impl FnOnce(
            &mut Box<dyn VideoEncoder>,
            &mut Vec<u8>,
        ) -> Result<bool, parley_core::error::Error>,
    ) -> bool {
        let mut annexb = std::mem::take(&mut self.annexb);
        let started = std::time::Instant::now();
        let encoded = match self.prepare() {
            Some(enc) => encode(enc, &mut annexb),
            None => {
                self.annexb = annexb;
                return true;
            }
        };
        let encode_dt = started.elapsed();
        let keyframe = match encoded {
            Ok(k) => k,
            Err(e) => {
                // A hardware encoder can fail mid-stream (Android resource
                // preemption, driver reset). Fall back to software once
                // instead of ending the share; if that is impossible or the
                // software encoder also fails, end it and let the supervisor
                // report a stopped share instead of freezing every viewer.
                eprintln!("share: encode failed: {e}");
                self.annexb = annexb;
                if self.switch_to_software() {
                    return true;
                }
                return false;
            }
        };
        self.annexb = annexb;
        let available_bps = self.moq.as_ref().and_then(|moq| moq.bandwidth_bps());
        let queued_frames = self.moq.as_ref().map_or(0, |moq| moq.queued_frames());
        self.pending_decision = Some(self.adaptive.observe(
            FrameSample {
                encode: encode_dt,
                available_bps,
                queued_frames,
                static_scene: self.static_scene,
                keyframe,
            },
            std::time::Instant::now(),
        ));
        self.send(keyframe)
    }

    /// Fragment + pace + send the last encoded frame.
    ///
    /// Output discipline (learned the hard way): fragments leave over HALF
    /// the frame's interval, split evenly (7h; a fixed 500 µs per fragment
    /// made a 100 KB keyframe unfinishable inside its own frame budget).
    fn send(&mut self, keyframe: bool) -> bool {
        let annexb = std::mem::take(&mut self.annexb);
        let alive = self.send_inner(&annexb, keyframe);
        self.annexb = annexb;
        alive
    }

    fn send_inner(&mut self, frame: &[u8], keyframe: bool) -> bool {
        let Some(moq) = self.moq.as_ref() else {
            return false;
        };
        // Hardware codecs legitimately emit no access unit on some inputs
        // (MediaCodec/Media Foundation pipeline priming). That is not a
        // send failure and must not be counted as a dropped frame.
        if frame.is_empty() {
            return self.conn.close_reason().is_none();
        }
        if !moq.send_video(self.frame_id, keyframe, frame) {
            // A full queue is backpressure (send_video requested an IDR);
            // only a dead writer means this share is over. The control
            // connection alone is not enough: the MoQ listener can drop
            // while the voice session stays healthy.
            return !moq.is_closed() && self.conn.close_reason().is_none();
        }
        self.frame_id = self.frame_id.wrapping_add(1);
        if keyframe {
            self.last_keyframe = std::time::Instant::now();
        }
        self.record_send();
        true
    }

    /// Account for one frame that actually left: the sharer's card, the
    /// governor's sent-rate input, and the 10 s diagnostic line.
    fn record_send(&mut self) {
        self.encoded += 1;
        // What this share actually delivers, reported to the sharer's own
        // card once a second. The negotiated rate is an upper bound; the
        // encoder decides what it can hold, and a card that shows the
        // request instead of the stream is how a 47 fps share claimed 60.
        self.report_frames += 1;
        let report = self.report_start.elapsed();
        if report >= Duration::from_secs(1) {
            let raw = f64::from(self.report_frames) / report.as_secs_f64();
            self.sent_fps = raw;
            self.sent_last_second = u64::from(self.report_frames);
            let skips = self.capture_drops.load(Ordering::Relaxed);
            self.capture_skips_last_second = skips.saturating_sub(self.last_capture_skips);
            self.last_capture_skips = skips;
            // Nearest 5 fps: one burst must not print "43 fps".
            let measured = ((raw / 5.0).round() * 5.0).max(1.0);
            self.report_start = std::time::Instant::now();
            self.report_frames = 0;
            if (measured - self.shown_fps).abs() >= 2.0 {
                self.shown_fps = measured;
                if let Some(tap) = &self.tap {
                    tap.stream_info(StreamInfo {
                        width: self.stream.0,
                        height: self.stream.1,
                        fps: measured,
                    });
                }
            }
        }
        let el = self.window.elapsed();
        if el.as_secs() >= 10 {
            println!(
                "share: encoded {} frames ({:.1} fps), {} stale skipped; target {} bps",
                self.encoded,
                self.encoded as f64 / el.as_secs_f64(),
                self.stale_skipped,
                self.adaptive.nominal_bitrate()
            );
            self.encoded = 0;
            self.stale_skipped = 0;
            self.window = std::time::Instant::now();
        }
    }
}

impl Drop for ShareEncoder {
    fn drop(&mut self) {
        // The parked ShareHandle may still hold a publisher clone after the
        // supervisor tears the capture down. Closing explicitly stops the
        // MoQ writer, bandwidth watcher and UDP session even if that UI slot
        // has not been cleared yet.
        if let Some(moq) = self.moq.as_ref() {
            moq.close();
        }
    }
}

/// Sends the share's death signal even if the encoder thread unwinds.
/// Without it a panic left the capture thread pushing into a closed
/// channel and the session "active" with no encoder.
struct EncoderDeathGuard(Option<tokio::sync::mpsc::UnboundedSender<()>>);

impl Drop for EncoderDeathGuard {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("share: encoder thread panicked — ending the share");
        }
        if let Some(die) = self.0.take() {
            let _ = die.send(());
        }
    }
}

/// Encode → fragment → paced send, for the memfd capture path. Owns the
/// encoder once the format is negotiated; drops frames that arrive before
/// that. Exits when the frame channel closes (the pw thread ended).
///
/// Output discipline, in order per frame:
/// 1. Pace: sleep until min_interval since the last encode START — mpv
///    consumes piped rawvideo at exactly VIDEO_FPS; sending faster
///    accumulates drift in its queue (~3 s over a session, measured).
///    Sleep, never drop: the frame is wanted, just early.
/// 2. Skip-to-newest: drain anything that queued during the sleep and
///    keep only the latest capture — encoding a stale frame while a
///    fresher one sits behind it is pure added latency.
// Eight arguments, deliberately: this is the encoder side's whole
// environment (connection, control flags, rate feedback, dialogs caps,
// preview tap), and a params struct here would only move the same list
// one line up. Same convention as the fragmenter.
#[allow(clippy::too_many_arguments)]
fn encoder_thread(
    rx: Receiver<ToEncoder>,
    conn: quinn::Connection,
    force_idr: Arc<AtomicBool>,
    _video_loss: Arc<AtomicU32>,
    _viewer_fps: Arc<AtomicU32>,
    pending: Arc<AtomicBool>,
    capture_drops: Arc<AtomicU64>,
    die: tokio::sync::mpsc::UnboundedSender<()>,
    options: ShareOptions,
    controls: ShareControls,
    overlay: Option<CameraOverlay>,
    tap: Option<PreviewSink>,
    moq: Option<MoqVideoPublisher>,
) {
    // A panic here must end the share, not leave it looking active.
    let _death = EncoderDeathGuard(Some(die.clone()));
    // The preview gets its own thread for the life of this share; it
    // ends when the encoder drops the channel (share teardown).
    let preview_tx = tap.as_ref().map(|t| spawn_preview_thread(t.clone()));
    let mut share = ShareEncoder::new(
        ShareSenderArgs {
            conn,
            moq,
            die,
            force_idr,
            capture_drops,
            options,
            controls,
            overlay,
            tap,
            preview_tx,
        },
        false,
    );
    // The newest capture, kept so a still screen can be refreshed at
    // [`FRAME_KEEPALIVE`]. The Arc makes this one atomic increment, not a
    // second copy of a 1440p frame.
    let mut last_frame: Option<(Arc<Vec<u8>>, usize)> = None;
    loop {
        let msg = match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(msg) => msg,
            Err(RecvTimeoutError::Timeout) => {
                // Damage-driven capture sends nothing while the screen is
                // unchanged. Re-encode the last frame once a second so
                // viewers keep receiving packets (and keyframes stay on a
                // wall clock, see KEYFRAME_EVERY).
                if let Some((data, stride)) = &last_frame
                    && share
                        .last_encode
                        .is_none_or(|t| t.elapsed() >= FRAME_KEEPALIVE)
                {
                    let alive = share.encode_bgra(data, *stride);
                    pending.store(false, Ordering::Release);
                    if !alive {
                        let _ = share.die.send(());
                        return;
                    }
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        match msg {
            ToEncoder::Negotiated { width, height, fps } => {
                share.negotiate(width, height, fps);
                // Any frame from the previous format must not be used by
                // the keepalive against the new encoder geometry.
                last_frame = None;
            }
            ToEncoder::Frame {
                data: first,
                stride: first_stride,
            } => {
                // 1. Rate pacing (sleep, never drop).
                let min_interval = share.interval();
                let now = std::time::Instant::now();
                if let Some(t) = share.last_encode
                    && now.duration_since(t) < min_interval
                {
                    std::thread::sleep(min_interval - now.duration_since(t));
                }

                // 2. Skip-to-newest. A Negotiated here can appear when a
                //    capture is resized mid-stream (WGC and PipeWire both
                //    renegotiate without stopping). It is applied before
                //    the next frame; the in-hand frame belongs to the old
                //    geometry and is discarded below.
                let mut bgra = first;
                let mut stride = first_stride;
                let mut renegotiate: Option<(u32, u32, f64)> = None;
                loop {
                    match rx.try_recv() {
                        Ok(ToEncoder::Frame { data, stride: s }) => {
                            bgra = data;
                            stride = s;
                            share.note_stale();
                        }
                        Ok(ToEncoder::Negotiated {
                            width,
                            height,
                            fps: f,
                        }) => {
                            renegotiate = Some((width, height, f));
                            break;
                        }
                        Err(_) => break,
                    }
                }
                if let Some((width, height, f)) = renegotiate {
                    share.negotiate(width, height, f);
                    // `bgra` predates the new format. Feeding an old
                    // capture to a resized encoder would either read past
                    // the new source geometry or interpret old rows with
                    // the new dimensions. Drop this frame, clear the
                    // capture's busy flag, and let the next (new-format)
                    // frame be the first one encoded.
                    last_frame = None;
                    pending.store(false, Ordering::Release);
                    continue;
                }
                last_frame = Some((bgra.clone(), stride));
                // The Arc came in with the frame: the preview thread
                // shares these pixels with the encoder instead of
                // copying them.
                let alive = share.encode_bgra(&bgra, stride);
                pending.store(false, Ordering::Release);
                if !alive {
                    // The connection itself is gone: nothing left to do.
                    let _ = share.die.send(());
                    return;
                }
            }
        }
    }
    // The capture side ended (device unplugged, portal gone, camera
    // read failed). Tell the supervisor explicitly: without this the
    // share stayed "active" in the UI with no encoder and no error, which
    // presented as a random, silent stream death.
    let _ = share.die.send(());
    println!("share: capture ended");
}

// ---- 6.9: share audio (default-output capture + mux) ----
//
// This half is the Linux capture side (PipeWire). The mux below is
// shared: it only sees interleaved stereo, so Windows feeds it from
// WASAPI with the same contract.

/// Listener user data for the audio capture stream.
#[cfg(target_os = "linux")]
struct AudioState {
    stop: Arc<AtomicBool>,
    accepted: bool,
    channels: u32,
    rate: u32,
    tx: SyncSender<Vec<f32>>,
    drops: u64,
}

/// Start the share's audio capture on its own thread/loop. Bounded
/// channel + try_send: never block the pw thread (the 6f discipline); a
/// slow consumer drops stale audio — correct for live content. Failures
/// surface on stderr; the video share proceeds regardless.
#[cfg(target_os = "linux")]
fn start_audio_capture(stop: Arc<AtomicBool>, tap: ShareAudioTap) {
    std::thread::spawn(move || {
        let ShareAudioTap {
            source,
            tx,
            selection,
        } = tap;
        let result = match source {
            ShareAudio::Output => output_capture_thread(stop, tx),
            ShareAudio::Players => players_capture_thread(stop, tx, selection),
        };
        if let Err(e) = result {
            eprintln!("share-audio: {e}");
        }
    });
}

/// The whole-output tap: capture the DEFAULT OUTPUT (PipeWire
/// `stream.capture.sink`). Everything the machine plays is in there,
/// this app included — the caller pairs it with the echo guard.
#[cfg(target_os = "linux")]
fn output_capture_thread(
    stop: Arc<AtomicBool>,
    sys_tx: SyncSender<Vec<f32>>,
) -> Result<(), pw::Error> {
    // Native connection (NOT the portal's connect_fd): this stream is
    // our own client on the user's PipeWire instance.
    let mainloop = pw::main_loop::MainLoopBox::new(None)?;
    let context = pw::context::ContextBox::new(mainloop.loop_(), None)?;
    let core = context.connect(None)?;

    let state = AudioState {
        stop: stop.clone(),
        accepted: false,
        channels: 2,
        rate: 48_000,
        tx: sys_tx,
        drops: 0,
    };

    let stream = pw::stream::StreamBox::new(
        &core,
        "parley-share-audio",
        properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Music",
            // THE mechanism: capture the default sink's monitor. No
            // registry, no node targeting — PipeWire routes it. Scope:
            // this output's audio (documented product behavior).
            *pw::keys::STREAM_CAPTURE_SINK => "true",
            // Keep producing silence through quiet stretches instead of
            // suspending: a paused tap starves the mux, and the peer's
            // decoder then conceals the gap (audible warble).
            *pw::keys::NODE_PAUSE_ON_IDLE => "false",
        },
    )?;

    let _listener = stream
        .add_local_listener_with_user_data(state)
        .state_changed(|_, _, old, new| {
            println!("share-audio: pw stream {:?} -> {:?}", old, new);
        })
        .param_changed(|_, user_data, id, param| {
            let Some(param) = param else { return };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            let (media_type, media_subtype) = match spa::param::format_utils::parse_format(param) {
                Ok(v) => v,
                Err(_) => return,
            };
            if media_type != spa::param::format::MediaType::Audio
                || media_subtype != spa::param::format::MediaSubtype::Raw
            {
                return;
            }
            let mut info = spa::param::audio::AudioInfoRaw::default();
            if info.parse(param).is_err() {
                return;
            }
            let fmt = info.format().as_raw();
            if fmt != spa::param::audio::AudioFormat::F32LE.as_raw() {
                user_data.accepted = false;
                user_data.stop.store(true, Ordering::Relaxed);
                eprintln!(
                    "share-audio: negotiated a non-F32 format — refusing (v1 supports F32 only)"
                );
                return;
            }
            user_data.channels = info.channels();
            user_data.rate = info.rate();
            if user_data.rate != 48_000 {
                user_data.accepted = false;
                user_data.stop.store(true, Ordering::Relaxed);
                eprintln!(
                    "share-audio: graph rate is {} Hz, pipeline is 48k-only — refusing",
                    user_data.rate
                );
                return;
            }
            if user_data.channels != 2 {
                user_data.accepted = false;
                user_data.stop.store(true, Ordering::Relaxed);
                eprintln!(
                    "share-audio: negotiated {}ch, mux expects stereo — refusing",
                    user_data.channels
                );
                return;
            }
            user_data.accepted = true;
            println!(
                "share-audio: negotiated F32 {}ch @ {} Hz (default-output monitor)",
                user_data.channels, user_data.rate
            );
        })
        .process(|stream, user_data| {
            if !user_data.accepted {
                return;
            }
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let datas = buffer.datas_mut();
            if datas.is_empty() {
                return;
            }
            let data = &mut datas[0];
            let chunk = data.chunk();
            let size = chunk.size() as usize;
            if size == 0 {
                return;
            }
            let offset = chunk.offset() as usize;
            let Some(mapped) = data.data() else { return };
            let samples = size / 4;
            let Some(bytes) = mapped.get(offset..offset + samples * 4) else {
                return; // truncated buffer: skip
            };
            let interleaved: Vec<f32> = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes(*b))
                .collect();
            if user_data.tx.try_send(interleaved).is_err() {
                user_data.drops += 1;
                if user_data.drops.is_multiple_of(128) {
                    eprintln!(
                        "share-audio: mux behind — {} buffers dropped",
                        user_data.drops
                    );
                }
            }
        })
        .register()?;

    // EnumFormat: exactly F32LE / 48 kHz / 2ch — the same request the
    // per-app taps make, from one place.
    let values = f32_stereo_format_pod();
    let mut params = [spa::pod::Pod::from_bytes(&values).expect("serialized pod is valid")];

    stream.connect(
        spa::utils::Direction::Input,
        None, // STREAM_CAPTURE_SINK decides the target
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut params,
    )?;
    println!("share-audio: capturing the default output (native PipeWire, stream.capture.sink)");

    // Same iterate-loop discipline as the video pw thread.
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        mainloop
            .loop_()
            .iterate(pw::loop_::Timeout::Finite(Duration::from_millis(100)));
    }
    let _ = stream.disconnect();
    println!("share-audio: capture stopped");
    Ok(())
}

/// Stable identity of the application behind a playback stream. The
/// share locks onto this, not onto the transient PipeWire node id: a
/// paused browser or a game that splits its audio into music + ambient
/// destroys and recreates its node, and the share must follow that app —
/// never fall back to the default output, which carries Parley's voice.
#[cfg(target_os = "linux")]
fn audio_player_key(pid: Option<&str>, app: &str) -> String {
    let app = app.trim().to_lowercase();
    match pid.map(str::trim).filter(|v| !v.is_empty()) {
        Some(pid) => format!("pid:{pid}:{app}"),
        None => format!("app:{app}"),
    }
}

/// Turn one PipeWire node's properties into the picker's view. Pure
/// (given a properties getter) so the Parley filter and the identity key
/// are unit-testable without a live graph.
#[cfg(target_os = "linux")]
fn audio_player_from_props<'a, F>(id: u32, own_pid: &str, get: F) -> Option<AudioPlayer>
where
    F: Fn(&str) -> Option<&'a str>,
{
    if get(&pw::keys::MEDIA_CLASS) != Some("Stream/Output/Audio") {
        return None;
    }
    let name = get(&pw::keys::NODE_NAME).filter(|v| !v.is_empty())?;
    // Our own playback must never be a target. Name matching is the main
    // guard (the ALSA/pulse shim names cpal's stream after the binary:
    // "PipeWire ALSA [parley]" / "alsa_playback.parley"); the process id
    // catches the rest when the graph exposes it.
    if get("application.process.id") == Some(own_pid) {
        return None;
    }
    let binary = get("application.process.binary").unwrap_or("");
    let app = get("application.name")
        .filter(|v| !v.is_empty())
        .or_else(|| get("application.process.binary").filter(|v| !v.is_empty()))
        .unwrap_or(name);
    if is_parley(app) || is_parley(name) || is_parley(binary) {
        return None; // our own voice or share — never a source
    }
    let description = get(&pw::keys::NODE_DESCRIPTION)
        .filter(|v| !v.is_empty())
        .unwrap_or(app);
    let key = audio_player_key(get("application.process.id"), app);
    Some(AudioPlayer {
        id,
        key,
        name: name.to_string(),
        app: app.to_string(),
        description: description.to_string(),
    })
}

/// Enumerate the applications currently playing into the graph, one row
/// per application (`AudioPlayer::key`).
///
/// A fresh registry round-trip on its own connection: the caller gets a
/// snapshot and nothing lingers. Blocking for up to ~600 ms by design;
/// call it off the audio thread. The dialog and the new-stream watcher
/// call it periodically while they are active.
///
/// Parley's own playback nodes are excluded HERE, at the source: a picker
/// that offered them would re-create exactly the echo this path exists
/// to remove.
#[cfg(target_os = "linux")]
pub fn list_audio_players() -> Result<Vec<AudioPlayer>, String> {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::rc::Rc;

    let mainloop = pw::main_loop::MainLoopBox::new(None).map_err(|e| e.to_string())?;
    let context =
        pw::context::ContextBox::new(mainloop.loop_(), None).map_err(|e| e.to_string())?;
    let core = context.connect(None).map_err(|e| e.to_string())?;
    let registry = core.get_registry().map_err(|e| e.to_string())?;

    // One entry per application key; the count keeps the description
    // honest when one app has several playback nodes.
    let players: Rc<RefCell<BTreeMap<String, (AudioPlayer, usize)>>> =
        Rc::new(RefCell::new(BTreeMap::new()));
    let sink = players.clone();
    let own_pid = std::process::id().to_string();
    let _listener = registry
        .add_listener_local()
        .global(move |global| {
            if global.type_ != pw::types::ObjectType::Node {
                return;
            }
            let Some(props) = global.props else { return };
            let Some(player) = audio_player_from_props(global.id, &own_pid, |k| props.get(k))
            else {
                return;
            };
            let mut map = sink.borrow_mut();
            match map.get_mut(&player.key) {
                Some((_, count)) => *count += 1,
                None => {
                    map.insert(player.key.clone(), (player, 1));
                }
            }
        })
        .register();

    // The initial burst arrives as fast as the server sends it; a quiet
    // window marks its end. (core.sync() would need a core listener for
    // one bool — not worth it for a snapshot.)
    let deadline = std::time::Instant::now() + Duration::from_millis(600);
    let mut stable_since = std::time::Instant::now();
    let mut last = usize::MAX;
    while std::time::Instant::now() < deadline {
        mainloop
            .loop_()
            .iterate(pw::loop_::Timeout::Finite(Duration::from_millis(40)));
        let len = players.borrow().len();
        if len != last {
            last = len;
            stable_since = std::time::Instant::now();
        } else if stable_since.elapsed() >= Duration::from_millis(120) {
            break;
        }
    }

    let mut out: Vec<AudioPlayer> = players
        .borrow()
        .values()
        .map(|(player, count)| {
            let mut player = player.clone();
            if *count > 1 {
                player.description = format!("{count} streams");
            }
            player
        })
        .collect();
    out.sort_by(|a, b| {
        a.app
            .to_lowercase()
            .cmp(&b.app.to_lowercase())
            .then_with(|| a.description.cmp(&b.description))
    });
    // Same-named different apps (two `mpv` processes have different
    // process ids and therefore different keys) still need distinct
    // second lines in the picker.
    let mut used = std::collections::HashSet::new();
    for player in &mut out {
        let base = player.description.clone();
        if used.insert(base.clone()) {
            continue;
        }
        let mut n = 2;
        loop {
            let candidate = format!("{base} ({n})");
            if used.insert(candidate.clone()) {
                player.description = candidate;
                break;
            }
            n += 1;
        }
    }
    Ok(out)
}

#[cfg(target_os = "linux")]
fn is_parley(value: &str) -> bool {
    value.to_lowercase().contains("parley")
}

/// Backlog for one selected application. Written by its capture callback,
/// drained by the collector — both on the capture thread, so a plain
/// `VecDeque` needs no lock.
#[cfg(target_os = "linux")]
struct PlayerSource {
    /// Interleaved stereo f32 at 48 kHz, oldest first.
    buf: std::collections::VecDeque<f32>,
    /// True once the backlog reaches the playout target: a source still
    /// filling contributes silence rather than a late, bursty start.
    primed: bool,
}

#[cfg(target_os = "linux")]
const STEREO_SAMPLES_PER_MS: usize = 48 * 2;
/// Playout backlog before a source is mixed in (30 ms absorbs quantum
/// jitter without adding audible delay).
#[cfg(target_os = "linux")]
const PLAYER_PREBUFFER_SAMPLES: usize = 30 * STEREO_SAMPLES_PER_MS;
/// Hard cap per source (240 ms): a sustained surplus means the clocks
/// disagree — drop OLDEST, never grow latency.
#[cfg(target_os = "linux")]
const PLAYER_CAP_SAMPLES: usize = 240 * STEREO_SAMPLES_PER_MS;
/// One collector step: 10 ms of stereo.
#[cfg(target_os = "linux")]
const MIX_STEP_SAMPLES: usize = 10 * STEREO_SAMPLES_PER_MS;

/// The flags every per-app capture stream connects with. `DONT_RECONNECT`
/// is the echo fix: when the app's node goes away PipeWire destroys the
/// stream instead of re-linking it to the default sink's monitor, which
/// carries everything the machine plays (Parley's own voice included).
#[cfg(target_os = "linux")]
fn capture_flags() -> pw::stream::StreamFlags {
    pw::stream::StreamFlags::AUTOCONNECT
        | pw::stream::StreamFlags::MAP_BUFFERS
        | pw::stream::StreamFlags::DONT_RECONNECT
}

/// The app nodes a selection currently captures. Pure bookkeeping: a
/// selected key keeps matching its app across node changes, and only
/// nodes from the filtered registry (never Parley's) can be targets.
#[cfg(target_os = "linux")]
fn selected_targets(
    nodes: &std::collections::BTreeMap<u32, AudioPlayer>,
    selection: &ShareAudioSelection,
) -> Vec<AudioPlayer> {
    if !selection.enabled {
        return Vec::new();
    }
    nodes
        .values()
        .filter(|n| selection.keys.iter().any(|k| k == &n.key))
        .cloned()
        .collect()
}

/// One live per-app capture stream on the shared audio loop.
#[cfg(target_os = "linux")]
struct ActiveCapture<'c> {
    target: u32,
    key: String,
    source: std::rc::Rc<std::cell::RefCell<PlayerSource>>,
    stream: pw::stream::StreamBox<'c>,
    _listener: pw::stream::StreamListener<std::rc::Rc<std::cell::RefCell<PlayerSource>>>,
}

/// Capture the audio of the selected applications — the echo-free path.
///
/// One PipeWire connection and registry for the whole share. The registry
/// tracks every other application's playback node; the selection (stable
/// app keys, not node ids) decides which are captured. A node that
/// disappears is dropped at once; the app key stays selected, so when the
/// app creates a playback node again the capture re-attaches to it. No
/// stream can ever link to the default output: each one names its target
/// and connects with [`capture_flags`], so PipeWire destroys it with its
/// target rather than re-routing it to the sink monitor.
///
/// Every selected node has its own stream on this thread's mainloop.
/// Their quanta are independent and need not match, so each accumulates
/// into its own ring and a 10 ms collector sums whatever is ready: the
/// mux always receives the same steady stereo shape, silence included
/// (the audio track stays alive while nothing is selected).
#[cfg(target_os = "linux")]
fn players_capture_thread(
    stop: Arc<AtomicBool>,
    tx: SyncSender<Vec<f32>>,
    selection: Arc<Mutex<ShareAudioSelection>>,
) -> Result<(), pw::Error> {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, HashSet};
    use std::rc::Rc;

    let mainloop = pw::main_loop::MainLoopBox::new(None)?;
    let context = pw::context::ContextBox::new(mainloop.loop_(), None)?;
    let core = context.connect(None)?;
    let registry = core.get_registry()?;

    // Every other application's live playback node, keyed by PipeWire
    // global id. Registry callbacks maintain it; the reconcile step below
    // (same thread, same loop) turns it plus the selection into capture
    // streams.
    let nodes: Rc<RefCell<BTreeMap<u32, AudioPlayer>>> = Rc::new(RefCell::new(BTreeMap::new()));
    let own_pid = std::process::id().to_string();
    let node_sink = nodes.clone();
    let node_remove_sink = nodes.clone();
    let _registry_listener = registry
        .add_listener_local()
        .global(move |global| {
            if global.type_ != pw::types::ObjectType::Node {
                return;
            }
            let Some(props) = global.props else { return };
            let Some(player) = audio_player_from_props(global.id, &own_pid, |k| props.get(k))
            else {
                return;
            };
            node_sink.borrow_mut().insert(global.id, player);
        })
        .global_remove(move |id| {
            // The app's node disappeared (paused browser, a game's audio
            // event ended). Its capture stream is dropped at the next
            // reconcile; the selected key stays and re-attaches when the
            // app creates a new node.
            node_remove_sink.borrow_mut().remove(&id);
        })
        .register();

    let values = f32_stereo_format_pod();
    let mut captures: Vec<ActiveCapture> = Vec::new();
    // Node ids that just failed to open/stream: don't spin on them; retry
    // only after a short cooldown while the node is still in the graph.
    let mut retry_after: BTreeMap<u32, std::time::Instant> = BTreeMap::new();
    // Collector: a fixed 10 ms clock, independent of every source's
    // quantum. `iterate` only pumps events; the deadline below decides
    // when a step is due, so a busy graph cannot speed it up.
    let mut next_tick = std::time::Instant::now() + Duration::from_millis(10);
    let mut drops: u64 = 0;

    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        mainloop
            .loop_()
            .iterate(pw::loop_::Timeout::Finite(Duration::from_millis(5)));

        // --- reconcile: topology x selection → capture streams ---
        let live = {
            let sel = selection.lock().unwrap();
            selected_targets(&nodes.borrow(), &sel)
        };
        let live_ids: HashSet<u32> = live.iter().map(|n| n.id).collect();
        retry_after.retain(|id, _| live_ids.contains(id));

        // Drop streams whose node vanished, was deselected, disabled, or
        // errored. Disconnecting before the drop is belt-and-suspenders:
        // StreamBox::drop destroys the client node anyway.
        let now = std::time::Instant::now();
        captures.retain(|cap| {
            let node_ok = live.iter().any(|n| n.id == cap.target && n.key == cap.key);
            let stream_ok = !matches!(cap.stream.state(), pw::stream::StreamState::Error(_));
            if node_ok && stream_ok {
                return true;
            }
            let _ = cap.stream.disconnect();
            if !stream_ok {
                eprintln!(
                    "share-audio: capture for app node {} ended; will retry",
                    cap.target
                );
                retry_after.insert(cap.target, now + Duration::from_secs(2));
            }
            false
        });

        // Attach a capture stream for every live node of a selected app.
        for node in &live {
            if captures.iter().any(|c| c.target == node.id) {
                continue;
            }
            if let Some(until) = retry_after.get(&node.id)
                && now < *until
            {
                continue;
            }
            match create_capture(&core, node, &values) {
                Ok(cap) => {
                    println!(
                        "share-audio: capturing app node {} ({}, key {})",
                        node.id, node.app, node.key
                    );
                    captures.push(cap);
                }
                Err(e) => {
                    eprintln!(
                        "share-audio: capture app node {} ({}): {e}",
                        node.id, node.app
                    );
                    retry_after.insert(node.id, now + Duration::from_secs(2));
                }
            }
        }

        // --- 10 ms mix clock ---
        let now = std::time::Instant::now();
        if now < next_tick {
            continue;
        }
        // A stall (suspend, scheduling) must not be paid back as a burst:
        // resync instead of emitting a backlog of 10 ms steps.
        next_tick = if now.saturating_duration_since(next_tick) > Duration::from_millis(60) {
            now + Duration::from_millis(10)
        } else {
            next_tick + Duration::from_millis(10)
        };
        let sources: Vec<Rc<RefCell<PlayerSource>>> =
            captures.iter().map(|c| c.source.clone()).collect();
        let chunk = collect_mix(&sources, MIX_STEP_SAMPLES);
        if tx.try_send(chunk).is_err() {
            drops += 1;
            if drops.is_multiple_of(128) {
                eprintln!("share-audio: mux behind — {drops} buffers dropped");
            }
        }
    }
    for cap in &captures {
        let _ = cap.stream.disconnect();
    }
    drop(captures);
    println!("share-audio: player capture stopped");
    Ok(())
}

/// Open one capture stream bound to a single non-Parley app node.
#[cfg(target_os = "linux")]
fn create_capture<'c>(
    core: &'c pw::core::Core,
    node: &AudioPlayer,
    pod: &[u8],
) -> Result<ActiveCapture<'c>, pw::Error> {
    use std::cell::RefCell;
    use std::rc::Rc;

    let stream = pw::stream::StreamBox::new(
        core,
        "parley-share-audio",
        properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Music",
            // Capturing playback, not a microphone...
            *pw::keys::STREAM_CAPTURE_SINK => "true",
            // Keep the tap running while the app is silent, so the mux
            // never stalls on a paused game or a muted tab.
            *pw::keys::NODE_PAUSE_ON_IDLE => "false",
            // Die with the target (see capture_flags).
            *pw::keys::NODE_DONT_RECONNECT => "true",
        },
    )?;
    let source: Rc<RefCell<PlayerSource>> = Rc::new(RefCell::new(PlayerSource {
        buf: std::collections::VecDeque::new(),
        primed: false,
    }));
    let listener = stream
        .add_local_listener_with_user_data(source.clone())
        .state_changed(|_, _, old, new| {
            if let pw::stream::StreamState::Error(e) = new {
                eprintln!("share-audio: player stream {old:?} -> error: {e}");
            }
        })
        .process(move |stream, source| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let datas = buffer.datas_mut();
            if datas.is_empty() {
                return;
            }
            let data = &mut datas[0];
            let chunk = data.chunk();
            let size = chunk.size() as usize;
            if size == 0 {
                return;
            }
            let offset = chunk.offset() as usize;
            let Some(mapped) = data.data() else { return };
            let Some(bytes) = mapped.get(offset..offset + size) else {
                return; // truncated buffer: skip
            };
            let mut source = source.borrow_mut();
            for b in bytes.as_chunks::<4>().0 {
                source.buf.push_back(f32::from_le_bytes(*b));
            }
            // Whole frames only: a dangling half-sample would shift every
            // later L/R pair.
            if source.buf.len() % 2 == 1 {
                source.buf.pop_back();
            }
            while source.buf.len() > PLAYER_CAP_SAMPLES {
                source.buf.pop_front();
            }
        })
        .register()?;
    let mut params = [spa::pod::Pod::from_bytes(pod).expect("serialized pod is valid")];
    stream.connect(
        spa::utils::Direction::Input,
        // An explicit target: one app's playback node, never the default
        // sink's monitor. (Same mechanism the portal video stream uses.)
        Some(node.id),
        capture_flags(),
        &mut params,
    )?;
    Ok(ActiveCapture {
        target: node.id,
        key: node.key.clone(),
        source,
        stream,
        _listener: listener,
    })
}

/// Sum one step across every selected app. Each primed source contributes
/// the next `step` samples of its backlog; a source short of data
/// contributes silence for the missing tail — the mux's clock must never
/// depend on one app.
#[cfg(target_os = "linux")]
fn collect_mix(sources: &[std::rc::Rc<std::cell::RefCell<PlayerSource>>], step: usize) -> Vec<f32> {
    let mut mix = vec![0.0f32; step];
    for source in sources {
        let mut source = source.borrow_mut();
        if !source.primed {
            if source.buf.len() >= PLAYER_PREBUFFER_SAMPLES {
                source.primed = true;
            } else {
                continue; // still filling
            }
        }
        let take = source.buf.len().min(step);
        for slot in mix.iter_mut().take(take) {
            *slot += source.buf.pop_front().unwrap_or(0.0);
        }
    }
    for sample in &mut mix {
        *sample = sample.clamp(-1.0, 1.0);
    }
    mix
}

/// The one format every share-audio tap asks for: F32LE, 48 kHz, stereo.
/// Share audio rides the music profile, so nothing downstream converts or
/// resamples.
#[cfg(target_os = "linux")]
fn f32_stereo_format_pod() -> Vec<u8> {
    use spa::pod::{ChoiceValue, Object, Property, Value};
    use spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Id};
    let obj = Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: vec![
            Property::new(
                spa::param::format::FormatProperties::MediaType.as_raw(),
                Value::Id(Id(spa::param::format::MediaType::Audio.as_raw())),
            ),
            Property::new(
                spa::param::format::FormatProperties::MediaSubtype.as_raw(),
                Value::Id(Id(spa::param::format::MediaSubtype::Raw.as_raw())),
            ),
            Property::new(
                spa::param::format::FormatProperties::AudioFormat.as_raw(),
                Value::Id(Id(spa::param::audio::AudioFormat::F32LE.as_raw())),
            ),
            Property::new(
                spa::param::format::FormatProperties::AudioRate.as_raw(),
                Value::Choice(ChoiceValue::Int(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range {
                        default: 48_000,
                        min: 48_000,
                        max: 48_000,
                    },
                ))),
            ),
            Property::new(
                spa::param::format::FormatProperties::AudioChannels.as_raw(),
                Value::Choice(ChoiceValue::Int(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range {
                        default: 2,
                        min: 2,
                        max: 2,
                    },
                ))),
            ),
        ],
    };
    spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &Value::Object(obj),
    )
    .expect("static pod serialization cannot fail")
    .0
    .into_inner()
}

/// The share-audio mux: [default-output stereo + mic mono→center] →
/// ONE music-profile stream (stereo 256 kbps, FLAG_STEREO). While it
/// runs it owns the mic route (the tee in main.rs watches `mic_route`).
///
/// MIC IS THE CLOCK (design settled by second-opinion review after two
/// falsified alternatives): PipeWire SUSPENDS capture when the desktop
/// is silent, so blocking on sys_rx stalls the mux AND the mic (the
/// "instant burst": mic chunks pile up while blocked, then flush on
/// the first system sound). The mic (cpal) never suspends — blocking
/// on it keeps real-time pacing unconditionally. System audio is
/// buffered and consumed at mic pace; a 100 ms cap bounds staleness
/// (sustained surplus = rate mismatch; the cap drops OLDEST and
/// counts).
///
/// Without a mic (mixed-feature edge), degrades to sys-only at the
/// sys delivery pace — the same shape as a music channel.
///
/// Runs on a dedicated std thread. Exits when both inputs close or a
/// send fails; on EVERY exit it flips `mic_route` back so the mic
/// returns to the speech path. Returns the mic receiver for reuse.
pub fn spawn_share_audio_mux(
    mic_rx: Option<tokio::sync::mpsc::Receiver<Vec<f32>>>,
    sys_rx: std::sync::mpsc::Receiver<Vec<f32>>,
    moq: Option<MoqVideoPublisher>,
    mic_route: Arc<AtomicBool>,
) -> std::thread::JoinHandle<Option<tokio::sync::mpsc::Receiver<Vec<f32>>>> {
    std::thread::spawn(move || {
        let mut mic_rx = mic_rx;
        // 7k: only take the mic route when the mic is actually joining
        // this stream. With None the voice stays on its own (speech)
        // encoder and the share carries system audio alone — which is
        // what lets a receiver play the voice without the share audio.
        mic_route.store(mic_rx.is_some(), Ordering::Relaxed);
        let mut send = match SendPipeline::new_music(256_000) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("share-audio: music encoder init failed: {e}");
                mic_route.store(false, Ordering::Relaxed);
                return mic_rx;
            }
        };
        let mut sys_buffer: Vec<f32> = Vec::new();
        let mut sys_alive = true;
        let mut capped: u64 = 0; // frames dropped by the drift cap
        // 100 ms of stereo = 4800 frames = 9600 interleaved samples.
        const SYS_CAP_SAMPLES: usize = 9_600;

        loop {
            // --- clock source ---
            let mut mic_flat: Vec<f32> = Vec::new();
            if let Some(rx) = mic_rx.as_mut() {
                match rx.blocking_recv() {
                    Some(chunk) => {
                        mic_flat.extend(chunk);
                        while let Ok(more) = rx.try_recv() {
                            mic_flat.extend(more);
                        }
                    }
                    None => {
                        // Mic channel closed (client teardown): finish
                        // with sys-only at delivery pace, below. Hand
                        // the mic route back so the voice encoder sees
                        // the microphone again.
                        mic_rx = None;
                        mic_route.store(false, Ordering::Relaxed);
                    }
                }
            }

            // --- sys: drain everything available, non-blocking ---
            if sys_alive {
                loop {
                    match sys_rx.try_recv() {
                        Ok(chunk) => sys_buffer.extend(chunk),
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            sys_alive = false;
                            break;
                        }
                    }
                }
            }

            // The share is over when sys is gone and its tail drained.
            // 6.9 fix: the old condition also required the mic channel
            // closed — but the mic outlives the share (it's the client's
            // capture), so after `stop` the mux ran forever on mic-only
            // audio: mic_route stayed hijacked and the Ended handler's
            // join wedged the command task (StopShare never sent, mpv
            // never closed). sys_rx's sender is the audio capture thread,
            // whose lifetime IS the share's (shared stop flag); PipeWire
            // suspend is Empty, not Disconnected, so silence can't end
            // it. The tail drains at mic pace first — clean audio outro.
            if !sys_alive && sys_buffer.is_empty() {
                println!("share-audio: ended");
                break;
            }

            // --- frame the step ---
            // Mic-clocked: one step = mic_frames (mic never suspends ⇒
            // real-time pace). Sys-only: one quantum per delivery.
            let sys_frames_available = sys_buffer.len() / 2;
            let mix_frames = if !mic_flat.is_empty() {
                mic_flat.len()
            } else if sys_frames_available > 0 {
                sys_frames_available.min(4800) // cap a step at 100 ms
            } else {
                // No input this round (mic gone, sys suspended+empty):
                // park briefly so we don't spin.
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };

            let mut pcm: Vec<i16> = Vec::with_capacity(mix_frames * 2);
            for i in 0..mix_frames {
                let m = if i < mic_flat.len() { mic_flat[i] } else { 0.0 };
                let (l, r) = if i < sys_frames_available {
                    (sys_buffer[i * 2], sys_buffer[i * 2 + 1])
                } else {
                    (0.0, 0.0) // sys suspended/underrun — mic rides alone
                };
                pcm.push(((l + m).clamp(-1.0, 1.0) * 32767.0) as i16);
                pcm.push(((r + m).clamp(-1.0, 1.0) * 32767.0) as i16);
            }

            // Consume what the step used; cap the remainder.
            let consumed = mix_frames.min(sys_frames_available);
            if consumed > 0 {
                sys_buffer.drain(0..(consumed * 2));
            }
            if sys_buffer.len() > SYS_CAP_SAMPLES {
                let excess = sys_buffer.len() - SYS_CAP_SAMPLES;
                sys_buffer.drain(0..excess);
                capped += (excess / 2) as u64;
                if capped.is_multiple_of(4800) {
                    eprintln!(
                        "share-audio: drift cap dropped {} frames total (pw/cpal rate mismatch?)",
                        capped
                    );
                }
            }

            let mut packets = Vec::new();
            if send.push_pcm(&pcm, &mut packets).is_err() {
                eprintln!("share-audio: encode failed");
                break;
            }
            for (_seq, ts, pkt) in packets {
                let sent = moq.as_ref().is_some_and(|moq| moq.send_audio(&pkt, ts));
                if !sent {
                    println!("share-audio: connection closed");
                    mic_route.store(false, Ordering::Relaxed);
                    return mic_rx;
                }
            }
        }
        mic_route.store(false, Ordering::Relaxed);
        mic_rx
    })
}

/// Entry point: portal dance → threads → supervisor.
///
/// `audio` = Some ⇒ share WITH audio (that tap starts alongside video,
/// same stop flag) — the source is either the default output's monitor
/// or a set of specific application nodes. `options` is the pre-share
/// dialog's caps (see [`ShareOptions`]) and `preview` the sharer's own
/// view of the capture (see [`PreviewSink`]); neither changes the
/// pixels' route, so both are best-effort. Returns the keyframe
/// handle + stop controller. Completion of a stop (user-initiated or
/// desktop-initiated) is reported as ShareEvent::Ended on `events` —
/// only after full teardown.
// Eight arguments by design: the connection, the two feedback slots the
// control reader owns (loss and viewer rate), the event sink, optional
// share audio, the DMA-BUF switch, the dialog's caps, and the preview
// tap. They are deliberately separate — folding them into a struct at
// the one call site that has all of them (the bridge) buys nothing.
#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
pub async fn start(
    conn: quinn::Connection,
    video_loss: Arc<AtomicU32>,
    viewer_fps: Arc<AtomicU32>,
    events: tokio::sync::mpsc::UnboundedSender<ShareEvent>,
    audio: Option<ShareAudioTap>,
    dmabuf: bool,
    options: ShareOptions,
    preview: Option<PreviewSink>,
) -> Result<(ShareHandle, ShareController), String> {
    // 7j: a request for zero-copy is refused up front when this build or
    // this run cannot honor it. Silently downgrading would make the caller
    // measure a CPU copy it believes is not there.
    if dmabuf {
        #[cfg(not(feature = "vaapi"))]
        return Err("dma-buf capture needs a build with the vaapi feature".to_string());
        #[cfg(feature = "vaapi")]
        if !parley_core::video::hw_encode_enabled() {
            return Err("dma-buf capture needs hardware encode (--hw-encode)".to_string());
        }
    }
    let proxy = Screencast::new()
        .await
        .map_err(|e| format!("portal: {e}"))?;
    let session = proxy
        .create_session(Default::default())
        .await
        .map_err(|e| format!("create_session: {e}"))?;

    // The rest of the dance. Everything after create_session owns a
    // live portal session, so on failure we must close it before
    // returning (an async block gives `?` without having to name the
    // session's generic type anywhere).
    let negotiated: Result<(u32, OwnedFd), String> = async {
        proxy
            .select_sources(
                &session,
                SelectSourcesOptions::default()
                    // cursor composited into the frames — what
                    // screen-share users expect
                    .set_cursor_mode(CursorMode::Embedded)
                    .set_sources(SourceType::Monitor | SourceType::Window)
                    .set_multiple(false)
                    .set_persist_mode(PersistMode::DoNot),
            )
            .await
            .map_err(|e| format!("select_sources: {e}"))?;
        let response = proxy
            .start(&session, None, Default::default())
            .await
            .map_err(|e| format!("start: {e}"))?
            .response()
            .map_err(|e| format!("start response: {e}"))?;
        let stream = response
            .streams()
            .first()
            .ok_or("no stream selected")?
            .to_owned();
        let node_id = stream.pipe_wire_node_id();
        let fd = proxy
            .open_pipe_wire_remote(&session, Default::default())
            .await
            .map_err(|e| format!("open_pipe_wire_remote: {e}"))?;
        Ok((node_id, fd))
    }
    .await;
    let (node_id, fd) = match negotiated {
        Ok(v) => v,
        Err(e) => {
            let _ = session.close().await;
            return Err(e);
        }
    };

    let (frame_tx, frame_rx) = std::sync::mpsc::sync_channel::<ToEncoder>(4);
    let pending = Arc::new(AtomicBool::new(false));
    let capture_drops = Arc::new(AtomicU64::new(0));
    let force_idr = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::new(AtomicBool::new(false));

    // Encoder-death signal: whoever owns an encoder fires it on send
    // failure AND on any exit (pw death → rx closes → return → drop).
    // Either way the supervisor must tear everything down — a dead
    // connection must not leave a portal session and pw loop running
    // (found in the 6e netem run: endless "encoder behind").
    let (die_tx, mut die_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    // Created empty before the encoder starts, filled only after the
    // portal/PipeWire setup has succeeded. A camera that cannot open is
    // therefore a normal, screen-only share — no half-started thread.
    let overlay = options.camera_overlay.then(CameraOverlay::new);
    // Only negotiate streams with a server that said it reads them. The
    // snapshot is taken once at startup and shared by the inline (DMA-BUF)
    // encoder and the encoder thread.
    let moq = connect_publisher(&options, ShareKind::Screen, audio.is_some()).await?;
    let handle = ShareHandle {
        flag: force_idr.clone(),
        moq: moq.clone(),
    };
    let controls = ShareControls::new(&options, audio.as_ref().map(|t| t.selection.clone()));
    let sender = ShareSenderArgs {
        conn: conn.clone(),
        moq: moq.clone(),
        die: die_tx.clone(),
        force_idr: force_idr.clone(),
        capture_drops: capture_drops.clone(),
        options: options.clone(),
        controls: controls.clone(),
        overlay: overlay.clone(),
        tap: preview.clone(),
        preview_tx: None,
    };

    let overlay_for_encoder = overlay.clone();
    let (setup_tx, setup_rx) = tokio::sync::oneshot::channel();
    let stop_for_thread = stop_flag.clone();
    let pw_pending = pending.clone();
    let pw_capture_drops = capture_drops.clone();
    let pw_handle = std::thread::spawn(move || {
        pw_thread(
            node_id,
            fd,
            frame_tx,
            pw_pending,
            pw_capture_drops,
            stop_for_thread,
            setup_tx,
            dmabuf,
            sender,
        );
    });
    // 7j: in DMA-BUF mode there is no encoder thread — the capture thread
    // owns the encoder, because the producer's buffer must stay dequeued
    // until the GPU has read it. The channel is unused (and dropped) there.
    let encoder_options = options.clone();
    let controls_for_encoder = controls.clone();
    let enc_handle = if dmabuf {
        drop(frame_rx);
        None
    } else {
        Some(std::thread::spawn(move || {
            encoder_thread(
                frame_rx,
                conn,
                force_idr,
                video_loss,
                viewer_fps.clone(),
                pending,
                capture_drops,
                die_tx,
                encoder_options,
                controls_for_encoder,
                overlay_for_encoder,
                preview,
                moq,
            )
        }))
    };

    // Surface pw setup failures (and close the session on them). A
    // failure must stop and join BOTH threads before returning: the
    // PipeWire loop holds an fd and the encoder thread holds the MoQ
    // publisher, so merely dropping the JoinHandles would detach them and
    // leave a dead share's UDP session and portal stream alive.
    let abort_setup = |pw: std::thread::JoinHandle<()>,
                       enc: Option<std::thread::JoinHandle<()>>| {
        stop_flag.store(true, Ordering::Relaxed);
        let _ = pw.join();
        if let Some(enc) = enc {
            let _ = enc.join();
        }
    };
    let setup = tokio::time::timeout(Duration::from_secs(5), setup_rx).await;
    match setup {
        Ok(Ok(Ok(()))) => {}
        Ok(Ok(Err(e))) => {
            abort_setup(pw_handle, enc_handle);
            let _ = session.close().await;
            return Err(format!("pipewire: {e}"));
        }
        Ok(Err(_)) => {
            // oneshot dropped unsent: the thread died before signaling
            abort_setup(pw_handle, enc_handle);
            let _ = session.close().await;
            return Err("pipewire setup thread died".to_string());
        }
        Err(_) => {
            abort_setup(pw_handle, enc_handle);
            let _ = session.close().await;
            return Err("pipewire setup timeout".to_string());
        }
    }

    // 6.9: audio capture starts only after video setup succeeded — an
    // early return must never strand an audio thread. Same stop flag:
    // teardown kills both; the capture's channel-sender dropping is
    // what tells the mux the share ended.
    if let Some(tap) = audio {
        start_audio_capture(stop_flag.clone(), tap);
    }

    // The camera overlay starts only after the screen's setup succeeded.
    // A missing camera is logged and leaves `overlay` empty; the screen
    // stream is unaffected.
    let overlay_handle = match (&overlay, options.camera_overlay) {
        (Some(slot), true) => match camera::start_overlay(stop_flag.clone(), slot.clone()) {
            Ok(handle) => Some(handle),
            Err(e) => {
                eprintln!("share: camera overlay unavailable ({e}); sharing the screen only");
                None
            }
        },
        _ => None,
    };

    // Supervisor: the single owner of the portal session. One select,
    // no loop — the first of (user stop, desktop Closed) wins, teardown
    // runs once, Ended is sent exactly once.
    let (stop_tx, mut stop_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    tokio::spawn(async move {
        // Box::pin: whether ashpd's signal stream is Unpin is
        // unverified; Pin<Box<S>> is Unpin unconditionally, so .next()
        // compiles either way.
        let mut closed = session.receive_closed().await.ok().map(Box::pin);
        if closed.is_none() {
            eprintln!("share: portal Closed watch failed — stop must come from \"stop\"");
        }
        let (external, reason) = match closed.as_mut() {
            Some(signals) => tokio::select! {
                biased;
                _ = stop_rx.recv() => (false, "stop requested"),
                _ = signals.next() => (true, "the desktop closed the capture session"),
                _ = die_rx.recv() => (false, "capture pipeline ended"),
            },
            None => {
                tokio::select! {
                    _ = stop_rx.recv() => (false, "stop requested"),
                    _ = die_rx.recv() => (false, "capture pipeline ended"),
                }
            }
        };
        eprintln!("share: ending — {reason}");

        // Teardown, in order: pw loop stop → join threads → close the
        // portal session (kills the desktop's sharing indicator) →
        // report. Joins run on the blocking pool with timeouts so a
        // stuck thread can't stall a worker.
        stop_flag.store(true, Ordering::Relaxed);
        match tokio::time::timeout(
            Duration::from_secs(2),
            tokio::task::spawn_blocking(move || pw_handle.join()),
        )
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(_)) => eprintln!("share: pw thread join failed"),
            Err(_) => eprintln!("share: pw thread did not stop within 2 s — leaked"),
        }
        if let Some(enc_handle) = enc_handle {
            match tokio::time::timeout(
                Duration::from_secs(5),
                tokio::task::spawn_blocking(move || enc_handle.join()),
            )
            .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(_)) => eprintln!("share: encoder thread join failed"),
                Err(_) => eprintln!("share: encoder thread did not stop within 5 s — leaked"),
            }
        }
        if let Some(overlay_handle) = overlay_handle {
            match tokio::time::timeout(
                Duration::from_secs(2),
                tokio::task::spawn_blocking(move || overlay_handle.join()),
            )
            .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(_)) => eprintln!("share: camera overlay thread join failed"),
                Err(_) => {
                    eprintln!("share: camera overlay thread did not stop within 2 s — leaked")
                }
            }
        }
        // Already-closed (external stop) is fine — errors ignored.
        let _ = session.close().await;
        let _ = events.send(ShareEvent::Ended { external });
    });

    Ok((handle, ShareController { stop_tx, controls }))
}

#[cfg(all(test, feature = "vaapi", target_os = "linux"))]
mod dmabuf_negotiation_tests {
    use super::{buffers_data_type_property, modifier_property};
    use pipewire::spa::pod::{ChoiceValue, PropertyFlags, Value};
    use pipewire::spa::utils::ChoiceEnum;

    /// The two properties that decide whether the share gets the
    /// compositor's buffers at all. A wrong bit or a missing modifier does
    /// not fail loudly — the producer quietly hands over a mapped copy, or
    /// refuses the format — so both are pinned here.
    ///
    /// 7j reasoning: the memory type lives in SPA_PARAM_Buffers (the format
    /// object has no dataType key in this protocol version), and the
    /// modifier property with MANDATORY is what marks a format offer as
    /// DMA-BUF.
    #[test]
    fn the_dmabuf_offer_asks_for_the_right_memory() {
        let modifier = modifier_property();
        assert_eq!(
            modifier.key,
            pipewire::spa::param::format::FormatProperties::VideoModifier.as_raw(),
            "the modifier property must be SPA_FORMAT_VIDEO_modifier"
        );
        assert_eq!(
            modifier.flags,
            PropertyFlags::MANDATORY,
            "without MANDATORY a producer may ignore the modifier and send memfd"
        );
        match modifier.value {
            Value::Choice(ChoiceValue::Long(choice)) => match choice.1 {
                ChoiceEnum::Enum {
                    default,
                    alternatives,
                } => {
                    // INVALID is what xdg-desktop-portal-hyprland offers for
                    // its own buffers; LINEAR is what a GBM allocator picks.
                    // An offer that cannot match the producer's own list
                    // fails negotiation with "no more input formats".
                    assert_eq!(
                        default, 0x00ff_ffff_ffff_ffff,
                        "the default modifier must be DRM_FORMAT_MOD_INVALID"
                    );
                    assert_eq!(
                        alternatives,
                        vec![0x00ff_ffff_ffff_ffff, 0],
                        "INVALID and LINEAR are the two importable tilings"
                    );
                }
                other => panic!("the modifier must be an enum choice, got {other:?}"),
            },
            other => panic!("the modifier must be a Long choice, got {other:?}"),
        }

        let buffers = buffers_data_type_property();
        assert_eq!(
            buffers.key, 6,
            "the data-type key is SPA_PARAM_BUFFERS_dataType"
        );
        match buffers.value {
            Value::Choice(ChoiceValue::Int(choice)) => match choice.1 {
                ChoiceEnum::Flags { default, flags } => {
                    // SPA_DATA_Invalid, MemPtr, MemFd, DmaBuf = 0, 1, 2, 3.
                    assert_eq!(flags, vec![1 << 3], "only the DMA-BUF bit is offered");
                    assert_eq!(default, 1 << 3);
                }
                other => panic!("the data type must be a flags choice, got {other:?}"),
            },
            other => panic!("the data type must be an Int choice, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution_cap_preserves_aspect_and_never_upscales() {
        assert_eq!(fit_encoder_dims(1920, 1080, None), (1920, 1080));
        assert_eq!(fit_encoder_dims(1367, 769, None), (1366, 768));
        assert_eq!(fit_encoder_dims(1920, 1080, Some(720)), (1280, 720));
        assert_eq!(fit_encoder_dims(1920, 1080, Some(480)), (852, 480));
        assert_eq!(
            fit_encoder_dims(1280, 720, Some(1080)),
            (1280, 720),
            "a cap above the capture leaves it alone"
        );
        assert_eq!(
            fit_encoder_dims(2560, 1080, Some(720)),
            (1706, 720),
            "ultrawide keeps its shape"
        );
        let (w, h) = fit_encoder_dims(1366, 769, Some(480));
        assert!(
            w.is_multiple_of(2) && h.is_multiple_of(2),
            "openh264 needs even dimensions, got {w}x{h}"
        );
    }

    #[test]
    fn downscale_is_nearest_neighbour() {
        // 2x2 source, each pixel a distinct byte pattern → 1x1 picks the
        // top-left sample; no averaging.
        let src: Vec<u8> = (0..4u8)
            .flat_map(|i| [i * 10, i * 10 + 1, i * 10 + 2, 255])
            .collect();
        let mut out = Vec::new();
        assert!(scale_bgra(&src, 2, 2, 2 * 4, 1, 1, &mut out));
        assert_eq!(out, vec![0, 1, 2, 255]);
        // A tight destination from a strided source.
        let mut out = Vec::new();
        assert!(scale_bgra(&src, 2, 2, 2 * 4, 2, 2, &mut out));
        assert_eq!(out, src);
        assert!(!scale_bgra(&src[..6], 2, 2, 2 * 4, 1, 1, &mut out));
    }

    /// An opaque-black preview canvas, primed the way the preview thread
    /// primes it (the letterbox bars stay black without being rewritten).
    fn blank_canvas(w: usize, h: usize) -> Vec<u8> {
        let mut canvas = vec![0u8; w * h * 4];
        for px in canvas.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        canvas
    }

    #[test]
    fn preview_canvas_follows_the_stream() {
        // The sharpness fix: a 1080p stream is previewed at 1080p, so the
        // sharer sees what viewers get and a fullscreen page has pixels
        // to show. The old fixed canvas was 640x360 whatever the stream.
        assert_eq!(preview_target(1920, 1080), (1920, 1080));
        // An ultrawide capture (the polaris box's 3440x1440) keeps its
        // shape instead of being squeezed into 16:9 with bars: the page
        // then uses the preview's real aspect rather than 16:9.
        let (tw, th) = preview_target(3440, 1440);
        assert_eq!(tw, 2560, "the ceiling, not the 640 placeholder");
        assert!(th.abs_diff(1072) <= 2, "even and near 21:9: {tw}x{th}");
        assert!((tw as f64 / th as f64 - 3440.0 / 1440.0).abs() < 0.01);
        // 4K stops at the ceiling, both axes by one factor.
        assert_eq!(preview_target(3840, 2160), (2560, 1440));
        // Unknown geometry falls back to the seeded placeholder.
        assert_eq!(preview_target(0, 0), (PREVIEW_WIDTH, PREVIEW_HEIGHT));
    }

    #[test]
    fn preview_is_unscaled_when_the_encoder_keeps_the_capture_size() {
        // 16:9 fills the canvas exactly, and the swizzle is BGRA→RGBA.
        let src = [10u8, 20, 30, 255].repeat(1920 * 1080);
        let mut canvas = blank_canvas(1920, 1080);
        assert!(render_preview(
            &src,
            1920,
            1080,
            1920 * 4,
            &mut canvas,
            1920,
            1080
        ));
        assert_eq!(&canvas[0..4], &[30, 20, 10, 255]);
        let last = (1080 * 1920 - 1) * 4;
        assert_eq!(&canvas[last..last + 4], &[30, 20, 10, 255], "last pixel");

        // A 4:3 capture into a 4:3 canvas of the same size: no bars, and
        // the last row is written (the 1:1 path must not stop early).
        let src = vec![255u8; 800 * 600 * 4];
        let mut canvas = blank_canvas(800, 600);
        assert!(render_preview(
            &src,
            800,
            600,
            800 * 4,
            &mut canvas,
            800,
            600
        ));
        let last = (600 * 800 - 1) * 4;
        assert_eq!(&canvas[last..last + 4], &[255, 255, 255, 255]);
    }

    #[test]
    fn preview_letterboxes_only_when_the_shapes_differ() {
        // A portrait capture into a 16:9 canvas keeps its shape, centred
        // on the opaque black the thread primed.
        let src = vec![255u8; 1080 * 1920 * 4];
        let mut canvas = blank_canvas(1920, 1080);
        assert!(render_preview(
            &src,
            1080,
            1920,
            1080 * 4,
            &mut canvas,
            1920,
            1080
        ));
        assert_eq!(&canvas[0..4], &[0, 0, 0, 255], "pillarbox bar");
        let mid = (1080 / 2 * 1920 + 1920 / 2) * 4;
        assert_eq!(&canvas[mid..mid + 4], &[255, 255, 255, 255], "centred");

        let (_, _, pw, ph) = preview_region(1080, 1920, 1920, 1080).expect("region");
        assert_eq!(ph, 1080);
        assert!((pw as f64 / ph as f64 - 1080.0 / 1920.0).abs() < 0.01);
        // And an ultrawide stream almost fills the canvas the ceiling
        // gives it: a rounding row, not a letterbox.
        let (tw, th) = preview_target(3440, 1440);
        let (x0, y0, pw, ph) = preview_region(3440, 1440, tw, th).expect("region");
        // A couple of rows/columns of rounding, not a letterbox: the
        // whole canvas (and so the fullscreen page) is picture.
        assert!(
            x0 <= 2 && pw.abs_diff(tw) <= 4,
            "{x0},{y0} {pw}x{ph} in {tw}x{th}"
        );
        assert_eq!((y0, ph), (0, th));
    }

    /// Informational, like the core crate's `*_cost` tests: the preview
    /// thread's per-frame cost now that the canvas follows the stream.
    /// A number, not an assertion — but the number is what says whether
    /// "the sharer sees what is sent" is affordable at 60 fps. Run with
    /// `--release`; a debug build is not a measurement.
    #[test]
    fn preview_render_cost() {
        for (w, h) in [(1920usize, 1080usize), (2560, 1070)] {
            let src = vec![7u8; w * h * 4];
            let mut canvas = blank_canvas(w, h);
            let n = 20u32;
            let started = std::time::Instant::now();
            for _ in 0..n {
                assert!(render_preview(&src, w, h, w * 4, &mut canvas, w, h));
            }
            let ms = started.elapsed().as_secs_f64() * 1000.0 / f64::from(n);
            println!(
                "  {w}x{h}: preview {ms:.2} ms/frame ({:.0} fps ceiling)",
                1000.0 / ms
            );
        }
    }

    #[test]
    fn preview_scales_a_capped_stream_like_the_encoder_does() {
        // Capture 3840x2160 encoded at 1920x1080: nearest-neighbour, so
        // the preview's top-left pixel is the capture's.
        let mut src = vec![0u8; 3840 * 2160 * 4];
        src[0..4].copy_from_slice(&[1, 2, 3, 255]);
        let mut canvas = blank_canvas(1920, 1080);
        assert!(render_preview(
            &src,
            3840,
            2160,
            3840 * 4,
            &mut canvas,
            1920,
            1080
        ));
        assert_eq!(&canvas[0..4], &[3, 2, 1, 255]);
    }

    /// The camera inset is opaque, in the bottom-right corner, and does
    /// not touch the rest of the frame.
    #[test]
    fn camera_overlay_lands_in_the_corner() {
        let (w, h) = (320usize, 180usize);
        let mut dst = vec![0u8; w * h * 4];
        let cam = vec![255u8; 4 * 4 * 4];
        ShareEncoder::draw_camera_overlay(&mut dst, w, h, &cam, 4, 4);
        // 25% wide, square for a square camera, 8 px margin.
        let x = w - w / 4 - 8 + 5;
        let y = h - w / 4 - 8 + 5;
        assert_eq!(&dst[(y * w + x) * 4..][..4], &[255, 255, 255, 255]);
        assert_eq!(&dst[0..4], &[0, 0, 0, 0], "the screen outside stays put");
    }
}

/// The per-app collector: pure sample bookkeeping, no PipeWire, so it
/// runs in CI (the capture path itself needs a live graph).
#[cfg(all(test, not(windows)))]
mod share_audio_tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn source(samples: &[f32]) -> Rc<RefCell<PlayerSource>> {
        Rc::new(RefCell::new(PlayerSource {
            buf: samples.iter().copied().collect(),
            primed: false,
        }))
    }

    /// Touches the live graph, so it is opt-in like the audio-device
    /// tests: `PARLEY_AUDIO=1 cargo test -p parley-client \
    ///   --features screen-capture lists_players -- --nocapture`.
    #[test]
    fn lists_players_when_hardware_enabled() {
        if std::env::var("PARLEY_AUDIO")
            .map(|v| v != "1")
            .unwrap_or(true)
        {
            eprintln!("skipping (set PARLEY_AUDIO=1 to enable)");
            return;
        }
        let players = list_audio_players().expect("PipeWire reachable");
        eprintln!("players: {players:?}");
        assert!(
            players
                .iter()
                .all(|p| !is_parley(&p.name) && !is_parley(&p.app)),
            "this client's own playback must never be offered"
        );
        // One row per application key.
        let mut keys: Vec<&str> = players.iter().map(|p| p.key.as_str()).collect();
        keys.sort_unstable();
        let before = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), before, "one picker row per app key");
    }

    #[test]
    fn unprimed_source_contributes_silence_and_keeps_its_backlog() {
        let s = source(&[0.5; 8]);
        let sources = vec![s.clone()];
        let mix = collect_mix(&sources, 16);
        assert_eq!(mix, vec![0.0; 16]);
        assert_eq!(s.borrow().buf.len(), 8);
    }

    #[test]
    fn primed_source_passes_through_and_two_sum_to_a_clamp() {
        let one = source(&[0.75; PLAYER_PREBUFFER_SAMPLES * 2]);
        one.borrow_mut().primed = true;
        let sources = vec![one.clone()];
        assert_eq!(collect_mix(&sources, 8), vec![0.75; 8]);
        assert_eq!(one.borrow().buf.len(), PLAYER_PREBUFFER_SAMPLES * 2 - 8);

        let a = source(&[0.75; PLAYER_PREBUFFER_SAMPLES]);
        a.borrow_mut().primed = true;
        let b = source(&[0.75; PLAYER_PREBUFFER_SAMPLES]);
        b.borrow_mut().primed = true;
        let mixed = vec![a, b];
        assert_eq!(collect_mix(&mixed, 4), vec![1.0; 4]);
    }

    #[test]
    fn underrun_fills_the_tail_with_silence() {
        let short = source(&[1.0, 1.0]);
        short.borrow_mut().primed = true;
        let sources = vec![short];
        assert_eq!(collect_mix(&sources, 4), vec![1.0, 1.0, 0.0, 0.0]);
    }

    #[test]
    fn a_source_primes_once_it_reaches_the_prebuffer() {
        let s = source(&[0.25; PLAYER_PREBUFFER_SAMPLES - 4]);
        let sources = vec![s.clone()];
        // Below the prebuffer: still filling, silence, backlog intact.
        assert_eq!(collect_mix(&sources, 4), vec![0.0; 4]);
        assert!(!s.borrow().primed);
        assert_eq!(s.borrow().buf.len(), PLAYER_PREBUFFER_SAMPLES - 4);
        // The next callback crosses the threshold; from then on it is a
        // normal source.
        s.borrow_mut().buf.extend([0.25; 8]);
        assert_eq!(collect_mix(&sources, 4), vec![0.25; 4]);
        assert!(s.borrow().primed);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parley_nodes_and_other_inputs_are_never_players() {
        let props = |pairs: &'static [(&'static str, &'static str)]| {
            move |key: &str| pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
        };
        // Our ALSA/Pulse playback node (from a real pw-dump): named after
        // the binary, no process id exposed — must still be rejected.
        let parley = props(&[
            ("media.class", "Stream/Output/Audio"),
            ("node.name", "alsa_playback.parley"),
            ("application.name", "PipeWire ALSA [parley]"),
            ("node.description", "ALSA Playback [parley]"),
        ]);
        assert!(audio_player_from_props(79, "99999", parley).is_none());
        // A sink or capture stream is not a playback stream.
        let sink = props(&[("media.class", "Audio/Sink"), ("node.name", "sink")]);
        assert!(audio_player_from_props(1, "99999", sink).is_none());
        // A normal app with a process id keeps a pid-scoped key.
        let app = props(&[
            ("media.class", "Stream/Output/Audio"),
            ("node.name", "firefox"),
            ("application.name", "Firefox"),
            ("application.process.id", "46056"),
            ("application.process.binary", "firefox"),
            ("node.description", "Firefox audio"),
        ]);
        let player = audio_player_from_props(93, "99999", app).expect("player");
        assert_eq!(player.key, "pid:46056:firefox");
        assert_eq!(player.app, "Firefox");
        // The same process/app always produces the same key.
        assert_eq!(
            audio_player_key(Some("46056"), "Firefox"),
            audio_player_key(Some("46056"), "firefox")
        );
        // Native PipeWire clients often expose no pid: the app name is
        // the stable identity, not the transient node name.
        let native = props(&[
            ("media.class", "Stream/Output/Audio"),
            ("node.name", "metrolist-audio"),
            ("application.name", "Metrolist"),
        ]);
        let player = audio_player_from_props(69, "99999", native).expect("player");
        assert_eq!(player.key, "app:metrolist");
        // The process id guard catches playback whose name says nothing.
        let own = props(&[
            ("media.class", "Stream/Output/Audio"),
            ("node.name", "cpal-pulseaudio-123"),
            ("application.name", "cpal-pulseaudio-123"),
            ("application.process.id", "123"),
        ]);
        assert!(audio_player_from_props(80, "123", own).is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_selection_locks_onto_the_app_and_never_a_fallback() {
        use std::collections::BTreeMap;
        let player = |id: u32, key: &str, app: &str| AudioPlayer {
            id,
            key: key.to_string(),
            name: app.to_lowercase(),
            app: app.to_string(),
            description: app.to_string(),
        };
        let mut nodes = BTreeMap::new();
        nodes.insert(5, player(5, "pid:10:firefox", "Firefox"));
        nodes.insert(6, player(6, "pid:11:mpv", "mpv"));
        let mut sel = ShareAudioSelection {
            enabled: true,
            keys: vec!["pid:10:firefox".to_string()],
        };
        // Only the selected app is targeted. Parley's own playback is
        // never in `nodes` (the registry filter removes it), and there is
        // no default-output fallback in this path.
        let ids = |list: Vec<AudioPlayer>| -> Vec<u32> { list.iter().map(|p| p.id).collect() };
        assert_eq!(ids(selected_targets(&nodes, &sel)), vec![5]);
        // The app's node disappears: nothing is targeted.
        nodes.remove(&5);
        assert!(selected_targets(&nodes, &sel).is_empty());
        // The app creates a new node (new id, same key): it is picked up
        // again with no user action.
        nodes.insert(42, player(42, "pid:10:firefox", "Firefox"));
        assert_eq!(ids(selected_targets(&nodes, &sel)), vec![42]);
        // Turning share audio off silences everything.
        sel.enabled = false;
        assert!(selected_targets(&nodes, &sel).is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn per_app_capture_streams_never_reconnect_to_the_default_sink() {
        let flags = capture_flags();
        assert!(flags.contains(pw::stream::StreamFlags::DONT_RECONNECT));
        assert!(flags.contains(pw::stream::StreamFlags::AUTOCONNECT));
    }
}
