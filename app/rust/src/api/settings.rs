//! Persisted client preferences.
//!
//! Path: `$XDG_CONFIG_HOME/parley/settings.toml` — the same directory as
//! the remembered login and the TOFU pins, but a different file: this one
//! holds no credential, so losing it costs the user their preferences and
//! nothing else. A file that does not parse falls back to the defaults
//! (an older build's file must not lock anyone out of the app) and is
//! rewritten on the next save.
//!
//! The values are read where they take effect, not mirrored into a dozen
//! statics: [`show_share_preview`] is checked by the capture tap on every
//! encoded frame, [`echo_cancel`] at voice start, and `save` applies the
//! hardware-encode preference through the same call the old in-bar toggle
//! used. A change therefore needs no restart to apply to the NEXT share
//! or voice connection; a running one keeps what it started with (the
//! encoder's backend and the AEC are fixed at creation).

use std::path::PathBuf;
use std::sync::{LazyLock, RwLock};

use serde::{Deserialize, Serialize};

/// Everything the settings page edits. `#[serde(default)]` is on the
/// container so a file written by an older build (fewer fields) loads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    /// Prefer the platform hardware encoder (VA-API, Media Foundation or
    /// MediaCodec). Applied by `save`; a share in flight
    /// keeps the backend it was created with.
    pub hw_encode: bool,
    /// Show the sharer their own frame while sharing. Off = the capture
    /// tap does no work at all.
    pub show_share_preview: bool,
    /// Default resolution cap for a new share, in pixels of height.
    /// 0 = the capture's own size (never upscaled).
    pub share_height: u32,
    /// Default frame-rate cap for a new share. 0 = the source rate.
    pub share_fps: u32,
    /// Run echo cancellation on speech channels. Music channels never
    /// use it (transparency wins there), whatever this says.
    pub echo_cancel: bool,
    /// Echo-canceller strength, 1..3 (light, balanced, strong). Only
    /// consulted when `echo_cancel` is on; a value written by hand is
    /// clamped at voice start.
    pub echo_level: u8,
    /// Noise-suppression strength, 0..3 (off, low, moderate, strong).
    /// `Strong` maps to WebRTC's `High`, not `VeryHigh`: the latter is the
    /// setting that starts eating consonants on a phone speaker.
    pub noise_level: u8,
    /// Capture device name, or empty for the system default. A saved
    /// device that has since disappeared falls back to the default.
    pub input_device: String,
    /// Render device name, or empty for the system default.
    pub output_device: String,
    /// Apply automatic gain to the microphone before encoding. Off by
    /// default: it changes the signal, and a user with a good interface
    /// should not have that done silently.
    pub mic_autogain: bool,
    /// Target RMS level for automatic gain, in dBFS (-36..-6).
    pub mic_autogain_target_db: i32,
    /// Raise a desktop notification when somebody pokes this client. Off by
    /// default: the in-app notice and the poke cue already say so, and a
    /// system banner is the louder option. The Shell side decides how to
    /// show it; a build without a notification backend simply ignores it.
    pub poke_notifications: bool,
    /// Raise a system notification for new chat messages from other
    /// people. On by default: chat is the main conversation channel and
    /// the banner is only useful when it reaches outside the window.
    /// Android needs the runtime POST_NOTIFICATIONS permission first.
    pub chat_notifications: bool,
    /// Auto-download incoming chat attachments smaller than this, in MB.
    /// 0 turns auto-download off (the default); the comparison is strict.
    pub auto_download_max_mb: u32,
    /// Folder auto-downloaded attachments are saved in. Empty means the
    /// Parley folder itself (the directory that holds `settings.toml`).
    pub auto_download_dir: String,
    /// Show the opt-in Parley tray dashboard (audio, sharing and channel
    /// controls) on desktop systems. Off by default.
    pub system_tray: bool,
    /// Global shortcut that toggles the microphone mute; empty = off.
    pub shortcut_toggle_mute: String,
    /// Global shortcut that toggles deafen/output mute; empty = off.
    pub shortcut_toggle_deafen: String,
    /// Global shortcut that toggles AFK; empty = off.
    pub shortcut_toggle_afk: String,
    /// Global shortcut that stops our own screen/camera stream; empty = off.
    pub shortcut_close_stream: String,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            // VA-API stays opt-in on Linux (§8: VCE can wedge the GPU).
            // Media Foundation and MediaCodec are the platform's normal
            // encode path and fall back at runtime, so a fresh Windows or
            // Android install starts on hardware.
            #[cfg(any(windows, target_os = "android"))]
            hw_encode: true,
            #[cfg(not(any(windows, target_os = "android")))]
            hw_encode: false,
            // On by default: the first thing a first-time sharer asks is
            // "did I grab the right window?".
            show_share_preview: true,
            // Source resolution/rate: the dialog's "Source" option, and
            // the behaviour every release before this one had.
            share_height: 0,
            share_fps: 0,
            echo_cancel: true,
            // Android is the speaker + built-in-mic case: default to the
            // strongest pair that does not distort speech. Desktop keeps
            // the balanced defaults; the sliders are one tap away either
            // way, and the file is per-machine.
            #[cfg(target_os = "android")]
            echo_level: 3,
            #[cfg(not(target_os = "android"))]
            echo_level: 2,
            #[cfg(target_os = "android")]
            noise_level: 3,
            #[cfg(not(target_os = "android"))]
            noise_level: 2,
            input_device: String::new(),
            output_device: String::new(),
            mic_autogain: false,
            mic_autogain_target_db: -18,
            poke_notifications: false,
            chat_notifications: true,
            auto_download_max_mb: 0,
            auto_download_dir: String::new(),
            system_tray: false,
            shortcut_toggle_mute: String::new(),
            shortcut_toggle_deafen: String::new(),
            shortcut_toggle_afk: String::new(),
            shortcut_close_stream: String::new(),
        }
    }
}

