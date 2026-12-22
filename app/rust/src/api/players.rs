//! The pre-share audio picker's data source: which applications are
//! playing right now, so a share can carry exactly those and never this
//! app's own voice.
//!
//! Plain types only — nothing here may need a Dart wrapper (the bridge
//! rule in voice.rs).

/// One selectable application, as the share dialog shows it.
#[derive(Debug, Clone)]
pub struct ShareAudioPlayer {
    /// Current platform capture target (display/telemetry only — the
    /// share never stores it). Linux: the PipeWire global id of one of
    /// the app's playback nodes. Windows: the process id of the audio
    /// session's owner.
    pub id: u32,
    /// Stable application key: the value the dialog selects and sends
    /// back to `start_screen_share` / `update_screen_share` unchanged.
    /// Linux: `pid:<pid>:<app>` when the process id is known, else
    /// `app:<app>`. Windows: `pid:<pid>`. It survives the app closing
    /// and recreating its playback node, which is what lets a running
    /// share follow the app without falling back to the whole output.
    pub key: String,
    /// Application name (the picker's first line).
    pub app: String,
    /// Stream description when the app sets one (second line). Shared
    /// applications show how many playback streams they have.
    pub description: String,
}

/// Snapshot of the applications playing right now.
///
/// Empty — never an error — when this build has no screen-capture
/// feature or the platform audio graph cannot be reached: the dialog
/// then offers no per-app audio instead of failing the share. The list
/// is a point-in-time snapshot (the dialogs and the post-share watcher
/// poll it again). Parley's own playback is never listed: capturing it
/// is the echo this feature exists to avoid.
#[cfg(feature = "screen-capture")]
pub fn list_share_audio_players() -> Vec<ShareAudioPlayer> {
    match parley_client::screen::list_audio_players() {
        Ok(players) => players
            .into_iter()
            .map(|p| ShareAudioPlayer {
                id: p.id,
                key: p.key,
                app: p.app,
                description: p.description,
            })
            .collect(),
        Err(e) => {
            eprintln!("share-audio: player list failed: {e}");
            Vec::new()
        }
    }
}

#[cfg(not(feature = "screen-capture"))]
pub fn list_share_audio_players() -> Vec<ShareAudioPlayer> {
    Vec::new()
}
