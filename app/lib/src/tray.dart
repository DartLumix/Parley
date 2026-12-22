//! Opt-in desktop tray quick-control dashboard.
//!
//! The native tray (Linux runner GTK/AppIndicator, Windows runner Win32)
//! draws a menu from the state pushed over `parley/tray` and sends the
//! chosen action back on the same channel. Everything in the menu maps
//! to an existing action in HomePage: mute/deafen/AFK, sharing, channel
//! switching and leaving, and poking online users. Desktop only; the
//! opt-in switch lives in Settings → System tray.

import 'dart:io' show Platform;

import 'package:flutter/services.dart';

import 'app_log.dart';

const MethodChannel trayChannel = MethodChannel('parley/tray');

/// Platforms with a tray dashboard (Linux GTK and Windows Win32 runners).
bool get traySupported => Platform.isLinux || Platform.isWindows;

/// Push the current dashboard menu state. Fire-and-forget: a test or a
/// runner without the channel simply ignores it.
Future<void> setTrayState(Map<String, Object?> state) async {
  if (!traySupported) return;
  try {
    await trayChannel.invokeMethod<void>('update', state);
  } on MissingPluginException {
    // No native tray in tests or unsupported runners.
  } catch (e) {
    AppLog.write('dart', 'tray: update failed: $e');
  }
}
