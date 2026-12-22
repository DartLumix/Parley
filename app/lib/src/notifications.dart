//! Desktop notifications: pokes and the new-audio-stream offer.
//!
//! The in-app snackbar is enough while the window is in front; a poke is
//! exactly the thing that should find you in another window, though. When
//! Settings → Notifications › Poke notifications is on, the same poke also
//! goes to the desktop's notification service through the small native
//! channel below (GNotification on Linux, a notification-area balloon on
//! Windows), which is what puts Parley's name and icon on it and lets the
//! desktop keep it in the notification centre.
//!
//! The same channel carries the "a new app started playing — include it in
//! your stream?" offer. Linux banners get a real "Include" action button;
//! Windows balloons have no buttons, so clicking the balloon is the
//! include action. Either way the click comes back as an `action` method
//! call on this channel when the runner has an action to report.
//!
//! The channel is deliberately fire-and-forget: a desktop without a
//! notification daemon, a test binary or the phone build simply has no
//! handler, and a failed banner must never affect the session or the cue.

import 'dart:io';

import 'package:flutter/services.dart';

import 'app_log.dart';

/// The platform channel served by `linux/runner/my_application.cc` and
/// `windows/runner/flutter_window.cpp`.
const MethodChannel notificationsChannel = MethodChannel(
  'parley/notifications',
);

/// Desktops with a notification backend in this build. Android keeps the
/// in-app notice only, so the switch is not offered there.
bool get systemNotificationsSupported => Platform.isLinux || Platform.isWindows;

/// The system notification's headline: the poke itself.
String pokeNotificationTitle(String from) => '$from poked you';

/// The line under it: where the poke came from, and what a click does.
/// Desktop banners give this one line, so it stays short.
String pokeNotificationBody({String? channel}) {
  final place = (channel == null || channel.isEmpty) ? null : channel;
  return place == null
      ? 'Open Parley to poke back'
      : 'In “$place” · Open Parley to poke back';
}

/// Raise the desktop notification for a poke. Silently does nothing on a
/// platform (or in a test) without the native channel.
Future<void> showPokeNotification({
  required String from,
  String? channel,
}) async {
  if (!systemNotificationsSupported) return;
  try {
    await notificationsChannel.invokeMethod<bool>('notify', {
      'title': pokeNotificationTitle(from),
      'body': pokeNotificationBody(channel: channel),
    });
  } on MissingPluginException {
    // Tests and runner builds without the channel: the snackbar is enough.
  } catch (e) {
    AppLog.write('dart', 'notifications: poke failed: $e');
  }
}

/// The new-audio-stream offer's headline.
String shareAudioOfferTitle(String app) => 'Include $app audio in your stream?';

/// The line under it: which stream appeared and what the action does.
/// Desktop banners give this one line, so it stays short.
String shareAudioOfferBody(String app, [String? description]) {
  final detail = (description ?? '').trim();
  if (detail.isEmpty || detail.toLowerCase() == app.toLowerCase()) {
    return '$app started playing. Include it in the current stream?';
  }
  return '$app ($detail) started playing. Include it in the current stream?';
}

/// Raise the desktop offer for a newly spawned audio stream. The native
/// side attaches the "Include" action (a button on Linux, the balloon
/// click on Windows). Returns false when no desktop banner was shown so
/// the caller can fall back to an in-app SnackBar.
Future<bool> showShareAudioOfferNotification({
  required String key,
  required String app,
  String? description,
}) async {
  if (!systemNotificationsSupported) return false;
  try {
    final shown = await notificationsChannel.invokeMethod<bool>('shareAudio', {
      'title': shareAudioOfferTitle(app),
      'body': shareAudioOfferBody(app, description),
      'key': key,
      'app': app,
    });
    return shown ?? true;
  } on MissingPluginException {
    return false;
  } catch (e) {
    AppLog.write('dart', 'notifications: share audio failed: $e');
    return false;
  }
}
