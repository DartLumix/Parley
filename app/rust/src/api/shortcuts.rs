//! System-wide keyboard shortcuts.
//!
//! On Linux the shortcuts go through the XDG GlobalShortcuts portal
//! (`org.freedesktop.portal.GlobalShortcuts`), which is the only portable
//! way to grab keys system-wide on Wayland and works on X11 portal hosts
//! too. The Dart side owns the combo strings and the overlap checks; this
//! module only translates them to portal triggers and forwards activations
//! back over an FRB event stream. Windows registers its hotkeys in the
//! native runner. Mobile has no shortcut support.

use crate::frb_generated::StreamSink;

/// One desired shortcut binding from the settings page.
#[derive(Debug, Clone)]
pub struct ShortcutBinding {
    /// Stable action id: `toggle_mute`, `toggle_deafen`, `toggle_afk`,
    /// `close_stream`.
    pub id: String,
    /// User-visible name shown by the desktop's shortcut dialog.
    pub label: String,
    /// Canonical combo from Dart, e.g. `ctrl+alt+m`; empty = unbound.
    pub trigger: String,
}

#[cfg(target_os = "linux")]
mod imp {
    use std::sync::{LazyLock, Mutex};

    use crate::frb_generated::StreamSink;
    use ashpd::desktop::global_shortcuts::{BindShortcutsOptions, GlobalShortcuts, NewShortcut};
    use ashpd::desktop::{CreateSessionOptions, Session};
    use ashpd::AppID;
    use futures_util::StreamExt;

    use super::ShortcutBinding;
    use crate::api::session::rt;

    /// The GTK application id (`app/linux/CMakeLists.txt`). The portal matches
    /// it to the `<id>.desktop` entry that `packaging/install.sh` installs.
    const PORTAL_APP_ID: &str = "io.github.dartlumix.Parley";

    static SINKS: LazyLock<Mutex<Vec<StreamSink<String>>>> =
        LazyLock::new(|| Mutex::new(Vec::new()));

    struct Active {
        session: Session<GlobalShortcuts>,
        task: tokio::task::JoinHandle<()>,
    }