/// The device names the settings page offers. Plain strings because they
/// cross the Flutter bridge; the configured value is the exact name cpal
/// reports, and an empty string means "system default".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDevices {
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
}

/// Enumerate the default host's devices. A build without `audio-device`
/// has no cpal and returns the same kind of readable error as voice start.
pub fn audio_devices() -> Result<AudioDevices, String> {
    #[cfg(feature = "audio-device")]
    {
        let (inputs, outputs) =
            parley_core::audio::device::list_devices().map_err(|e| e.to_string())?;
        Ok(AudioDevices { inputs, outputs })
    }
    #[cfg(not(feature = "audio-device"))]
    {
        Err("audio-device support is not built in".to_string())
    }
}

/// A consistent snapshot of the audio preferences for one voice start.
/// Read once, on the device thread, so a save cannot change half of the
/// stream setup while it is being built.
#[cfg(feature = "audio-device")]
#[derive(Debug, Clone)]
pub(crate) struct AudioPrefs {
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub mic_autogain: bool,
    pub mic_autogain_target_db: i32,
}

#[cfg(feature = "audio-device")]
pub(crate) fn audio_prefs() -> AudioPrefs {
    let settings = CURRENT.read().unwrap();
    let named = |name: &str| {
        let name = name.trim();
        (!name.is_empty()).then(|| name.to_string())
    };
    AudioPrefs {
        input_device: named(&settings.input_device),
        output_device: named(&settings.output_device),
        mic_autogain: settings.mic_autogain,
        mic_autogain_target_db: settings.mic_autogain_target_db.clamp(-36, -6),
    }
}

/// Whether a file of `size` bytes is strictly under a limit of `max_mb`
/// megabytes. Zero disables auto-download and an empty file is never
/// worth fetching.
pub(crate) fn under_auto_download_limit(size: u64, max_mb: u32) -> bool {
    max_mb > 0 && size > 0 && size < u64::from(max_mb) * 1024 * 1024
}

/// Whether an incoming attachment of `size` bytes should be fetched
/// automatically under the saved threshold.
pub(crate) fn should_auto_download(size: u64) -> bool {
    under_auto_download_limit(size, CURRENT.read().unwrap().auto_download_max_mb)
}

/// Where auto-downloaded chat attachments go: the saved folder, or the
/// Parley folder itself when none was chosen.
pub(crate) fn attachment_download_dir() -> PathBuf {
    let custom = CURRENT.read().unwrap().auto_download_dir.trim().to_string();
    if custom.is_empty() {
        config_dir().join("parley")
    } else {
        PathBuf::from(custom)
    }
}

