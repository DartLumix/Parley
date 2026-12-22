//! System notifications: chat messages, pokes and the new-audio-stream offer.
//!
//! The in-app snackbar is enough while the window is in front; a new chat
//! message or a poke is exactly the thing that should find you in another
//! window, though. When Settings → Notifications keeps them on, the banner
//! goes to the system's notification service through the small native
//! channel below (GNotification on Linux, a notification-area balloon on
//! Windows, a notification on Android), which is what puts Parley's name and
//! icon on it and lets the system keep it in the notification centre.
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
import 'platform/android_platform.dart';

/// The platform channel served by `linux/runner/my_application.cc`,
/// `windows/runner/flutter_window.cpp` and Android's `MainActivity`.
const MethodChannel notificationsChannel = MethodChannel(
  'parley/notifications',
);

/// Platforms whose notification backend can show the chat/poke switches.
bool get systemNotificationsSupported =>
    Platform.isLinux || Platform.isWindows || Platform.isAndroid;

/// Notification banners with actions: share-audio offers stay desktop-only.
bool get _desktopBannerSupported => Platform.isLinux || Platform.isWindows;

/// Ask Android for the runtime notification permission (always granted on
/// older releases and on desktops). Call it when turning a notification
/// switch on or when a channel is joined so the first banner can show.
Future<bool> requestSystemNotificationPermission() async {
  if (!Platform.isAndroid) return true;
  try {
    return await AndroidPlatform.requestPermissions(const [
      'android.permission.POST_NOTIFICATIONS',
    ]);
  } catch (e) {
    AppLog.write('dart', 'notifications: permission request failed: $e');
    return false;
  }
}

/// A chat message's notification headline: the sender, or a neutral title
/// when the server did not send a name yet.
String chatNotificationTitle(String from) {
  final name = from.trim();
  return name.isEmpty ? 'New chat message' : name;
}

/// One-line chat preview for the notification body: whitespace collapsed,
/// attachment-only messages named, long text shortened, channel prefixed.
String chatNotificationBody({
  required String text,
  String? attachmentName,
  String? channel,
}) {
  const maxChars = 180;
  var preview = text.replaceAll(RegExp(r'\s+'), ' ').trim();
  if (preview.isEmpty) {
    final file = (attachmentName ?? '').trim();
    preview = file.isEmpty ? 'New message' : 'Sent a file: $file';
  }
  if (preview.length > maxChars) {
    preview = '${preview.substring(0, maxChars - 1).trimRight()}…';
  }
  final place = (channel ?? '').trim();
  return place.isEmpty ? preview : '$place: $preview';
}

/// Raise the system notification for one incoming chat message. Silently
/// does nothing on a platform (or in a test) without the native channel.
Future<void> showChatNotification({
  required String from,
  String? channel,
  required String text,
  String? attachmentName,
}) async {
  if (!systemNotificationsSupported) return;
  try {
    await notificationsChannel.invokeMethod<bool>('chat', {
      'title': chatNotificationTitle(from),
      'body': chatNotificationBody(
        text: text,
        attachmentName: attachmentName,
        channel: channel,
      ),
    });
  } on MissingPluginException {
    // Tests and runner builds without the channel: the in-app chat is enough.
  } catch (e) {
    AppLog.write('dart', 'notifications: chat failed: $e');
  }
}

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
  if (!_desktopBannerSupported) return false;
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