    static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);
    static REGISTER_GUARD: Mutex<()> = Mutex::new(());

    /// Translate our canonical combo (`ctrl+alt+m`, `super+shift+f5`)
    /// into the XDG shortcuts trigger syntax (`CTRL+ALT+m`).
    fn portal_trigger(combo: &str) -> Option<String> {
        let mut parts: Vec<&str> = combo.split('+').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            return None;
        }
        let key = parts.pop()?;
        let key = match key {
            "space" => "space".to_string(),
            "enter" => "Return".to_string(),
            "tab" => "Tab".to_string(),
            "escape" => "Escape".to_string(),
            "backspace" => "BackSpace".to_string(),
            "delete" => "Delete".to_string(),
            "insert" => "Insert".to_string(),
            "home" => "Home".to_string(),
            "end" => "End".to_string(),
            "pageup" => "Prior".to_string(),
            "pagedown" => "Next".to_string(),
            "up" => "Up".to_string(),
            "down" => "Down".to_string(),
            "left" => "Left".to_string(),
            "right" => "Right".to_string(),
            "printscreen" => "Print".to_string(),
            "pause" => "Pause".to_string(),
            other if other.starts_with('f') => {
                let rest = &other[1..];
                if rest.is_empty() || !rest.chars().all(|c| c.is_ascii_digit()) {
                    return None;
                }
                format!("F{rest}")
            }
            other if other.len() == 1 => other.to_string(),
            _ => return None,
        };
        let mut tokens: Vec<String> = Vec::new();
        for m in parts {
            match m {
                "ctrl" => tokens.push("CTRL".to_string()),
                "alt" => tokens.push("ALT".to_string()),
                "shift" => tokens.push("SHIFT".to_string()),
                "super" => tokens.push("LOGO".to_string()),
                _ => return None,
            }
        }
        tokens.push(key);
        Some(tokens.join("+"))
    }

    pub(super) fn register(bindings: Vec<ShortcutBinding>) -> Result<(), String> {
        // Serialize re-registrations; two overlapping calls must not leave
        // the earlier portal session alive with stale grabs.
        let _guard = REGISTER_GUARD.lock().unwrap();
        // Tear down the previous portal session first: old shortcuts must
        // not stay grabbed after the user changes or clears them.
        let previous = ACTIVE.lock().unwrap().take();
        if let Some(prev) = previous {
            prev.task.abort();
            let _ = rt().block_on(prev.session.close());
        }

        let shortcuts: Vec<NewShortcut> = bindings
            .iter()
            .filter_map(|b| {
                let trigger = portal_trigger(b.trigger.trim())?;
                Some(
                    NewShortcut::new(b.id.clone(), b.label.clone())
                        .preferred_trigger(trigger.as_str()),
                )
            })
            .collect();
        if shortcuts.is_empty() {
            return Ok(());
        }

        let (proxy, session, stream) = rt().block_on(async {
            // GlobalShortcuts refuses a host app without an app id
            // (xdg-desktop-portal 1.20+: "An app id is required"). The portal
            // takes the id only from the D-Bus connection that asks for the
            // session, and only before that connection made a portal call.
            // Other portal use in this process (screen capture) shares
            // ashpd's default connection, so give shortcuts their own
            // connection and register the id on it first.
            let connection = ashpd::zbus::Connection::session()
                .await
                .map_err(|e| format!("shortcuts: session bus connection failed: {e}"))?;
            match AppID::try_from(PORTAL_APP_ID) {
                Ok(app_id) => {
                    if let Err(e) =
                        ashpd::register_host_app_with_connection(connection.clone(), app_id).await
                    {
                        // Portals older than the host registry do not need it.
                        eprintln!("shortcuts: host app id registration failed: {e}");
                    }
                }
                Err(e) => {
                    eprintln!("shortcuts: invalid portal app id {PORTAL_APP_ID:?}: {e}");
                }
            }
            let proxy = GlobalShortcuts::with_connection(connection)
                .await
                .map_err(|e| format!("global shortcuts portal unavailable: {e}"))?;
            let session = proxy
                .create_session(CreateSessionOptions::default())
                .await
                .map_err(|e| format!("could not create shortcut session: {e}"))?;
            let request = match proxy
                .bind_shortcuts(&session, &shortcuts, None, BindShortcutsOptions::default())
                .await
            {
                Ok(request) => request,
                Err(e) => {
                    let _ = session.close().await;
                    return Err(format!("could not bind shortcuts: {e}"));
                }
            };
            if let Err(e) = request.response() {
                let _ = session.close().await;
                return Err(format!("shortcut binding cancelled or refused: {e}"));
            }
            let stream = match proxy.receive_activated().await {
                Ok(stream) => stream,
                Err(e) => {
                    let _ = session.close().await;
                    return Err(format!("could not listen for shortcuts: {e}"));
                }
            };
            Ok::<_, String>((proxy, session, stream))
        })?;

        let task = rt().spawn(async move {
            // Keep the portal proxy (and its D-Bus connection) alive for as
            // long as the activation stream is read.
            let _proxy = proxy;
            futures_util::pin_mut!(stream);
            while let Some(activated) = stream.next().await {
                let id = activated.shortcut_id().to_string();
                let sinks = SINKS.lock().unwrap();
                for sink in sinks.iter() {
                    let _ = sink.add(id.clone());
                }
            }
        });
        ACTIVE.lock().unwrap().replace(Active { session, task });
        crate::logging::write("INFO", "shortcuts: global shortcuts registered");
        Ok(())
    }

    pub(super) fn add_sink(sink: StreamSink<String>) -> Result<(), String> {
        SINKS.lock().unwrap().push(sink);
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::portal_trigger;

        #[test]
        fn translates_canonical_combos_for_the_portal() {
            assert_eq!(portal_trigger("ctrl+alt+m").as_deref(), Some("CTRL+ALT+m"));
            assert_eq!(
                portal_trigger("super+shift+f5").as_deref(),
                Some("LOGO+SHIFT+F5")
            );
            assert_eq!(
                portal_trigger("ctrl+alt+pageup").as_deref(),
                Some("CTRL+ALT+Prior")
            );
            assert_eq!(portal_trigger("ctrl+space").as_deref(), Some("CTRL+space"));
            assert_eq!(portal_trigger("m").as_deref(), Some("m"));
            assert_eq!(portal_trigger("ctrl+bogus"), None);
            assert_eq!(portal_trigger(""), None);
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use crate::frb_generated::StreamSink;

    use super::ShortcutBinding;

    pub fn register(_bindings: Vec<ShortcutBinding>) -> Result<(), String> {
        Err("global shortcuts are not supported on this platform".to_string())
    }

    pub(super) fn add_sink(_sink: StreamSink<String>) -> Result<(), String> {
        Ok(())
    }
}

/// Replace the active global shortcut set. Empty triggers are left
/// unbound; with no bindings the portal session is closed.
pub fn register_global_shortcuts(bindings: Vec<ShortcutBinding>) -> Result<(), String> {
    imp::register(bindings)
}

/// Activation stream: each item is the action id of a pressed shortcut.
pub fn global_shortcut_events(sink: StreamSink<String>) -> Result<(), String> {
    imp::add_sink(sink)
}