fn config_dir() -> PathBuf {
    // Android sets this to the app's private files dir (same rule as
    // login.rs); XDG/HOME are not useful inside an app sandbox.
    if let Some(dir) = std::env::var_os("PARLEY_DATA_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    // Windows has neither XDG_CONFIG_HOME nor HOME; %APPDATA% is the
    // per-user root there (same rule as login.rs).
    #[cfg(windows)]
    if let Some(dir) = std::env::var_os("APPDATA").filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| PathBuf::from(h).join(".config"))
        })
        .unwrap_or_else(|| PathBuf::from("."))
}

fn settings_path() -> PathBuf {
    config_dir().join("parley").join("settings.toml")
}

/// The live copy: one read at first use, then every save updates it.
/// Readers on the capture path must never touch the disk.
///
/// The first read also applies the persisted hardware-encode preference:
/// it lives in a process-global in `parley_core`, so a preference saved
/// last session would otherwise be forgotten on every launch.
static CURRENT: LazyLock<RwLock<AppSettings>> = LazyLock::new(|| {
    let settings = read().unwrap_or_default();
    #[cfg(feature = "video")]
    parley_core::video::set_hw_encode(settings.hw_encode);
    RwLock::new(settings)
});

/// The settings as the UI should show them.
pub fn load() -> AppSettings {
    CURRENT.read().unwrap().clone()
}

/// Persist and apply. Atomic write (tmp + rename) like the login file;
/// no `chmod` needed — there is nothing secret here.
pub fn save(settings: AppSettings) -> Result<(), String> {
    write(&settings_path(), &settings)?;
    install(settings);
    Ok(())
}

/// Apply a saved value to the process: the live copy plus the
/// hardware-encode global. Split from [`save`] so the disk half and the
/// in-memory wiring are testable on their own (no `XDG_CONFIG_HOME`
/// juggling in a test binary whose other tests use it).
fn install(settings: AppSettings) {
    #[cfg(feature = "video")]
    let hw = settings.hw_encode;
    // Touch the live copy FIRST: on a first-use `install` that read
    // initializes from the file and applies the file's preference, so
    // setting the global before it would be overwritten by the old value.
    *CURRENT.write().unwrap() = settings;
    #[cfg(feature = "video")]
    parley_core::video::set_hw_encode(hw);
}

/// Interior reads for the hot paths. Gated like their only callers: a
/// build without the capture tap has nothing to ask.
#[cfg(feature = "screen-capture")]
pub(crate) fn show_share_preview() -> bool {
    CURRENT.read().unwrap().show_share_preview
}

#[cfg(feature = "audio-device")]
pub(crate) fn echo_cancel() -> bool {
    CURRENT.read().unwrap().echo_cancel
}

#[cfg(feature = "audio-device")]
pub(crate) fn echo_level() -> u8 {
    CURRENT.read().unwrap().echo_level.clamp(1, 3)
}

#[cfg(feature = "audio-device")]
pub(crate) fn noise_level() -> u8 {
    CURRENT.read().unwrap().noise_level.min(3)
}

fn read() -> Result<AppSettings, String> {
    read_at(&settings_path())
}

fn read_at(path: &std::path::Path) -> Result<AppSettings, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(AppSettings::default()),
        Err(e) => return Err(format!("read {}: {e}", path.display())),
    };
    toml::from_str(&text).map_err(|e| format!("parse {}: {e}", path.display()))
}

fn write(path: &std::path::Path, settings: &AppSettings) -> Result<(), String> {
    let text = toml::to_string(settings).map_err(|e| format!("encode settings: {e}"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("install {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_file_loads_with_defaults() {
        let text = "hw_encode = true\n";
        let parsed: AppSettings = toml::from_str(text).expect("partial settings");
        assert!(parsed.hw_encode);
        assert_eq!(parsed.share_height, AppSettings::default().share_height);
        assert!(parsed.show_share_preview, "default keeps the preview on");
        assert!(!parsed.mic_autogain, "autogain stays opt-in");
        assert_eq!(parsed.mic_autogain_target_db, -18);
        assert!(!parsed.poke_notifications, "system pokes stay opt-in");
        assert!(parsed.chat_notifications, "chat notifications start on");
        assert_eq!(parsed.auto_download_max_mb, 0, "auto-download starts off");
        assert_eq!(parsed.auto_download_dir, "");
        assert!(!parsed.system_tray, "the tray dashboard stays opt-in");
        assert_eq!(parsed.shortcut_toggle_mute, "");
        assert_eq!(parsed.shortcut_toggle_deafen, "");
        assert_eq!(parsed.shortcut_toggle_afk, "");
        assert_eq!(parsed.shortcut_close_stream, "");
        assert_eq!(parsed.echo_level, AppSettings::default().echo_level);
        assert_eq!(parsed.noise_level, AppSettings::default().noise_level);
    }

    #[test]
    fn auto_download_limit_is_strict_and_zero_is_off() {
        assert!(!under_auto_download_limit(1024, 0));
        assert!(!under_auto_download_limit(0, 5));
        assert!(under_auto_download_limit(5 * 1024 * 1024 - 1, 5));
        assert!(
            !under_auto_download_limit(5 * 1024 * 1024, 5),
            "the limit is under, not up to"
        );
        assert!(!under_auto_download_limit(6 * 1024 * 1024, 5));
    }

    #[test]
    fn round_trips_through_the_file() {
        let dir = std::env::temp_dir().join(format!("parley-settings-{}", std::process::id()));
        let path = dir.join("parley").join("settings.toml");
        let settings = AppSettings {
            hw_encode: true,
            show_share_preview: false,
            share_height: 720,
            share_fps: 30,
            echo_cancel: false,
            echo_level: 1,
            noise_level: 3,
            input_device: "Studio Mic".to_string(),
            output_device: "Headphones".to_string(),
            mic_autogain: true,
            mic_autogain_target_db: -20,
            poke_notifications: true,
            chat_notifications: false,
            auto_download_max_mb: 5,
            auto_download_dir: "/tmp/parley-attachments".to_string(),
            system_tray: true,
            shortcut_toggle_mute: "ctrl+alt+m".to_string(),
            shortcut_toggle_deafen: "ctrl+alt+d".to_string(),
            shortcut_toggle_afk: "ctrl+alt+a".to_string(),
            shortcut_close_stream: "ctrl+alt+s".to_string(),
        };
        write(&path, &settings).expect("write");
        assert_eq!(read_at(&path).expect("read"), settings);

        // The file the app actually uses lives beside the login and the
        // TOFU pins.
        assert!(
            settings_path().ends_with("parley/settings.toml"),
            "unexpected path: {}",
            settings_path().display()
        );

        // A corrupt file is an error the caller falls back from, not a
        // startup failure.
        std::fs::write(&path, "not = [valid").unwrap();
        assert!(read_at(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The wiring a running app reads: `save` → [`install`] → the hot
    /// paths. No disk, no environment.
    #[test]
    fn install_applies_to_the_live_copy() {
        let settings = AppSettings {
            hw_encode: true,
            show_share_preview: false,
            share_height: 1080,
            share_fps: 60,
            echo_cancel: false,
            echo_level: 3,
            noise_level: 1,
            input_device: String::new(),
            output_device: String::new(),
            mic_autogain: true,
            mic_autogain_target_db: -22,
            poke_notifications: true,
            chat_notifications: false,
            auto_download_max_mb: 10,
            auto_download_dir: "/tmp/parley-attachments-live".to_string(),
            system_tray: true,
            shortcut_toggle_mute: "ctrl+shift+m".to_string(),
            shortcut_toggle_deafen: "ctrl+shift+d".to_string(),
            shortcut_toggle_afk: "ctrl+shift+a".to_string(),
            shortcut_close_stream: "ctrl+shift+s".to_string(),
        };
        install(settings.clone());
        assert_eq!(load(), settings);
        assert!(should_auto_download(1024));
        assert_eq!(
            attachment_download_dir(),
            PathBuf::from("/tmp/parley-attachments-live")
        );
        #[cfg(feature = "screen-capture")]
        assert!(!show_share_preview());
        #[cfg(feature = "audio-device")]
        assert!(!echo_cancel());
        #[cfg(feature = "audio-device")]
        assert_eq!(echo_level(), 3);
        #[cfg(feature = "audio-device")]
        assert_eq!(noise_level(), 1);
        #[cfg(feature = "audio-device")]
        {
            let audio = audio_prefs();
            assert_eq!(audio.input_device, None);
            assert_eq!(audio.output_device, None);
            assert!(audio.mic_autogain);
            assert_eq!(audio.mic_autogain_target_db, -22);
        }
        // `install` is the only writer of the process-global preference,
        // so this is what the next share depends on.
        #[cfg(feature = "video")]
        assert!(
            parley_core::video::hw_encode_enabled(),
            "saving hardware encode must apply it"
        );
        // Leave the process on the defaults, so this test cannot colour a
        // later one that reads the live copy.
        install(AppSettings::default());
    }
}
