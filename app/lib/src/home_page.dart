import 'dart:async';
import 'dart:io' show File, Platform;
import 'dart:math' as math;
import 'dart:typed_data';

import 'package:file_selector/file_selector.dart';
import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';

import 'rust/api/blob.dart' as blob_api;
import 'rust/api/login.dart' as login_api;
import 'rust/api/players.dart';
import 'rust/api/session.dart';
import 'rust/api/settings.dart' as settings_api;
import 'rust/api/shortcuts.dart' as shortcuts_api;
import 'rust/api/soundboard.dart' as soundboard_api;
import 'rust/api/video.dart' as video_api;
import 'notifications.dart';
import 'platform/android_platform.dart';
import 'platform/external_open.dart';
import 'shortcuts.dart';
import 'theme.dart';
import 'tray.dart';
import 'update/notes.dart' as notes;
import 'widgets/attachment_viewer.dart';
import 'widgets/fullscreen_share.dart';
import 'widgets/login_view.dart';
import 'widgets/manage_page.dart';
import 'widgets/pill.dart';
import 'widgets/profile_page.dart';
import 'widgets/screens_panel.dart';
import 'widgets/share_dialog.dart';
import 'widgets/settings_page.dart';
import 'window.dart';

/// Whether a `voice_state` event is a real membership CHANGE in the
/// channel this client is in — the only thing the join/leave cue is for.
///
/// The event carries three different kinds of news: somebody joining a
/// channel, somebody leaving one, and somebody's mute flag flipping
/// (the server broadcasts `SetMute` as a `VoiceState` with `joined: true`
/// and the member's current channel). A poll or a re-announce repeats a
/// membership that never moved. So the cue is driven by the transition,
/// not by the event: the same channel in and out means nothing happened,
/// and muting must be silent.
bool isVoiceMembershipCue({
  required int userId,
  required int? me,
  required BigInt? myChannel,
  required BigInt? channelBefore,
  required bool joined,
  required BigInt eventChannel,
}) {
  if (me == null || myChannel == null || userId == me) return false;
  final wasMine = channelBefore == myChannel;
  final isMine = joined && eventChannel == myChannel;
  return isMine != wasMine;
}

/// The chat row's stamp: local date and time, `dd/mm HH:MM`. The year is
/// added only for a message from another year, so today's chat stays
/// compact while an old pinned message is still unambiguous.
String chatStamp(DateTime when, {DateTime? now}) {
  final local = when.toLocal();
  final today = (now ?? DateTime.now()).toLocal();
  final day = local.day.toString().padLeft(2, '0');
  final month = local.month.toString().padLeft(2, '0');
  final hour = local.hour.toString().padLeft(2, '0');
  final minute = local.minute.toString().padLeft(2, '0');
  final date = '$day/$month';
  return local.year == today.year
      ? '$date $hour:$minute'
      : '${local.year}-$date $hour:$minute';
}

/// Human file size for a chat attachment card: B / KB / MB / GB with
/// one decimal only where it adds information.
String fileSizeLabel(int bytes) {
  if (bytes < 1024) return '$bytes B';
  final kb = bytes / 1024;
  if (kb < 1024) {
    return kb < 10 ? '${kb.toStringAsFixed(1)} KB' : '${kb.round()} KB';
  }
  final mb = kb / 1024;
  if (mb < 1024) {
    return mb < 10 ? '${mb.toStringAsFixed(1)} MB' : '${mb.round()} MB';
  }
  final gb = mb / 1024;
  return gb < 10 ? '${gb.toStringAsFixed(1)} GB' : '${gb.round()} GB';
}

/// Whether an attachment is strictly under the saved auto-download limit.
/// Zero turns auto-download off; an empty file is never fetched.
bool attachmentUnderAutoDownloadLimit(int maxMb, BigInt size) {
  if (maxMb <= 0 || size <= BigInt.zero) return false;
  return size < BigInt.from(maxMb) * BigInt.from(1024 * 1024);
}

/// The clamp bounds for the left column (channels + rosters).
///
/// The column is measured to fit its longest name, but a name fits in a
/// couple of hundred pixels and the roster reads like a squeezed strip
/// at that width — so the floor sits near twice the old 220 px default.
/// The ceiling keeps a long handle from eating the screens area, and
/// both stay ordered even on the first frame, when the window can still
/// be a few pixels wide (`clamp` throws on an inverted range).
(double, double) channelPanelBounds(double available) {
  final upper = math.max(160.0, math.min(560.0, available * 0.46));
  // The floor follows the window down: a 900 px window gives the column
  // a third of itself, not half, so the screens area never becomes the
  // sliver on the small windows where it matters most.
  final lower = math.min(
    math.max(160.0, available * 0.38),
    math.min(420.0, upper),
  );
  return (lower, upper);
}

/// The whole client: login, channels, chat, voice membership, share
/// watching and the fullscreen viewer. One stateful page on purpose —
/// a share ending, a disconnect and a fullscreen exit all have to be
/// handled by the same state that holds the session.
class HomePage extends StatefulWidget {
  const HomePage({super.key});

  @override
  State<HomePage> createState() => _HomePageState();
}

class _HomePageState extends State<HomePage> {
  final _server = TextEditingController(text: '127.0.0.1:4443');
  final _user = TextEditingController();
  final _password = TextEditingController();
  final _chatInput = TextEditingController();
  final _chatScroll = ScrollController();

  String _status = 'disconnected';
  SessionInfo? _session;
  bool _connecting = false;
  StreamSubscription<SessionEvent>? _events;

  /// The remembered session (Rust: ~/.config/parley/session.toml). The
  /// token is the credential — the password is never written down. Set at
  /// startup, refreshed on every successful login, cleared only by the
  /// Disconnect button.
  login_api.SavedLogin? _saved;

  /// The credential this attempt is using. The trust prompt's retry must
  /// repeat the SAME one: after a token login the password field is empty,
  /// so retrying with a password would fail for the wrong reason.
  String? _connectToken;

  /// Per-user output volume and the extra trim on their screen-share
  /// audio (both 1.0 = untouched). Session-scoped, like the mixer.
  final Map<int, double> _volume = {};
  final Map<int, double> _shareVolume = {};

  /// Scroll-to-volume accumulator per user, in logical pixels. A mouse
  /// wheel is one big scroll event per notch; a touchpad is a stream of
  /// tiny ones, so both feed the same counter and one deliberate swipe
  /// equals a handful of 5% steps rather than a jump on the first pixel.
  final Map<int, double> _volumeScroll = {};
  static const double _volumeScrollStep = 40;

  /// Speaking indicator: decayed peaks polled from the Rust mixer while
  /// in voice, keyed by user id. Missing = silent.
  final Map<int, double> _levels = {};
  double _selfLevel = 0;
  Timer? _meter;

  /// Users whose microphone the server says is muted (SetMute), from the
  /// snapshot and every broadcast since.
  final Set<int> _mutedUsers = {};

  /// Avatars by user id, and the server revision each cached copy
  /// belongs to. Presence carries only the revision; the bytes are
  /// requested once and kept for the session.
  final Map<int, Uint8List> _avatars = {};
  final Map<int, int> _avatarVersions = {};

  /// The profile save in flight, completed by the server's
  /// `profile_result` event so the page shows the real answer.
  Completer<String?>? _profileSave;

  /// Away texts by user id (SetStatus), same sources. Absence means
  /// "no status" — the empty string never enters the map.
  final Map<int, String> _statuses = {};

  /// Headphone mute: our mic AND everything we play are off. The
  /// playback half lives in the Rust mixer; this mirrors it for the
  /// button (and is cleared when the session ends).
  bool _outputMuted = false;

  /// My own away text while AFK, null when not away. Entered from the
  /// muted state; leaving AFK unmutes and clears this.
  String? _afkStatus;

  // Session state assembled from events:
  final List<ChannelInfo> _channels = [];
  final List<PresenceEntry> _presence = [];
  final Map<int, String> _usernames = {}; // user_id → username
  final List<ChatEntry> _chat = [];
  // Local copies of chat attachments by server file id: filled by the
  // auto-download threshold on arrival and by a press to view. A file in
  // `_attachmentRequests` is being fetched (the chip shows a spinner).
  final Map<BigInt, String> _attachmentPaths = {};
  final Map<BigInt, Future<String?>> _attachmentRequests = {};
  final Set<BigInt> _attachmentOpening = {};
  BigInt? _joinedChannelId;
  // Voice membership (who is in which channel): the snapshot at connect
  // plus every join/leave broadcast since.
  final Map<int, BigInt> _voiceChannel = {}; // user_id → channel_id

  /// media id → account id for a received share. Video datagrams carry
  /// only the per-device media id; the server announces the owner on the
  /// first frame (and on a late channel join), so a card can show a real
  /// name and be pruned against the account roster.
  final Map<int, int> _shareAccount = {};
  // 7e: join = listen + transmit (TeamSpeak shape) — the Rust side
  // opens/closes the devices on the own join/leave events. The UI only
  // reflects membership; there is no listen toggle.
  bool _voiceUp = false;
  // 7f: active remote shares — user_id → (texture_id, w, h, fps).
  // Driven by the video_started / video_stats / video_stopped events;
  // textures are owned by the Rust bridge (one per sender, stable
  // across stop/re-share).
  final Map<int, (int, int, int, int)> _videos = {};
  // Shares the screens area has OPEN, in the order they were opened.
  // Several may be open: the big area splits between them and the rest
  // wait in a strip. Every open share is audible (their system audio is
  // a separate mixer stream), so closing one mutes only that one.
  final List<int> _watched = [];
  // Fullscreen viewer (a whole-page mode, not a route: a share ending
  // has to close it from the same state that receives the event). The
  // GTK window goes genuinely fullscreen alongside it.
  int? _fullscreen;
  // 7g: our own share state (start/stop button).
  bool _sharing = false;
  // What the running share is showing, so the status line and the end
  // handler do not have to guess from the stream.
  bool _shareIsCamera = false;
  // Live settings of the running share, shown and edited by the manage
  // dialog. Every change goes through `updateScreenShare`; the broadcast
  // and capture session are never restarted.
  int _shareHeight = 0;
  int _shareFps = 0;
  bool _shareCameraOverlay = false;
  bool _shareAudioOn = false;
  Set<String> _shareAudioKeys = {};
  // Published to an open manage dialog so an include action taken from a
  // notification is reflected in its switches and checkboxes, and a
  // later dialog edit builds on the same selection.
  final ValueNotifier<ShareAudioState> _shareAudioState = ValueNotifier((
    audio: false,
    keys: {},
  ));
  void _publishShareAudioState() {
    _shareAudioState.value = (audio: _shareAudioOn, keys: {..._shareAudioKeys});
  }

  // Every app key seen when the share started (or since): only a key
  // outside this set is a newly spawned stream worth offering to include.
  // `_shareAudioOffered` limits each such offer to one notification.
  final Set<String> _shareAudioKnown = {};
  final Set<String> _shareAudioOffered = {};
  Timer? _shareAudioWatch;
  DateTime? _shareAudioWatchUntil;
  bool _shareAudioPolling = false;
  bool _manageShareOpen = false;
  Future<void> _shareUpdateQueue = Future<void>.value();
  Timer? _trayTimer;
  StreamSubscription<String>? _shortcutEvents;
  String? _appliedShortcuts;
  bool _hwEncodeSupported = false;
  bool _cameraShareSupported = false;
  // False in builds without the capture backend: viewing shares still
  // works, starting one cannot, so the button is absent rather than
  // failing with "screen-capture feature off".
  bool _screenShareSupported = false;
  // Persisted preferences (Rust: ~/.config/parley/settings.toml). The
  // share dialog's defaults and the preview switch read from here; the
  // hardware-encode toggle moved to the settings page.
  settings_api.AppSettings _settings = const settings_api.AppSettings(
    hwEncode: false,
    showSharePreview: true,
    shareHeight: 0,
    shareFps: 0,
    echoCancel: true,
    echoLevel: 2,
    noiseLevel: 2,
    inputDevice: '',
    outputDevice: '',
    micAutogain: false,
    micAutogainTargetDb: -18,
    pokeNotifications: false,
    chatNotifications: true,
    autoDownloadMaxMb: 0,
    autoDownloadDir: '',
    systemTray: false,
    shortcutToggleMute: '',
    shortcutToggleDeafen: '',
    shortcutToggleAfk: '',
    shortcutCloseStream: '',
  );
  // The sharer's own preview texture (Rust creates it once per process).
  video_api.SharePreview? _preview;
  String? _previewError;
  // The running share's real shape (capture pixels + paced rate), read
  // from the capture thread at 1 Hz while sharing. Only used for the
  // card's "1920×1080 · 30 fps" line.
  video_api.ShareStats? _shareStats;
  // Mic mute (the button next to Share): while set, the Rust capture
  // callback sends nothing at all. Session-scoped; a new login starts
  // unmuted.
  bool _micMuted = false;

  // Phone-only layout state. The chat is a heading by default so the
  // channel list gets the height; tapping the heading opens it in place.
  bool _mobileChatExpanded = false;

  // Phone-only: identity + fingerprint are hidden by default. A long
  // pull down at the top reveals them, a long push up hides them again
  // (the pull-to-refresh gesture, repurposed without a refresh action).
  bool _mobileDetailsVisible = false;
  double _mobileDetailsPull = 0;

  late final Timer _liveness;

  @override
  void initState() {
    super.initState();
    // The desktop can take the window out of fullscreen itself (its own
    // shortcut, its own "how to exit" hint). The viewer page follows, so
    // the UI is never a fullscreen view inside a windowed window.
    windowChannel.setMethodCallHandler((call) async {
      if (call.method == 'fullscreenChanged' && call.arguments == false) {
        if (_fullscreen != null) _exitFullscreen();
      }
      return null;
    });
    // A desktop notification's action (the "Include" button on Linux, a
    // click on the Windows balloon) arrives here as an `action` call. A
    // share-audio offer includes that stream in the running share.
    notificationsChannel.setMethodCallHandler((call) async {
      if (call.method == 'action') {
        final args = call.arguments;
        if (args is Map && args['action'] == 'includeShareAudio') {
          final key = args['key'];
          if (key is String && key.isNotEmpty) {
            await _includeShareAudioKey(key);
          }
        }
      }
      return null;
    });
    if (traySupported) {
      trayChannel.setMethodCallHandler((call) async {
        if (call.method == 'action') {
          await _handleTrayAction(call.arguments);
        }
        return null;
      });
    }
    if (shortcutsSupported) {
      shortcutsChannel.setMethodCallHandler((call) async {
        if (call.method == 'trigger' && call.arguments is String) {
          await _handleShortcut(call.arguments as String);
        }
        return null;
      });
      if (Platform.isLinux) {
        _shortcutEvents = shortcuts_api
            .globalShortcutEvents()
            .listen(
              (id) => unawaited(_handleShortcut(id)),
              onError: (Object e) {
                debugPrint('shortcuts: event stream error: $e');
              },
            );
      }
    }
    _liveness = Timer.periodic(
      const Duration(seconds: 1),
      (_) => _checkAlive(),
    );
    // ~10 Hz is what a speaking glow needs; the Rust side just reads the
    // peaks its audio callback already computed.
    _meter = Timer.periodic(
      const Duration(milliseconds: 100),
      (_) => _pollLevels(),
    );
    // Coming back up is the normal case: closing the window is not signing
    // out, so the last server is re-entered without typing anything.
    _restoreLogin();
    // Persisted preferences. Best-effort: a featureless build reports no
    // hardware encoder, and the preview is simply unavailable.
    _loadSettings();
    // What changed in this version, once per version: the marker file is what
    // tells an ordinary launch from the first one after an update. Released
    // builds only — a source build has nothing to announce.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) notes.maybeShowPatchNotes(context);
    });
  }

  /// Re-enter the last session. The token comes from the Rust side, so no
  /// password is needed and none is stored; a refused token drops the saved
  /// login and leaves the ordinary form in place.
  Future<void> _restoreLogin() async {
    login_api.SavedLogin? saved;
    try {
      saved = await login_api.load();
    } catch (e) {
      debugPrint('login: restore failed: $e');
      return;
    }
    if (saved == null || !mounted) return;
    final remembered = saved;
    _server.text = remembered.server;
    _user.text = remembered.user;
    setState(() {
      _saved = remembered;
      _status = 'reconnecting to ${remembered.server}\u2026';
    });
    await _connect(token: remembered.token);
  }

  @override
  void dispose() {
    // Deliberately NO disconnect here: closing the window leaves the
    // account signed in (the token stays valid), which is what makes the
    // next launch reconnect on its own. The QUIC connection dies with the
    // process either way; only the Disconnect button forgets the login.
    windowChannel.setMethodCallHandler(null);
    notificationsChannel.setMethodCallHandler(null);
    _trayTimer?.cancel();
    _trayTimer = null;
    if (traySupported) trayChannel.setMethodCallHandler(null);
    if (shortcutsSupported) shortcutsChannel.setMethodCallHandler(null);
    _shortcutEvents?.cancel();
    _shortcutEvents = null;
    _clearShareSettings(publish: false);
    _shareAudioState.dispose();
    _liveness.cancel();
    _meter?.cancel();
    _events?.cancel();
    _server.dispose();
    _user.dispose();
    _password.dispose();
    _chatInput.dispose();
    _chatScroll.dispose();
    super.dispose();
  }

  // Belt-and-suspenders with the session_closed event: whichever
  // notices first (event: ~reader death; poll: 1 Hz heartbeat of the
  // alive flag) cleans up.
  Future<void> _checkAlive() async {
    if (_session == null || _connecting) return;
    final id = _session!.sessionId;
    final alive = await isConnected(sessionId: id);
    if (_session?.sessionId != id) return;
    if (!alive && mounted) {
      _handleClosed();
      return;
    }
    // Roster heal: presence and voice membership are event-driven, so
    // a session that connects after our snapshot arrives with a name
    // we have never seen. A slow re-poll keeps the channel cards
    // honest without polling on the media path.
    if (++_pollTick % 10 == 0) {
      requestPresence(sessionId: id);
      requestVoiceStates(sessionId: id);
    }
    // The own-share card's size/rate live on the capture thread; a 1 Hz
    // read is enough and costs nothing on the media path.
    if (_sharing) _loadShareStats();
  }

  /// Read the running share's negotiated shape (capture pixels + paced
  /// fps). Best-effort: a build without capture reports null and the
  /// card falls back to "your screen".
  Future<void> _loadShareStats() async {
    try {
      final stats = await video_api.shareStats();
      if (!mounted) return;
      setState(() => _shareStats = stats);
    } catch (e) {
      debugPrint('share stats: $e');
    }
  }

  int _pollTick = 0;

  /// One outstanding meter poll at a time: the timer does not wait, and a
  /// slow FFI round trip must not queue a second.
  bool _polling = false;

  /// Pull the current speaking peaks (and our own mic peak) and decay
  /// them, so a single silent poll fades the glow instead of blinking it
  /// off. Rebuilds only when a level actually moved.
  Future<void> _pollLevels() async {
    if (_polling) return;
    final s = _session;
    if (s == null || !_voiceUp) {
      if (_levels.isNotEmpty || _selfLevel != 0) {
        setState(() {
          _levels.clear();
          _selfLevel = 0;
        });
      }
      return;
    }
    _polling = true;
    final List<VoiceLevel> rows;
    final double self;
    try {
      rows = await voiceLevels(sessionId: s.sessionId);
      self = await micLevel(sessionId: s.sessionId);
    } catch (_) {
      return;
    } finally {
      _polling = false;
    }
    if (!mounted || _session?.sessionId != s.sessionId) return;

    const decay = 0.55;
    const floor = 0.03;
    final peaks = {for (final r in rows) r.userId: r.voice};
    final next = <int, double>{};
    for (final id in {..._levels.keys, ...peaks.keys}) {
      final peak = (peaks[id] ?? 0).clamp(0.0, 1.0).toDouble();
      final faded = (_levels[id] ?? 0) * decay;
      final v = peak > faded ? peak : faded;
      if (v > floor) next[id] = v;
    }
    final selfPeak = self.clamp(0.0, 1.0).toDouble();
    final selfFaded = _selfLevel * decay;
    final selfNext = selfPeak > selfFaded ? selfPeak : selfFaded;

    var changed = next.length != _levels.length;
    if (!changed) {
      for (final e in next.entries) {
        if (((_levels[e.key] ?? 0) - e.value).abs() > 0.04) {
          changed = true;
          break;
        }
      }
    }
    if (!changed && (selfNext - _selfLevel).abs() > 0.04) changed = true;
    if (!changed) return;
    setState(() {
      _levels
        ..clear()
        ..addAll(next);
      _selfLevel = selfNext > floor ? selfNext : 0;
    });
  }

  Future<void> _applyVolume(int userId, double gain) async {
    final sessionId = _session?.sessionId;
    if (sessionId == null) return;
    setState(() => _volume[userId] = gain);
    try {
      await setUserVolume(sessionId: sessionId, userId: userId, gain: gain);
    } catch (e) {
      debugPrint('volume: $e');
    }
  }

  /// One scroll step over a member trims their voice by 5%, the same
  /// step and 0..2 clamp as the dialog slider. `dy` is a pointer's
  /// vertical scroll delta: negative is "up", which turns it louder.
  void _scrollVolume(int userId, double current, double dy) {
    if (dy == 0) return;
    final total = (_volumeScroll[userId] ?? 0) + dy;
    // Truncates toward zero, so reversing direction cancels the leftover
    // travel before it starts moving the other way.
    final notches = total ~/ _volumeScrollStep;
    final left = total - notches * _volumeScrollStep;
    if (left == 0) {
      _volumeScroll.remove(userId);
    } else {
      _volumeScroll[userId] = left;
    }
    if (notches == 0) return;
    // _volume is the freshest level (the dialog may have moved it, and a
    // fast swipe can step several times between two frames). `current` is
    // only the value this row was built with.
    final level = _volume[userId] ?? current;
    final next = (level - notches * 0.05).clamp(0.0, 2.0).toDouble();
    if (next != level) unawaited(_applyVolume(userId, next));
  }

  /// Tile sliders carry the share's media id; the mixer's share trim and
  /// the roster dialog are account-scoped. The announced identity is the
  /// bridge between the two namespaces.
  Future<void> _applyShareVolumeForMedia(int mediaId, double gain) async {
    final userId = _shareAccount[mediaId];
    if (userId == null) return;
    await _applyShareVolume(userId, gain);
  }

  Future<void> _applyShareVolume(int userId, double gain) async {
    final sessionId = _session?.sessionId;
    if (sessionId == null) return;
    setState(() => _shareVolume[userId] = gain);
    try {
      await setShareVolume(sessionId: sessionId, userId: userId, gain: gain);
    } catch (e) {
      debugPrint('share volume: $e');
    }
  }

  /// One row's actions: volume (their voice, their share, and — while
  /// sharing — the trim on that share's system audio) plus a poke for
  /// anyone online. An idle row has no mixer stream, so it only pokes.
  Future<void> _showUserDialog(int userId, {bool idle = false}) async {
    var master = _volume[userId] ?? 1.0;
    var share = _shareVolume[userId] ?? 1.0;
    final self = userId == _session?.userId;
    final sharing =
        _shareMediaIdForAccount(userId) != null ||
        _shareVolume.containsKey(userId);
    await showDialog<void>(
      context: context,
      builder: (context) => StatefulBuilder(
        builder: (context, setDialogState) => AlertDialog(
          title: Text(_nameOf(userId)),
          content: idle
              ? Text(
                  '${_nameOf(userId)} is online but not in a voice '
                  'channel. You can still poke them.',
                )
              : Column(
                  mainAxisSize: MainAxisSize.min,
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    _volumeSlider('Voice', master, (v) {
                      setDialogState(() => master = v);
                      _applyVolume(userId, v);
                    }),
                    if (sharing && !self)
                      _volumeSlider('Screen share audio', share, (v) {
                        setDialogState(() => share = v);
                        _applyShareVolume(userId, v);
                      }),
                    const Text(
                      'Scroll over a member in the roster to trim their '
                      'voice. The screen-share bar trims only that share\u2019s '
                      'system audio; their voice keeps its own level.',
                      style: TextStyle(color: Colors.white54, fontSize: 11),
                    ),
                  ],
                ),
          actions: [
            if (!self)
              TextButton.icon(
                onPressed: () {
                  Navigator.pop(context);
                  unawaited(_poke(userId));
                },
                icon: const Icon(Icons.touch_app, size: 18),
                label: const Text('Poke'),
              ),
            TextButton(
              onPressed: () => Navigator.pop(context),
              child: const Text('Done'),
            ),
          ],
        ),
      ),
    );
  }

  /// Send a poke. The server relays it to that user alone; their client
  /// shows a notification and plays the cue.
  Future<void> _poke(int userId) async {
    final sessionId = _session?.sessionId;
    if (sessionId == null) return;
    try {
      await pokeUser(sessionId: sessionId, userId: userId);
      if (mounted) setState(() => _status = 'poked ${_nameOf(userId)}');
    } catch (e) {
      if (mounted) setState(() => _status = 'poke failed: $e');
    }
  }

  Widget _volumeSlider(
    String label,
    double value,
    ValueChanged<double> onChanged,
  ) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Row(
          children: [
            Text(
              label,
              style: const TextStyle(color: Colors.white70, fontSize: 12),
            ),
            const Spacer(),
            Text(
              '${(value * 100).round()}%',
              style: const TextStyle(
                color: Colors.white54,
                fontSize: 12,
                fontFamily: 'monospace',
              ),
            ),
          ],
        ),
        Slider(value: value, min: 0, max: 2, onChanged: onChanged),
      ],
    );
  }

  void _handleClosed() {
    _events?.cancel();
    _events = null;
    _clearShareSettings();
    setState(() {
      _session = null;
      // Not signed out: the saved token is what lets the Reconnect button
      // (or the next launch) get back in without a password.
      _status = 'connection lost — press Reconnect';
      _joinedChannelId = null;
      _voiceUp = false;
      _channels.clear();
      _presence.clear();
      _chat.clear();
      _attachmentPaths.clear();
      _attachmentRequests.clear();
      _attachmentOpening.clear();
      _usernames.clear();
      _videos.clear();
      _voiceChannel.clear();
      _watched.clear();
      _fullscreen = null;
      _sharing = false;
      _shareIsCamera = false;
      _micMuted = false;
      _levels.clear();
      _selfLevel = 0;
      _mutedUsers.clear();
      _statuses.clear();
      _afkStatus = null;
      _outputMuted = false;
      _mobileChatExpanded = false;
      _mobileDetailsVisible = false;
      _mobileDetailsPull = 0;
      _shareStats = null;
      _shareAccount.clear();
      _avatars.clear();
      _avatarVersions.clear();
      _profileSave = null;
    });
    setWindowFullscreen(false);
    if (AndroidPlatform.supported) {
      unawaited(AndroidPlatform.stopVoiceService());
      unawaited(AndroidPlatform.stopShareService());
    }
    _muteAllShares();
    _syncScreenWatch();
    _scheduleTraySync();
    // Clean the dead registry entry (a manual Disconnect may have
    // raced us — ignore).
    try {
      // best-effort; session may already be gone
      if (!_isDisconnecting) {
        final s = _lastSessionId;
        if (s != null) disconnect(sessionId: s);
      }
    } catch (_) {}
  }

  int? _lastSessionId;
  bool _isDisconnecting = false;

  /// Prefix of the Rust-side refusal when a server's certificate no longer
  /// matches its pin (`cert::mismatch_report`). The trust prompt hangs off
  /// it, so the two sides move together.
  static const _pinMismatch = 'fingerprint mismatch for';

  Future<void> _connect({bool offerTrust = true, String? token}) async {
    _connectToken = token;
    setState(() => _connecting = true);
    try {
      final s = token != null
          ? await connectWithToken(
              server: _server.text,
              user: _user.text,
              token: token,
            )
          : await connect(
              server: _server.text,
              user: _user.text,
              password: _password.text,
            );
      _lastSessionId = s.sessionId;
      _events = events(sessionId: s.sessionId).listen(
        _onEvent,
        onError: (e) {
          if (mounted) setState(() => _status = 'event stream error: $e');
        },
      );
      setState(() {
        _session = s;
        _status = 'connected: user ${s.userId} @ ${s.server}';
      });
      _scheduleTraySync();
      // Every login returns a fresh token: remember this one, so the next
      // launch (and every reconnect) uses it instead of the password.
      await _rememberLogin(s);
      // Bootstrap AFTER subscribing (deterministic ordering — the Rust
      // side no longer issues these itself).
      requestPresence(sessionId: s.sessionId);
      listChannels(sessionId: s.sessionId);
      // Who was already sitting in a channel before we connected —
      // no broadcast replays that, only the snapshot has it.
      requestVoiceStates(sessionId: s.sessionId);
      // Every successful login asks what to do with any other live
      // devices on this account. Keeping both is the default; logging
      // the others out closes their connections but leaves their saved
      // tokens valid, so they can reconnect without a password.
      await _offerDeviceChoice(s);
    } catch (e) {
      if (mounted) setState(() => _status = 'connect failed: $e');
      // A saved token the server no longer accepts is not an error the
      // user can fix by retyping the password in a hidden field: forget it
      // and say so. The server/user stay prefilled.
      if (token != null && '$e'.contains('auth denied')) {
        await _forgetLogin();
        if (mounted) {
          setState(() => _status = 'saved session expired — sign in again');
        }
      }
      // A changed certificate is a decision, not an error to retype around.
      if (offerTrust && '$e'.contains(_pinMismatch) && mounted) {
        await _offerTrust();
      }
    } finally {
      if (mounted) {
        setState(() => _connecting = false);
        _scheduleTraySync();
      }
    }
  }

  Future<void> _offerDeviceChoice(SessionInfo s) async {
    if (!mounted || s.otherSessions.isEmpty) return;
    final devices = s.otherSessions
        .map((d) => '${d.name} (${d.kind})')
        .join('\n');
    final logOutOthers = await showDialog<bool>(
      context: context,
      barrierDismissible: false,
      builder: (context) => AlertDialog(
        title: const Text('Already signed in'),
        content: Text(
          'This account is also connected on:\n\n$devices\n\n'
          'Keep both signed in, or disconnect the other devices. Logging '
          'them out does not cancel their saved login: they can reconnect '
          'without entering the password again.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(context).pop(false),
            child: const Text('Keep both'),
          ),
          FilledButton(
            onPressed: () => Navigator.of(context).pop(true),
            child: const Text('Log out other devices'),
          ),
        ],
      ),
    );
    if (logOutOthers != true || !mounted) return;
    try {
      await logOutOtherDevices(sessionId: s.sessionId);
      if (mounted) setState(() => _status = 'other devices disconnected');
    } catch (e) {
      if (mounted) {
        setState(() => _status = 'could not log out other devices: $e');
      }
    }
  }

  /// Write the token this login returned. Best-effort: a read-only config
  /// directory must not break a working session, it only costs the
  /// auto-reconnect.
  Future<void> _rememberLogin(SessionInfo s) async {
    final server = _server.text.trim();
    final user = _user.text.trim();
    try {
      await login_api.save(server: server, user: user, token: s.sessionToken);
    } catch (e) {
      debugPrint('login: save failed: $e');
      return;
    }
    // The token is the credential now; keeping the password in a live
    // text field (and in memory for the session's lifetime) is pointless.
    _password.clear();
    if (!mounted) return;
    setState(() {
      _saved = login_api.SavedLogin(
        server: server,
        user: user,
        token: s.sessionToken,
      );
    });
  }

  Future<void> _forgetLogin() async {
    try {
      await login_api.forget();
    } catch (e) {
      debugPrint('login: forget failed: $e');
    }
    _saved = null;
  }

  /// TOFU refused the connection: show both digests and let the user decide.
  /// Nothing is written unless they explicitly trust the new certificate;
  /// only then is the pin replaced and the login retried.
  Future<void> _offerTrust() async {
    final server = _server.text.trim();
    final ServerCertificate cert;
    try {
      // Read what is on the wire NOW (TLS only, no credentials) instead of
      // the stale text of the failure that got us here.
      cert = await probeServer(server: server);
    } catch (e) {
      if (mounted) setState(() => _status = 'connect failed: $e');
      return;
    }
    if (!mounted || cert.matches) return; // pin was repaired meanwhile
    final trust = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Server certificate changed'),
        content: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(
              '${cert.server} presented a certificate that does not match '
              'the one saved on this machine.',
            ),
            const SizedBox(height: 12),
            _fingerprintRow('saved', cert.pinned ?? '—'),
            _fingerprintRow('now', cert.seen),
            const SizedBox(height: 12),
            const Text(
              'That is expected after a redeploy with a new identity. Compare '
              'the second fingerprint with the one the server prints at '
              'startup. If it differs, someone else is on that address — '
              'cancel and do not sign in.',
              style: TextStyle(color: Colors.white70, fontSize: 12),
            ),
          ],
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context, false),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(context, true),
            child: const Text('Trust new certificate'),
          ),
        ],
      ),
    );
    if (trust != true || !mounted) return;
    try {
      final pinned = await trustServer(server: server);
      setState(() => _status = 'trusted $pinned');
      await _connect(offerTrust: false, token: _connectToken);
    } catch (e) {
      if (mounted) setState(() => _status = 'trust failed: $e');
    }
  }

  Widget _fingerprintRow(String label, String value) {
    return Padding(
      padding: const EdgeInsets.only(bottom: 6),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          SizedBox(
            width: 52,
            child: Text(
              label,
              style: const TextStyle(color: Colors.white54, fontSize: 12),
            ),
          ),
          Expanded(
            child: SelectableText(
              value,
              style: const TextStyle(fontFamily: 'monospace', fontSize: 11),
            ),
          ),
        ],
      ),
    );
  }

  /// Disconnect = sign out: the saved token is deleted, so the next launch
  /// shows the login form instead of re-entering the account.
  Future<void> _disconnect() async {
    if (_session == null) return;
    await _muteAllShares();
    await _forgetLogin();
    _isDisconnecting = true;
    try {
      await disconnect(sessionId: _session!.sessionId);
    } finally {
      _isDisconnecting = false;
    }
    _events?.cancel();
    _events = null;
    setState(() {
      _session = null;
      _status = 'disconnected';
      _joinedChannelId = null;
      _voiceUp = false;
      _channels.clear();
      _presence.clear();
      _chat.clear();
      _attachmentPaths.clear();
      _attachmentRequests.clear();
      _attachmentOpening.clear();
      _usernames.clear();
      _videos.clear();
      _voiceChannel.clear();
      _watched.clear();
      _fullscreen = null;
      _sharing = false;
      _shareIsCamera = false;
      _micMuted = false;
      _levels.clear();
      _selfLevel = 0;
      _mutedUsers.clear();
      _statuses.clear();
      _afkStatus = null;
      _outputMuted = false;
      _volume.clear();
      _shareVolume.clear();
      _mobileChatExpanded = false;
      _mobileDetailsVisible = false;
      _mobileDetailsPull = 0;
      _shareStats = null;
      _shareAccount.clear();
      _avatars.clear();
      _avatarVersions.clear();
      _profileSave = null;
    });
    setWindowFullscreen(false);
    _syncScreenWatch();
    _scheduleTraySync();
  }

  // --- fullscreen: a real window mode, with only the two controls the
  // viewer needs (exit, stop watching) over the picture.

  /// Fullscreen the share that is ALREADY open.
  ///
  /// It must not go through `_watch`: that is a toggle, and the tile's
  /// fullscreen button only exists on an open tile — so toggling there
  /// CLOSED the share on the way in (it left the watched set, the
  /// display bridge stopped converting and uploading frames, and its
  /// system audio was muted) and left the fullscreen page painting the
  /// one frame it had: the picture froze until the viewer was closed and
  /// the tile watched again. Watching is idempotent here; the picture
  /// simply follows the same texture into the fullscreen page.
  ///
  /// Our own share is the other half of the button: it has no received
  /// texture and no watch state, but the capture preview it draws is a
  /// picture like any other, so it gets the same page.
  void _enterFullscreen(int userId) {
    if (userId == _session?.mediaId) {
      unawaited(_enterOwnFullscreen());
      return;
    }
    if (!_videos.containsKey(userId)) return;
    _ensureWatched(userId);
    setState(() => _fullscreen = userId);
    setWindowFullscreen(true);
  }

  /// Fullscreen our own share. A share started with the preview switch
  /// off has no preview texture and the capture tap is not feeding one,
  /// so expanding turns the preview on (it is what the page shows) and
  /// the viewer opens on its first frame.
  Future<void> _enterOwnFullscreen() async {
    final own = _session?.mediaId;
    if (own == null || !_sharing) return;
    if (!_settings.showSharePreview) {
      await _setPreviewEnabled(true);
    } else if (_preview == null) {
      await _loadPreview();
    }
    if (!mounted || _preview == null) return;
    setState(() => _fullscreen = own);
    setWindowFullscreen(true);
  }

  /// What the fullscreen page shows, or null when there is nothing to
  /// paint. Our own share draws the capture preview on a 16:9 canvas; a
  /// remote share keeps its own aspect. Nothing is returned for a share
  /// whose preview is off or still opening, so the window leaves
  /// fullscreen instead of showing black.
  ({
    int userId,
    String title,
    int textureId,
    int width,
    int height,
    double aspectRatio,
    bool own,
  })?
  _fullscreenView() {
    final id = _fullscreen;
    final me = _session?.userId;
    final own = _session?.mediaId;
    if (id == null || me == null) return null;
    if (id == own) {
      final preview = _preview;
      if (!_sharing || preview == null) return null;
      // The preview canvas follows the stream (it is the capture at the
      // encoder's size), so the page uses the STREAM's shape — a 21:9
      // screen filled the page's 16:9 box with bars before.
      final w = _shareStats?.width.toInt() ?? preview.width.toInt();
      final h = _shareStats?.height.toInt() ?? preview.height.toInt();
      return (
        userId: id,
        title: '${_nameOf(me)} (you)',
        textureId: preview.textureId,
        width: w,
        height: h,
        aspectRatio: w > 0 && h > 0 ? w / h : 16 / 9,
        own: true,
      );
    }
    final v = _videos[id];
    if (v == null) return null;
    return (
      userId: id,
      title: _shareName(id),
      textureId: v.$1,
      width: v.$2,
      height: v.$3,
      aspectRatio: v.$2 > 0 && v.$3 > 0 ? v.$2 / v.$3 : 16 / 9,
      own: false,
    );
  }

  /// Open one share without the toggle semantics of [_watch]. Used by the
  /// fullscreen viewer, which opens a tile that is already open.
  void _ensureWatched(int userId) {
    if (_watched.contains(userId)) return;
    setState(() => _watched.add(userId));
    _syncScreenWatch();
    if (userId != _session?.mediaId) _setShareAudio(userId, true);
  }

  /// Open (or close) one share in the big area. A screen share's system
  /// audio is silent until its card is opened: hearing someone's music
  /// the instant they start sharing is not the same thing as watching
  /// the share. Their VOICE is a separate stream and keeps coming
  /// through either way.
  void _watch(int userId) {
    if (_watched.contains(userId)) {
      _unwatch(userId);
      return;
    }
    _ensureWatched(userId);
  }

  /// Close one open share without touching the others.
  void _unwatch(int userId) {
    if (!_watched.remove(userId)) return;
    setState(() {});
    _syncScreenWatch();
    if (userId != _session?.mediaId) _setShareAudio(userId, false);
    if (_fullscreen == userId) {
      _fullscreen = null;
      setWindowFullscreen(false);
    }
  }

  /// Sharers whose share audio the Rust side is currently playing —
  /// muted again on disconnect so a later session starts silent.
  final Set<int> _audibleShares = {};

  /// The shares whose picture the Rust display bridge has been told to
  /// paint. Only an OPEN tile is on this list: a closed one costs the
  /// bridge nothing — no RGB conversion, no texture upload, no raster
  /// hand-off — because nothing renders it.
  final Set<int> _rustWatched = {};

  /// Push the open-share set to the display bridge (a delta, so a
  /// rebuild never re-sends the same state). Our own share is skipped:
  /// its picture is the capture preview, not a received texture.
  void _syncScreenWatch() {
    final sessionId = _session?.sessionId;
    if (sessionId == null) {
      _rustWatched.clear();
      return;
    }
    final own = _session?.mediaId;
    final want = {
      for (final id in _watched)
        if (id != own) id,
    };
    for (final id in _rustWatched.difference(want).toList()) {
      _rustWatched.remove(id);
      unawaited(
        setScreenWatched(
          sessionId: sessionId,
          userId: id,
          watched: false,
        ).catchError((_) {}),
      );
    }
    for (final id in want.difference(_rustWatched)) {
      _rustWatched.add(id);
      unawaited(
        setScreenWatched(
          sessionId: sessionId,
          userId: id,
          watched: true,
        ).catchError((_) {}),
      );
    }
  }

  /// Whether another open share from this account keeps its audio on.
  /// The Rust gate is account-scoped, so closing one of two shares must
  /// not mute the one still being watched.
  bool _anotherShareAudibleForAccount(int mediaId, int account) {
    for (final id in _audibleShares) {
      if (id != mediaId && _shareAccount[id] == account) return true;
    }
    return false;
  }

  Future<void> _setShareAudio(int mediaId, bool audible) async {
    final sessionId = _session?.sessionId;
    if (sessionId == null) return;
    // The tile/event key is a media id; the Rust gate names the account
    // that owns the share. Keep the local set keyed by media so pruning is
    // per stream, but send the account id over the bridge.
    final userId = _shareAccount[mediaId];
    if (audible) {
      _audibleShares.add(mediaId);
    } else {
      _audibleShares.remove(mediaId);
    }
    // Opening a card before its identity announcement must not install a
    // media-id gate that could collide with an unrelated account id. The
    // identity event replays the pending open once the mapping lands.
    if (userId == null) return;
    if (!audible && _anotherShareAudibleForAccount(mediaId, userId)) return;
    try {
      await setShareAudio(
        sessionId: sessionId,
        userId: userId,
        audible: audible,
      );
    } catch (e) {
      debugPrint('share audio: $e');
    }
  }

  Future<void> _muteAllShares() async {
    final sessionId = _session?.sessionId;
    final ids = _audibleShares.toList();
    _audibleShares.clear();
    if (sessionId == null) return;
    for (final id in ids) {
      final userId = _shareAccount[id];
      if (userId == null) continue;
      try {
        await setShareAudio(
          sessionId: sessionId,
          userId: userId,
          audible: false,
        );
      } catch (_) {}
    }
  }

  void _exitFullscreen() {
    setWindowFullscreen(false);
    if (mounted) setState(() => _fullscreen = null);
  }

  /// Drop share cards this client can no longer legitimately hold.
  ///
  /// A share is only visible to the sharer's voice-channel members (the
  /// server routes video that way) and dies with the sharer's
  /// membership or session. The server now announces that; this is the
  /// backstop for a notice that never arrived — the "card that stays
  /// there forever, Watch shows the last frame" bug.
  void _pruneShares() {
    final own = _session?.mediaId;
    if (_videos.isEmpty && !_sharing) return;
    final myChannel = _joinedChannelId;
    final online = {for (final u in _presence) u.userId};
    _videos.removeWhere((id, _) {
      if (id == own) return true; // our own share is not a remote pane
      // Card keys are MEDIA ids, never account ids: one account can have
      // a phone and a desktop sharing at once. Match through the
      // announced identity; until it arrives, keep the card rather than
      // guess (the old account-id guess deleted every live card on each
      // roster poll, which is the flicker this fixes).
      final account = _shareAccount[id];
      if (account != null && online.isNotEmpty && !online.contains(account)) {
        return true;
      }
      if (myChannel == null) return true; // not in voice: nothing routed
      return false;
    });
    // Own share: it lives in `_sharing`, not `_videos`, so "still on
    // screen" is a different question for it.
    bool visible(int id) => id == own ? _sharing : _videos.containsKey(id);
    _watched.removeWhere((id) => !visible(id));
    _syncScreenWatch();
    for (final id in _audibleShares.toList()) {
      if (!visible(id)) _setShareAudio(id, false);
    }
    if (_fullscreen != null && _fullscreenView() == null) {
      _fullscreen = null;
      setWindowFullscreen(false);
    }
  }

  Future<void> _loadSettings() async {
    try {
      final loaded = await settings_api.load();
      final supported = await hwEncodeSupported();
      final canShare = await screenShareSupported();
      final canCamera =
          await cameraShareSupported() &&
          (!AndroidPlatform.supported || await AndroidPlatform.hasCamera());
      if (!mounted) return;
      setState(() {
        _settings = loaded;
        _hwEncodeSupported = supported;
        _screenShareSupported = canShare;
        _cameraShareSupported = canCamera;
      });
      _scheduleTraySync();
      unawaited(_applyShortcutsIfChanged());
      // The threshold may have just been turned on (first load or after
      // returning from Settings): fetch anything already in the chat.
      _autoDownloadAttachments(_chat);
    } catch (e) {
      debugPrint('settings: load failed: $e');
    }
  }

  /// Persist one preference change. The Rust side writes the file and
  /// applies what it can immediately (the preview switch applies to a
  /// running share); the rest lands on the next share or voice join.
  Future<void> _saveSettings(settings_api.AppSettings next) async {
    final prev = _settings;
    setState(() => _settings = next);
    _scheduleTraySync();
    unawaited(_applyShortcutsIfChanged());
    try {
      await settings_api.save(settings: next);
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _settings = prev;
        _status = 'could not save settings: $e';
      });
      _scheduleTraySync();
      unawaited(_applyShortcutsIfChanged());
    }
  }

  /// The management dashboard is an admin/mod destination; a regular
  /// user never sees the entry point (the server would refuse the calls
  /// anyway, but there is nothing useful behind the page).
  Future<void> _openManage() async {
    final session = _session;
    if (session == null || session.role == 'user') return;
    await Navigator.of(context).push(
      MaterialPageRoute<void>(
        builder: (_) => ManagePage(
          sessionId: session.sessionId,
          userId: session.userId,
          role: session.role,
        ),
      ),
    );
  }

  Future<void> _openSettings() async {
    await Navigator.of(context).push(
      MaterialPageRoute<void>(
        builder: (_) => SettingsPage(
          settings: _settings,
          hwEncodeSupported: _hwEncodeSupported,
          server: _session?.server,
          user: _session == null ? null : _ownName,
          onSignOut: _session == null ? null : _disconnect,
        ),
      ),
    );
    // The page saves as it goes; re-read so a value applied there (and a
    // failed write) is reflected here too.
    if (mounted) await _loadSettings();
  }

  Future<void> _openProfile() async {
    final session = _session;
    if (session == null) return;
    soundboard_api.SoundboardStatus board;
    try {
      board = await soundboard_api.soundboardStatus();
    } catch (_) {
      board = const soundboard_api.SoundboardStatus(
        dir: 'sounds',
        joinFile: false,
        leaveFile: false,
        afkFile: false,
        joinEnabled: false,
        leaveEnabled: false,
        afkEnabled: false,
      );
    }
    if (!mounted) return;
    final changed = await Navigator.of(context).push<bool>(
      MaterialPageRoute<bool>(
        builder: (_) => ProfilePage(
          username: _ownName,
          role: session.role,
          avatar: _avatars[session.userId],
          onSave: _saveProfile,
          soundboard: board,
          onSoundboard: ({
            required bool join,
            required bool leave,
            required bool afk,
          }) => _applySoundboard(session.sessionId, join, leave, afk),
        ),
      ),
    );
    if (changed == true && mounted) {
      setState(() => _status = 'profile updated');
      ScaffoldMessenger.of(context)
          .showSnackBar(const SnackBar(content: Text('Profile updated')));
    }
  }

  /// Upload the Soundboard selection. The local files are the source of
  /// truth; the bridge refuses a toggle whose MP3 is missing before
  /// anything reaches the wire.
  Future<String?> _applySoundboard(
    int sessionId,
    bool join,
    bool leave,
    bool afk,
  ) async {
    try {
      await soundboard_api.applySoundboard(
        sessionId: sessionId,
        join: join,
        leave: leave,
        afk: afk,
      );
      return null;
    } catch (e) {
      return '$e';
    }
  }

  /// Send a profile change and wait for the server's answer, which arrives
  /// on the ordinary event stream. The UI must never report success for a
  /// wrong old password, so there is no optimistic path here.
  Future<String?> _saveProfile({
    required String currentPassword,
    required String newUsername,
    required String newPassword,
    required Uint8List? avatar,
    required bool clearAvatar,
  }) async {
    final session = _session;
    if (session == null) return 'not connected';
    final pending = Completer<String?>();
    _profileSave = pending;
    try {
      await updateProfile(
        sessionId: session.sessionId,
        currentPassword: currentPassword,
        newUsername: newUsername,
        newPassword: newPassword,
        avatar: (clearAvatar || avatar == null) ? const <int>[] : avatar,
        avatarMime: (clearAvatar || avatar == null) ? '' : 'image/png',
        clearAvatar: clearAvatar,
      );
    } catch (e) {
      if (identical(_profileSave, pending)) _profileSave = null;
      return 'profile update failed: $e';
    }
    try {
      return await pending.future.timeout(const Duration(seconds: 12));
    } on TimeoutException {
      return 'the server did not answer — profile changes need a server on '
          '0.4.8 or newer';
    } finally {
      if (identical(_profileSave, pending)) _profileSave = null;
    }
  }

  /// The sharer's own preview texture, created on first use and reused
  /// for every later share in this process.
  Future<void> _loadPreview() async {
    try {
      final preview = await video_api.sharePreview();
      if (!mounted) return;
      setState(() {
        _preview = preview;
        _previewError = null;
      });
    } catch (e) {
      if (!mounted) return;
      setState(() => _previewError = 'preview unavailable: $e');
    }
  }

  /// Flip the preview switch on our own screen tile. Persisted like
  /// every preference, and it takes effect mid-share: the capture tap
  /// checks it before any frame is even handed to the preview thread.
  Future<void> _setPreviewEnabled(bool on) async {
    // Turning the preview off takes away the only picture our own
    // fullscreen page has: leave it first, then switch.
    if (!on && _fullscreen == _session?.userId) _exitFullscreen();
    await _saveSettings(
      settings_api.AppSettings(
        hwEncode: _settings.hwEncode,
        showSharePreview: on,
        shareHeight: _settings.shareHeight,
        shareFps: _settings.shareFps,
        echoCancel: _settings.echoCancel,
        echoLevel: _settings.echoLevel,
        noiseLevel: _settings.noiseLevel,
        inputDevice: _settings.inputDevice,
        outputDevice: _settings.outputDevice,
        micAutogain: _settings.micAutogain,
        micAutogainTargetDb: _settings.micAutogainTargetDb,
        pokeNotifications: _settings.pokeNotifications,
        chatNotifications: _settings.chatNotifications,
        autoDownloadMaxMb: _settings.autoDownloadMaxMb,
        autoDownloadDir: _settings.autoDownloadDir,
        systemTray: _settings.systemTray,
        shortcutToggleMute: _settings.shortcutToggleMute,
        shortcutToggleDeafen: _settings.shortcutToggleDeafen,
        shortcutToggleAfk: _settings.shortcutToggleAfk,
        shortcutCloseStream: _settings.shortcutCloseStream,
      ),
    );
    if (on && _preview == null && _sharing) await _loadPreview();
  }

  // 7g: share lifecycle. Start: options dialog → platform source picker
  // (compositor's on Linux, WGC's on Windows); share_started/share_ended
  // events flip the
  // button. FRB exposes the start as async (even though the Rust side
  // returns instantly) — the source picker blocks for seconds.
  Future<void> _startShare() async {
    final session = _session;
    if (session == null) return;
    // A snapshot of what is playing right now: the share captures these
    // applications' own capture nodes, so Parley's voice can never end
    // up in the stream. Empty (no audio device, no players, other OS) is
    // not an error — the dialog then simply offers no audio.
    final players = await listShareAudioPlayers();
    if (!mounted || _session?.sessionId != session.sessionId) return;
    final options = await showShareOptionsDialog(
      context,
      height: _settings.shareHeight,
      fps: _settings.shareFps,
      players: players,
      cameraSupported: _cameraShareSupported,
      // Android screen audio and screen+camera overlay are not built yet.
      audioSupported: !AndroidPlatform.supported,
      cameraOverlaySupported: !AndroidPlatform.supported,
    );
    if (options == null ||
        !mounted ||
        _session?.sessionId != session.sessionId) {
      return;
    }
    if (AndroidPlatform.supported) {
      final granted = options.camera
          ? await AndroidPlatform.requestPermissions(const [
              'android.permission.CAMERA',
            ])
          : await AndroidPlatform.requestScreenCapture();
      if (!granted) {
        if (mounted) {
          setState(
            () => _status = options.camera
                ? 'camera permission is required to share'
                : 'screen capture permission is required to share',
          );
        }
        return;
      }
      if (!mounted || _session?.sessionId != session.sessionId) return;
    }
    // The dialog is the same cap Settings → Video edits, so remember what
    // was actually picked: next time it should not snap back to a stale
    // value (a 720p60 choice that reverts to 1440p60 reads as a bug).
    if (options.height != _settings.shareHeight ||
        options.fps != _settings.shareFps) {
      unawaited(
        _saveSettings(
          settings_api.AppSettings(
            hwEncode: _settings.hwEncode,
            showSharePreview: _settings.showSharePreview,
            shareHeight: options.height,
            shareFps: options.fps,
            echoCancel: _settings.echoCancel,
            echoLevel: _settings.echoLevel,
            noiseLevel: _settings.noiseLevel,
            inputDevice: _settings.inputDevice,
            outputDevice: _settings.outputDevice,
            micAutogain: _settings.micAutogain,
            micAutogainTargetDb: _settings.micAutogainTargetDb,
            pokeNotifications: _settings.pokeNotifications,
            chatNotifications: _settings.chatNotifications,
            autoDownloadMaxMb: _settings.autoDownloadMaxMb,
            autoDownloadDir: _settings.autoDownloadDir,
            systemTray: _settings.systemTray,
            shortcutToggleMute: _settings.shortcutToggleMute,
            shortcutToggleDeafen: _settings.shortcutToggleDeafen,
            shortcutToggleAfk: _settings.shortcutToggleAfk,
            shortcutCloseStream: _settings.shortcutCloseStream,
          ),
        ),
      );
    }
    // Remember the chosen live settings now: the manage dialog can open as
    // soon as share_started arrives, and the watcher needs the set of apps
    // the dialog already showed (so an unchecked app is not "new").
    _shareIsCamera = options.camera;
    _shareHeight = options.height;
    _shareFps = options.fps;
    _shareCameraOverlay = options.cameraOverlay;
    _shareAudioOn = options.audio;
    _shareAudioKeys = {...options.audioPlayers};
    _shareAudioKnown
      ..clear()
      ..addAll(options.audioKnown.map((p) => p.key));
    _shareAudioOffered.clear();
    _publishShareAudioState();
    try {
      await startScreenShare(
        sessionId: session.sessionId,
        maxHeight: options.height,
        maxFps: options.fps,
        shareAudio: options.audio,
        audioPlayers: options.audioPlayers,
        camera: options.camera,
        cameraOverlay: options.cameraOverlay,
      );
      if (AndroidPlatform.supported) {
        await AndroidPlatform.startShareService(camera: options.camera);
      }
      // share_started arrives as an event; the button flips there.
    } catch (e) {
      if (AndroidPlatform.supported) {
        unawaited(AndroidPlatform.stopShareService());
        // The Rust encoder may already be live even though the platform
        // service failed to start; tear it down rather than leaving a
        // share with no frame source.
        try {
          stopScreenShare(sessionId: session.sessionId);
        } catch (_) {}
      }
      _clearShareSettings();
      _shareIsCamera = false;
      setState(() => _status = 'share failed: $e');
    }
  }

  /// Stop the running share and forget its live settings/watcher.
  void _clearShareSettings({bool publish = true}) {
    _shareAudioWatch?.cancel();
    _shareAudioWatch = null;
    _shareAudioWatchUntil = null;
    _shareAudioPolling = false;
    _shareAudioOn = false;
    _shareAudioKeys = {};
    _shareAudioKnown.clear();
    _shareAudioOffered.clear();
    if (publish) _publishShareAudioState();
  }

  /// Push a manage-dialog change to the running share. Calls are queued so
  /// two quick edits apply in the order the user made them, and the latest
  /// selection always wins. The returned future reports only this edit.
  Future<void> _applyShareSettings({
    int? height,
    int? fps,
    bool? audio,
    Iterable<String>? keys,
  }) {
    final session = _session;
    if (session == null || !_sharing) {
      return Future<void>.error('no active share');
    }
    final h = height ?? _shareHeight;
    final f = fps ?? _shareFps;
    final on = audio ?? _shareAudioOn;
    final selected = keys == null
        ? _shareAudioKeys.toList(growable: false)
        : keys.toList(growable: false);
    setState(() {
      _shareHeight = h;
      _shareFps = f;
      _shareAudioOn = on;
      // Turning audio off sends an empty capture list, but the dialog's
      // checked apps are still the user's selection: keep them so turning
      // audio back on (here or from a notification include) restores them.
      if (keys != null && (on || selected.isNotEmpty)) {
        _shareAudioKeys = selected.toSet();
      }
    });
    _publishShareAudioState();
    // An app picked in the manage dialog was seen; the watcher must not
    // offer it as a new stream a second time.
    if (keys != null) _shareAudioKnown.addAll(selected);
    final completer = Completer<void>();
    _shareUpdateQueue = _shareUpdateQueue.then((_) async {
      try {
        await updateScreenShare(
          sessionId: session.sessionId,
          maxHeight: h,
          maxFps: f,
          audioEnabled: on,
          audioPlayers: selected,
        );
        if (!completer.isCompleted) completer.complete();
      } catch (e, st) {
        if (!completer.isCompleted) completer.completeError(e, st);
      }
    });
    return completer.future;
  }

  /// Include one newly spawned app stream in the running share (from the
  /// notification's action or the in-app fallback).
  Future<void> _includeShareAudioKey(String key) async {
    if (!mounted || !_sharing || _shareIsCamera) return;
    _shareAudioKnown.add(key);
    if (_shareAudioOn && _shareAudioKeys.contains(key)) return;
    _shareAudioOn = true;
    _shareAudioKeys = {..._shareAudioKeys, key};
    try {
      await _applyShareSettings(
        audio: _shareAudioOn,
        keys: _shareAudioKeys.toList(growable: false),
      );
      if (mounted) setState(() => _status = 'audio added to the stream');
    } catch (e) {
      if (mounted) setState(() => _status = 'could not add audio: $e');
    }
  }

  /// Offer to include one newly spawned stream. A desktop notification
  /// carries a real action button on Linux (clicking the Windows balloon
  /// is its action); when no banner was shown, an in-app SnackBar offers
  /// the same action.
  Future<void> _offerShareAudio(ShareAudioPlayer player) async {
    final shown = await showShareAudioOfferNotification(
      key: player.key,
      app: player.app,
      description: player.description,
    );
    if (!mounted || !_sharing) return;
    if (!shown) {
      final messenger = ScaffoldMessenger.maybeOf(context);
      if (messenger == null) return;
      messenger.showSnackBar(
        SnackBar(
          content: Text(shareAudioOfferBody(player.app, player.description)),
          action: SnackBarAction(
            label: 'Include',
            onPressed: () => unawaited(_includeShareAudioKey(player.key)),
          ),
        ),
      );
    }
  }

  /// Watch the audio graph for one minute after a screen share starts: an
  /// app key that was not in the dialog appears → offer to include it.
  /// This works even when share audio started off (the dialog had nothing
  /// to select): including the offer turns share audio on with that app.
  void _startShareAudioWatch() {
    _shareAudioWatch?.cancel();
    _shareAudioWatch = null;
    _shareAudioPolling = false;
    _shareAudioOffered.clear();
    if (AndroidPlatform.supported || _shareIsCamera) return;
    _shareAudioWatchUntil = DateTime.now().add(const Duration(seconds: 60));
    _shareAudioWatch = Timer.periodic(shareAudioRefreshInterval, (_) {
      final until = _shareAudioWatchUntil;
      if (!_sharing || until == null || DateTime.now().isAfter(until)) {
        _shareAudioWatch?.cancel();
        _shareAudioWatch = null;
        return;
      }
      unawaited(_pollShareAudioWatch());
    });
  }

  Future<void> _pollShareAudioWatch() async {
    if (_shareAudioPolling || !_sharing || _shareIsCamera) return;
    _shareAudioPolling = true;
    try {
      final players = await listShareAudioPlayers();
      if (!mounted || !_sharing || _shareIsCamera) return;
      final fresh = <ShareAudioPlayer>[];
      for (final p in players) {
        if (_shareAudioKnown.add(p.key)) fresh.add(p);
      }
      if (fresh.isEmpty) return;
      for (final p in fresh) {
        if (_shareAudioKeys.contains(p.key)) continue;
        if (!_shareAudioOffered.add(p.key)) continue;
        await _offerShareAudio(p);
      }
    } catch (_) {
      // A failed poll keeps the known set; the next tick retries.
    } finally {
      _shareAudioPolling = false;
    }
  }

  /// Open the manage dialog for the running share. All edits apply live
  /// through `updateScreenShare`; Stop lives inside the dialog.
  Future<void> _manageShare() async {
    final session = _session;
    if (session == null || !_sharing || _manageShareOpen) return;
    _manageShareOpen = true;
    try {
      List<ShareAudioPlayer> players = const [];
      try {
        players = await listShareAudioPlayers();
      } catch (_) {}
      if (!mounted || _session?.sessionId != session.sessionId || !_sharing) {
        return;
      }
      final camera = _shareIsCamera;
      await showManageShareDialog(
        context,
        settings: (
          height: _shareHeight,
          fps: _shareFps,
          audio: _shareAudioOn,
          audioPlayers: {..._shareAudioKeys},
          camera: camera,
          cameraOverlay: !camera && _shareCameraOverlay,
        ),
        players: players,
        audioSupported: !AndroidPlatform.supported && !camera,
        audioState: _shareAudioState,
        onChanged:
            ({
              required int height,
              required int fps,
              required bool audio,
              required List<String> audioPlayers,
            }) => _applyShareSettings(
              height: height,
              fps: fps,
              audio: audio,
              keys: audioPlayers,
            ),
        onStop: () => unawaited(_stopShare()),
      );
    } finally {
      _manageShareOpen = false;
    }
  }

  Future<void> _stopShare() async {
    if (_session == null) return;
    try {
      // Returns void (graceful teardown); share_ended arrives as an
      // event when the supervisor finishes (may take a second).
      stopScreenShare(sessionId: _session!.sessionId);
    } catch (e) {
      setState(() => _status = 'share stop failed: $e');
    } finally {
      // The service is the frame source. It must stop even when the Rust
      // share slot was already cleared (a failed start, or an event race),
      // otherwise Android keeps the camera/projection alive with no
      // encoder consuming its frames.
      if (AndroidPlatform.supported) {
        await AndroidPlatform.stopShareService();
      }
      _scheduleTraySync();
    }
  }

  /// Flip a running Android camera share. The service swaps the Capture
  /// device in place, so this does not restart the share or the encoder.
  Future<void> _switchCamera() async {
    if (!AndroidPlatform.supported || !_sharing || !_shareIsCamera) return;
    try {
      await AndroidPlatform.switchCamera();
      if (mounted) setState(() => _status = 'camera flipped');
    } catch (e) {
      if (mounted) setState(() => _status = 'camera switch failed: $e');
    }
  }

  /// Latency probing and other harness chatter rides the chat
  /// transport (`PARLEY_LATENCY <ns>` from the --measure client). It
  /// is diagnostic traffic, never conversation — keep it out of both
  /// live and replayed chat (the rows are still in the server's log).
  static bool _isHarnessNoise(String text) =>
      text.startsWith('PARLEY_LATENCY ') || text.startsWith('PARLEY_HELLO ');

  /// Merge chat rows into the panel. Returns only the newly seen messages,
  /// so a pin flip (same id) cannot trigger a chat notification and history
  /// replay stays silent.
  List<ChatEntry> _ingestChat(
    Iterable<ChatEntry> rows, {
    required bool prepend,
  }) {
    final clean = rows.where((m) => !_isHarnessNoise(m.text)).toList();
    final fresh = <ChatEntry>[];
    if (clean.isEmpty) return fresh;
    setState(() {
      // A pin flip arrives as a ChatMessage with an existing id: replace
      // that row in place instead of appending a duplicate.
      final indexById = {
        for (var i = 0; i < _chat.length; i++) _chat[i].messageId: i,
      };
      final seen = <BigInt>{};
      for (final m in clean) {
        final at = indexById[m.messageId];
        if (at != null) {
          _chat[at] = m;
        } else if (seen.add(m.messageId)) {
          fresh.add(m);
        }
      }
      if (fresh.isEmpty) return;
      if (prepend) {
        _chat.insertAll(0, fresh);
      } else {
        _chat.addAll(fresh);
      }
    });
    if (fresh.isNotEmpty) _autoDownloadAttachments(fresh);
    return fresh;
  }

  /// System-notification copies for live messages from other people. The
  /// history replay and our own echoed messages never notify.
  void _notifyChatMessages(Iterable<ChatEntry> fresh) {
    if (!_settings.chatNotifications) return;
    final me = _session?.userId;
    for (final m in fresh) {
      if (me != null && m.userId == me) continue;
      final channel = _channels
          .where((c) => c.id == m.channelId)
          .map((c) => c.name)
          .firstOrNull;
      final from = m.username.trim().isNotEmpty
          ? m.username
          : _nameOf(m.userId);
      unawaited(
        showChatNotification(
          from: from,
          channel: channel,
          text: m.text,
          attachmentName: m.attachmentName,
        ),
      );
    }
  }

  Future<void> _togglePin(ChatEntry message) async {
    if (_session == null) return;
    try {
      pinMessage(
        sessionId: _session!.sessionId,
        messageId: message.messageId,
        pinned: !message.pinned,
      );
    } catch (e) {
      setState(() => _status = 'pin failed: $e');
    }
  }

  void _onEvent(SessionEvent ev) {
    switch (ev.kind) {
      case 'channel_list':
        setState(
          () => _channels
            ..clear()
            ..addAll(ev.channels),
        );
      case 'presence':
        setState(() {
          _presence
            ..clear()
            ..addAll(ev.users);
          for (final u in ev.users) {
            _usernames[u.userId] = u.username;
          }
          // Mute state outlives leave/join, but not a session: forget ids
          // that are no longer online so a later account cannot inherit a
          // stale badge.
          if (ev.users.isNotEmpty) {
            final online = {for (final u in ev.users) u.userId};
            _mutedUsers.removeWhere((id) => !online.contains(id));
            _statuses.removeWhere((id, _) => !online.contains(id));
            _avatars.removeWhere((id, _) => !online.contains(id));
            _avatarVersions.removeWhere((id, _) => !online.contains(id));
          }
          _pruneShares();
        });
        // Presence carries avatar revisions, not images. Ask once per new
        // revision; an empty answer (version 0) is cached too.
        final sessionId = _session?.sessionId;
        if (sessionId != null) {
          for (final u in ev.users) {
            final version = u.avatarVersion.toInt();
            if (_avatarVersions[u.userId] != version) {
              _avatarVersions[u.userId] = version;
              unawaited(
                requestAvatar(
                  sessionId: sessionId,
                  userId: u.userId,
                ).catchError((Object _) {}),
              );
            }
          }
        }
      case 'avatar':
        setState(() {
          _avatarVersions[ev.userId] = ev.avatarVersion.toInt();
          if (ev.avatar.isEmpty) {
            _avatars.remove(ev.userId);
          } else {
            _avatars[ev.userId] = ev.avatar;
          }
        });
      case 'profile_result':
        // The server is the authority on a profile change: only now may
        // the page close. A rename also refreshes our own label and the
        // remembered login name.
        if (ev.ok) {
          final me = _session?.userId;
          if (me != null && ev.username.isNotEmpty) {
            setState(() {
              _usernames[me] = ev.username;
              _user.text = ev.username;
            });
            final s = _session;
            if (s != null) {
              _saved = login_api.SavedLogin(
                server: s.server,
                user: ev.username,
                token: s.sessionToken,
              );
              unawaited(
                login_api
                    .save(
                      server: s.server,
                      user: ev.username,
                      token: s.sessionToken,
                    )
                    .catchError((Object _) {}),
              );
            }
          }
        }
        final pending = _profileSave;
        _profileSave = null;
        if (pending != null && !pending.isCompleted) {
          pending.complete(
            ev.ok
                ? null
                : (ev.profileError.isEmpty
                      ? 'profile update failed'
                      : ev.profileError),
          );
        }
      case 'poked':
        // A nudge from another user. The Rust side already played the
        // cue (on the voice stream, or a one-shot output stream when we
        // are not in voice); this is the visible notification.
        if (mounted) {
          final from = _nameOf(ev.userId);
          final where = _channels
              .where((c) => c.id == ev.channelId)
              .map((c) => c.name)
              .firstOrNull;
          // Opt-in desktop copy of the same poke. It is intentionally in
          // addition to the snackbar: the banner is for someone who is in
          // another window (Minecraft), the snackbar carries *Poke back*.
          if (_settings.pokeNotifications) {
            unawaited(showPokeNotification(from: from, channel: where));
          }
          ScaffoldMessenger.of(context).showSnackBar(
            SnackBar(
              content: Text(
                where == null
                    ? '$from poked you'
                    : '$from poked you from $where',
              ),
              duration: const Duration(seconds: 10),
              // Flutter 3.47 defaults `persist` to true as soon as a
              // snackbar has an action, which turns the duration into a
              // no-op: a poke notification would stay until poked back
              // (and poking back only moved it to the other side).
              // Explicit false keeps both the action and the timer.
              persist: false,
              action: SnackBarAction(
                label: 'Poke back',
                onPressed: () => unawaited(_poke(ev.userId)),
              ),
            ),
          );
        }
      case 'chat':
        final fresh = _ingestChat(ev.messages, prepend: false);
        _notifyChatMessages(fresh);
        _scrollChat();
      case 'history':
        // Newest-last batch: PREPEND so live messages append after it.
        _ingestChat(ev.messages, prepend: true);
        _scrollChat();
      case 'voice_state':
        // A cue for the people we are in a call with: somebody entered
        // or left THIS channel. Mute changes arrive as voice_state too,
        // and a poll or a reconnect re-announces members who never
        // moved, so only a real transition makes a sound.
        final mine = _joinedChannelId;
        if (isVoiceMembershipCue(
          userId: ev.userId,
          me: _session?.userId,
          myChannel: mine,
          channelBefore: _voiceChannel[ev.userId],
          joined: ev.joined,
          eventChannel: ev.channelId,
        )) {
          unawaited(_membershipCue(ev.userId, ev.joined).catchError((_) {}));
        }
        // Your own events play your own cue too — the sound is yours,
        // and a join/AFK confirmation is useful. Peers hear it through
        // the same transition on their side.
        final me = _session?.userId;
        if (ev.userId == me) {
          if (ev.joined && _joinedChannelId != ev.channelId && mine == null) {
            unawaited(_personalCue(ev.userId, 'join').catchError((_) {}));
          } else if (!ev.joined && _joinedChannelId != null) {
            unawaited(_personalCue(ev.userId, 'leave').catchError((_) {}));
          }
        }
        // AFK is a status transition, not a membership one: one cue when
        // a peer in this channel sets their away text (or when we do).
        final wasAfk = (_statuses[ev.userId] ?? '').isNotEmpty;
        if (!wasAfk &&
            ev.status.isNotEmpty &&
            (ev.userId == me ||
                (mine != null && _voiceChannel[ev.userId] == mine))) {
          unawaited(_personalCue(ev.userId, 'afk').catchError((_) {}));
        }
        setState(() {
          if (ev.joined) {
            _voiceChannel[ev.userId] = ev.channelId;
          } else {
            _voiceChannel.remove(ev.userId);
            _levels.remove(ev.userId);
          }
          // Announced mute state — the badge does not depend on the
          // silenced packets (a muted client sends none at all).
          if (ev.muted) {
            _mutedUsers.add(ev.userId);
          } else {
            _mutedUsers.remove(ev.userId);
          }
          // Away text (SetStatus). Only rows in a channel render it, so
          // a status kept across a leave/join stays harmless.
          if (ev.status.isEmpty) {
            _statuses.remove(ev.userId);
          } else {
            _statuses[ev.userId] = ev.status;
          }
          if (ev.userId == _session?.userId) {
            _afkStatus = ev.status.isEmpty ? null : ev.status;
            // 7e: the own join/leave IS the voice lifecycle — the Rust
            // side already opened/closed the devices on this event.
            _joinedChannelId = ev.joined ? ev.channelId : null;
            _voiceUp = ev.joined;
            _levels.clear();
            _selfLevel = 0;
            _status = ev.joined
                ? 'in voice — mic + speakers live'
                : 'connected';
          }
          _pruneShares();
        });
      case 'voice_states':
        setState(() {
          _voiceChannel.clear();
          _mutedUsers.clear();
          _statuses.clear();
          for (final st in ev.states) {
            if (st.joined) _voiceChannel[st.userId] = st.channelId;
            if (st.muted) _mutedUsers.add(st.userId);
            if (st.status.isNotEmpty) _statuses[st.userId] = st.status;
          }
          for (final st in ev.states) {
            if (st.userId == _session?.userId) {
              _joinedChannelId = st.joined ? st.channelId : null;
              _voiceUp = st.joined;
              _afkStatus = st.status.isEmpty ? null : st.status;
            }
          }
          _pruneShares();
        });
      case 'share_identity':
        // Server-stamped owner of a media id. Kept even if the video
        // start arrives after it; the card then paints a real name.
        final sid = ev.surface;
        if (sid != null && sid.userId != 0) {
          setState(() {
            _shareAccount[sid.userId] = ev.userId;
            if (ev.username.isNotEmpty) _usernames[ev.userId] = ev.username;
            if (_videos.containsKey(sid.userId) && ev.username.isNotEmpty) {
              _status = '${ev.username} is sharing';
            }
          });
          // The card may have been opened before its identity arrived;
          // replay the pending audible state now that media id -> account
          // is known.
          if (_audibleShares.contains(sid.userId)) {
            _setShareAudio(sid.userId, true);
          }
        }
      case 'video_started':
        final s0 = ev.surface;
        if (s0 != null) {
          // A share starts silent. Opening it (the card, fullscreen)
          // turns its sound on; the sharer's voice is unaffected.
          _setShareAudio(s0.userId, _watched.contains(s0.userId));
          setState(() {
            // FRB maps u64 → BigInt and i64 → PlatformInt64: narrow
            // for display (dev-client resolutions fit int).
            _videos[s0.userId] = (
              s0.textureId,
              s0.width.toInt(),
              s0.height.toInt(),
              s0.fps.toInt(),
            );
            final name = _shareName(s0.userId);
            _status = '$name is sharing ${s0.width}×${s0.height}';
          });
        }
      case 'video_stats':
        // Same surface, new dimensions and/or a measured cadence. The
        // texture id is stable, so the card simply keeps rendering. A
        // stats event can also be the first thing that arrives after a
        // dropped start notice: upsert instead of requiring an existing
        // tile, or the share stays invisible until the sender re-shares.
        // The periodic 5 s refresh is this event, never a second start.
        final s2 = ev.surface;
        if (s2 != null) {
          final old = _videos[s2.userId];
          if (old != null || s2.textureId != 0) {
            final fps = s2.fps.toInt() > 0 ? s2.fps.toInt() : (old?.$4 ?? 0);
            setState(() {
              _videos[s2.userId] = (
                old?.$1 ?? s2.textureId,
                s2.width.toInt(),
                s2.height.toInt(),
                fps,
              );
            });
          }
        }
      case 'video_stopped':
        final s1 = ev.surface;
        if (s1 != null) {
          _setShareAudio(s1.userId, false);
          setState(() {
            _videos.remove(s1.userId);
            _watched.remove(s1.userId);
            _shareAccount.remove(s1.userId);
            if (_fullscreen == s1.userId) {
              _fullscreen = null;
              setWindowFullscreen(false);
            }
            // The strip must not keep advertising a share that ended.
            if (_videos.isEmpty && !_sharing && _status.contains('sharing')) {
              _status = 'connected';
            }
          });
          // The bridge forgot this sender when the stop arrived; the
          // mirror has to as well, or a later share from the same user
          // would look watched and never be told to paint.
          _rustWatched.remove(s1.userId);
          _syncScreenWatch();
        }
      case 'share_started':
        if (mounted) {
          setState(() => _sharing = true);
          _status = _shareIsCamera ? 'sharing camera' : 'sharing this screen';
          // The preview texture is fetched now, not at startup: a user
          // who never shares never pays for it.
          if (_settings.showSharePreview) _loadPreview();
          _loadShareStats();
          _startShareAudioWatch();
        }
      case 'share_ended':
        if (mounted) {
          final ownFullscreen = _fullscreen == _session?.mediaId;
          _clearShareSettings();
          setState(() {
            _sharing = false;
            _shareIsCamera = false;
            _shareStats = null;
            _shareCameraOverlay = false;
            _watched.remove(_session?.mediaId);
            if (ownFullscreen) _fullscreen = null;
          });
          // The page that was showing the preview has nothing left to
          // paint: put the window back before the picture disappears.
          if (ownFullscreen) setWindowFullscreen(false);
          _status = 'share ended';
          if (AndroidPlatform.supported) {
            unawaited(AndroidPlatform.stopShareService());
          }
        }
      case 'share_failed':
        if (mounted) {
          final ownFullscreen = _fullscreen == _session?.mediaId;
          _clearShareSettings();
          setState(() {
            _sharing = false;
            _shareIsCamera = false;
            _shareStats = null;
            _shareCameraOverlay = false;
            _watched.remove(_session?.mediaId);
            if (ownFullscreen) _fullscreen = null;
          });
          if (ownFullscreen) setWindowFullscreen(false);
          _status = 'share failed: ${ev.username}';
          if (AndroidPlatform.supported) {
            unawaited(AndroidPlatform.stopShareService());
          }
        }
      case 'session_closed':
        if (mounted) _handleClosed();
      default:
        break;
    }
    _scheduleTraySync();
  }

  void _scrollChat() {
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (_chatScroll.hasClients) {
        _chatScroll.animateTo(
          _chatScroll.position.maxScrollExtent,
          duration: const Duration(milliseconds: 150),
          curve: Curves.easeOut,
        );
      }
    });
  }

  Future<void> _joinChannel(ChannelInfo c) async {
    if (_session == null || _joinedChannelId == c.id) return;
    if (AndroidPlatform.supported) {
      final granted = await AndroidPlatform.requestPermissions(const [
        'android.permission.RECORD_AUDIO',
      ]);
      if (!granted) {
        if (mounted) {
          setState(
            () => _status = 'microphone permission is required for voice',
          );
        }
        return;
      }
    }
    await joinVoice(sessionId: _session!.sessionId, channelId: c.id);
    if (AndroidPlatform.supported) {
      // Voice starts on our own voice_state event, but the foreground
      // service must exist before Android can suspend the process.
      await AndroidPlatform.startVoiceService();
      if (_settings.chatNotifications || _settings.pokeNotifications) {
        // First chance to ask Android 13+ for notification permission;
        // a refusal must not block voice or chat.
        unawaited(requestSystemNotificationPermission());
      }
    }
    // History preload for the joined channel (chat context).
    await fetchHistory(
      sessionId: _session!.sessionId,
      channelId: c.id,
      limit: 50,
      beforeMessageId: BigInt.zero,
    );
    _scheduleTraySync();
  }

  Future<void> _leaveChannel() async {
    if (_session == null || _joinedChannelId == null) return;
    // Away is a voice-time state: leave it behind rather than lingering
    // on the roster with a note for a channel that is gone.
    if (_afkStatus != null) await _exitAfk();
    await leaveVoice(sessionId: _session!.sessionId);
    if (AndroidPlatform.supported) await AndroidPlatform.stopVoiceService();
    setState(() {
      _chat.clear();
      _attachmentPaths.clear();
      _attachmentRequests.clear();
      _attachmentOpening.clear();
    });
    _scheduleTraySync();
  }

  /// A personal join/leave cue when the user uploaded one, the default
  /// chime otherwise. The bridge's cache is filled from presence, so a
  /// peer who joined before us still has their sound ready.
  Future<void> _membershipCue(int userId, bool joined) async {
    final session = _session;
    if (session == null) return;
    final played = await soundboard_api.playPersonalSound(
      sessionId: session.sessionId,
      userId: userId,
      kind: joined ? 'join' : 'leave',
    );
    if (!played) await playVoiceChime(join: joined);
  }

  /// AFK has no built-in chime: only a personal sound plays.
  Future<void> _personalCue(int userId, String kind) async {
    final session = _session;
    if (session == null) return;
    await soundboard_api.playPersonalSound(
      sessionId: session.sessionId,
      userId: userId,
      kind: kind,
    );
  }

  Future<void> _sendChat() async {
    if (_session == null || _joinedChannelId == null) return;
    final text = _chatInput.text.trim();
    if (text.isEmpty) return;
    _chatInput.clear();
    await sendChat(
      sessionId: _session!.sessionId,
      channelId: _joinedChannelId!,
      text: text,
    );
  }

  /// One chat attachment row. Auto-downloaded images show a thumbnail;
  /// pressing the card views the file (in-app for images, the system app
  /// for videos and other types) and downloads it first if needed. The
  /// small trailing button still asks where to save a copy.
  Widget _attachmentChip(ChatEntry m) {
    final id = m.attachmentId;
    final stored = _attachmentPaths[id];
    final local = stored != null && File(stored).existsSync() ? stored : null;
    final loading = _attachmentRequests.containsKey(id);
    final image = isImageAttachment(m.attachmentMime, m.attachmentName);
    final video = isVideoAttachment(m.attachmentMime, m.attachmentName);
    return Padding(
      padding: const EdgeInsets.only(top: 4),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          if (image && local != null) ...[
            _attachmentThumbnail(m, local),
            const SizedBox(height: 4),
          ],
          Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Flexible(
                child: InkWell(
                  borderRadius: BorderRadius.circular(6),
                  onTap: () => unawaited(_openAttachment(m)),
                  child: Container(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 8,
                      vertical: 5,
                    ),
                    decoration: BoxDecoration(
                      color: barSurface,
                      borderRadius: BorderRadius.circular(6),
                      border: Border.all(color: Colors.white12),
                    ),
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        if (loading)
                          const SizedBox(
                            width: 12,
                            height: 12,
                            child: CircularProgressIndicator(strokeWidth: 2),
                          )
                        else
                          Icon(
                            local != null
                                ? (image
                                      ? Icons.image_outlined
                                      : video
                                      ? Icons.movie_outlined
                                      : Icons.insert_drive_file_outlined)
                                : Icons.attach_file,
                            size: 14,
                            color: accentSoft,
                          ),
                        const SizedBox(width: 5),
                        Flexible(
                          child: Text(
                            m.attachmentName,
                            overflow: TextOverflow.ellipsis,
                            style: const TextStyle(fontSize: 12),
                          ),
                        ),
                        const SizedBox(width: 6),
                        Text(
                          fileSizeLabel(m.attachmentSize.toInt()),
                          style: const TextStyle(
                            color: Colors.white38,
                            fontSize: 11,
                          ),
                        ),
                        const SizedBox(width: 6),
                        Icon(
                          local != null && !loading
                              ? (image ? Icons.open_in_full : Icons.open_in_new)
                              : Icons.visibility_outlined,
                          size: 14,
                          color: Colors.white54,
                        ),
                      ],
                    ),
                  ),
                ),
              ),
              const SizedBox(width: 4),
              Tooltip(
                message: 'Save a copy…',
                child: InkWell(
                  key: ValueKey('save-attachment-${m.attachmentId}'),
                  borderRadius: BorderRadius.circular(6),
                  onTap: () => unawaited(_downloadAttachment(m)),
                  child: Container(
                    padding: const EdgeInsets.all(5),
                    decoration: BoxDecoration(
                      color: barSurface,
                      borderRadius: BorderRadius.circular(6),
                      border: Border.all(color: Colors.white12),
                    ),
                    child: const Icon(
                      Icons.download,
                      size: 14,
                      color: Colors.white54,
                    ),
                  ),
                ),
              ),
            ],
          ),
        ],
      ),
    );
  }

  Widget _attachmentThumbnail(ChatEntry m, String path) {
    return LayoutBuilder(
      builder: (context, constraints) {
        final width = math.min(260.0, math.max(80.0, constraints.maxWidth));
        return InkWell(
          borderRadius: BorderRadius.circular(8),
          onTap: () => unawaited(_openAttachment(m)),
          child: ClipRRect(
            borderRadius: BorderRadius.circular(8),
            child: Container(
              width: width,
              height: 160,
              color: Colors.black,
              alignment: Alignment.center,
              child: Image.file(
                File(path),
                fit: BoxFit.contain,
                errorBuilder: (_, _, _) => const Icon(
                  Icons.broken_image_outlined,
                  color: Colors.white38,
                  size: 32,
                ),
              ),
            ),
          ),
        );
      },
    );
  }

  /// Make an attachment available on disk. `auto` is the arrival path and
  /// lets the Rust side apply the saved threshold; pressing passes false
  /// to fetch it whatever the size. Concurrent callers share one request.
  Future<String?> _ensureAttachment(ChatEntry m, {required bool auto}) async {
    final session = _session;
    if (session == null || m.attachmentId == BigInt.zero) return null;
    final id = m.attachmentId;
    final stored = _attachmentPaths[id];
    if (stored != null) {
      if (File(stored).existsSync()) return stored;
      _attachmentPaths.remove(id);
    }
    final pending = _attachmentRequests[id];
    if (pending != null) {
      final path = await pending;
      if (path != null) return path;
      if (auto) return null;
    }
    if (!mounted || _session?.sessionId != session.sessionId) return null;
    final future = _fetchAttachment(m, session.sessionId, auto);
    _attachmentRequests[id] = future;
    if (mounted) setState(() {});
    try {
      final path = await future;
      if (path != null && mounted && _session?.sessionId == session.sessionId) {
        setState(() => _attachmentPaths[id] = path);
      }
      return path;
    } finally {
      if (identical(_attachmentRequests[id], future)) {
        _attachmentRequests.remove(id);
        if (mounted) setState(() {});
      }
    }
  }

  Future<String?> _fetchAttachment(
    ChatEntry m,
    int sessionId,
    bool auto,
  ) async {
    try {
      return await blob_api.fetchChatFile(
        sessionId: sessionId,
        fileId: m.attachmentId,
        fileName: m.attachmentName,
        size: m.attachmentSize,
        auto: auto,
      );
    } catch (e) {
      debugPrint(
        'attachment ${auto ? 'auto-download' : 'download'} '
        '${m.attachmentName}: $e',
      );
      if (!auto && mounted) {
        ScaffoldMessenger.of(context)
            .showSnackBar(SnackBar(content: Text('Download failed: $e')));
      }
      return null;
    }
  }

  void _autoDownloadAttachments(Iterable<ChatEntry> rows) {
    if (_session == null) return;
    for (final m in rows) {
      if (m.attachmentId == BigInt.zero) continue;
      if (!attachmentUnderAutoDownloadLimit(
        _settings.autoDownloadMaxMb,
        m.attachmentSize,
      )) {
        continue;
      }
      if (_attachmentPaths.containsKey(m.attachmentId)) continue;
      unawaited(_ensureAttachment(m, auto: true));
    }
  }

  Future<void> _openAttachment(ChatEntry m) async {
    final id = m.attachmentId;
    if (!_attachmentOpening.add(id)) return;
    try {
      final path = await _ensureAttachment(m, auto: false);
      if (path == null || !mounted) return;
      if (isImageAttachment(m.attachmentMime, m.attachmentName)) {
        await showAttachmentViewer(
          context,
          name: m.attachmentName,
          mime: m.attachmentMime,
          sizeLabel: fileSizeLabel(m.attachmentSize.toInt()),
          path: path,
          onSaveCopy: () => _saveAttachmentCopy(m, path),
          onOpenExternal: () => _openAttachmentExternally(m, path),
        );
      } else {
        await _openAttachmentExternally(m, path);
      }
    } finally {
      _attachmentOpening.remove(id);
    }
  }

  Future<void> _openAttachmentExternally(ChatEntry m, String path) async {
    final opened = await openExternalFile(path, mime: m.attachmentMime);
    if (opened || !mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(
        content: Text('Saved to $path — no app could open ${m.attachmentName}'),
      ),
    );
  }

  Future<void> _saveAttachmentCopy(ChatEntry m, String cachedPath) async {
    final location = await getSaveLocation(suggestedName: m.attachmentName);
    if (location == null || !mounted) return;
    try {
      await File(cachedPath).copy(location.path);
      if (!mounted) return;
      setState(() => _status = 'saved ${m.attachmentName}');
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            'Saved ${m.attachmentName} '
            '(${fileSizeLabel(m.attachmentSize.toInt())})',
          ),
        ),
      );
    } catch (e) {
      if (!mounted) return;
      ScaffoldMessenger.of(context)
          .showSnackBar(SnackBar(content: Text('Save failed: $e')));
    }
  }

  Future<void> _downloadAttachment(ChatEntry m) async {
    final session = _session;
    if (session == null) return;
    final location = await getSaveLocation(suggestedName: m.attachmentName);
    if (location == null || !mounted) return;
    try {
      final bytes = await blob_api.downloadChatFile(
        sessionId: session.sessionId,
        fileId: m.attachmentId,
        path: location.path,
      );
      if (mounted) {
        setState(() => _status = 'saved ${m.attachmentName}');
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(
            content: Text(
              'Saved ${m.attachmentName} (${fileSizeLabel(bytes.toInt())})',
            ),
          ),
        );
      }
    } catch (e) {
      if (mounted) {
        ScaffoldMessenger.of(context)
            .showSnackBar(SnackBar(content: Text('Download failed: $e')));
      }
    }
  }

  /// Pick one file and upload it into the joined channel. The server
  /// echoes a normal chat row with the attachment metadata; the caption
  /// is whatever is typed in the composer.
  Future<void> _attachFile() async {
    final session = _session;
    final channel = _joinedChannelId;
    if (session == null || channel == null) return;
    final XFile? file;
    try {
      file = await openFile();
    } catch (e) {
      if (mounted) setState(() => _status = 'file picker failed: $e');
      return;
    }
    if (file == null) return;
    setState(() => _status = 'uploading ${file!.name}…');
    try {
      await blob_api.uploadChatFile(
        sessionId: session.sessionId,
        channelId: channel,
        path: file.path,
        caption: _chatInput.text.trim(),
      );
      _chatInput.clear();
      if (mounted) setState(() => _status = 'uploaded ${file!.name}');
    } catch (e) {
      if (mounted) {
        setState(() => _status = 'upload failed: $e');
        ScaffoldMessenger.of(context)
            .showSnackBar(SnackBar(content: Text('Upload failed: $e')));
      }
    }
  }

  String _nameOf(int userId) => _usernames[userId] ?? 'user $userId';

  /// A share card's label: the announced account name, never the raw
  /// media id that happens to be the map key.
  String _shareName(int mediaId) {
    final account = _shareAccount[mediaId];
    if (account == null) return 'user $mediaId';
    return _nameOf(account);
  }

  /// The media id of one of this account's live shares, if any. The roster
  /// controls are account-scoped while the share maps are keyed by device
  /// media id.
  int? _shareMediaIdForAccount(int userId) {
    for (final mediaId in _videos.keys) {
      if (_shareAccount[mediaId] == userId) return mediaId;
    }
    return null;
  }

  /// Display name for the connected account: presence is the authority
  /// once it arrives, the login field before that.
  String get _ownName {
    final id = _session?.userId;
    if (id == null) return '';
    return _usernames[id] ?? (_user.text.isEmpty ? 'user $id' : _user.text);
  }

  /// Users in voice channel [channelId], in a stable order (self first,
  /// then alphabetical — the roster should not jump around on refresh).
  List<int> _membersOf(BigInt channelId) {
    final ids = [
      for (final e in _voiceChannel.entries)
        if (e.value == channelId) e.key,
    ];
    ids.sort((a, b) {
      if (a == _session?.userId) return -1;
      if (b == _session?.userId) return 1;
      return _nameOf(a).toLowerCase().compareTo(_nameOf(b).toLowerCase());
    });
    return ids;
  }

  @override
  Widget build(BuildContext context) {
    return PopScope(
      canPop: false,
      onPopInvokedWithResult: (didPop, _) {
        if (didPop) return;
        // Back leaves fullscreen first. Anywhere else it MINIMIZES the
        // app instead of killing the call/share: Android would otherwise
        // finish the activity and tear down a running capture.
        final fs = _fullscreenView();
        if (fs != null) {
          _exitFullscreen();
          return;
        }
        if (AndroidPlatform.supported) {
          unawaited(AndroidPlatform.moveTaskToBack());
        }
      },
      child: _buildPage(context),
    );
  }

  Widget _buildPage(BuildContext context) {
    final theme = Theme.of(context);
    // Fullscreen is its own page, not a layer over the session view: no
    // app bar, no floating share/HW bar, no padding, no window toolbar.
    // The GTK window is in real fullscreen behind it.
    final fs = _fullscreenView();
    if (fs != null) {
      return Scaffold(
        backgroundColor: Colors.black,
        body: FullscreenShare(
          title: fs.title,
          textureId: fs.textureId,
          width: fs.width,
          height: fs.height,
          aspectRatio: fs.aspectRatio,
          onExit: _exitFullscreen,
          // Our own share has no watch state to stop — the window is
          // showing the preview, not somebody else's stream.
          onStopWatching: fs.own
              ? null
              : () {
                  _exitFullscreen();
                  _unwatch(fs.userId);
                },
          onStopSharing: fs.own ? _stopShare : null,
        ),
      );
    }
    final narrow = MediaQuery.sizeOf(context).width < 700;
    return Stack(
      children: [
        Scaffold(
          appBar: AppBar(
            title: const Text('Parley'),
            actions: [
              if (_session != null && _session!.role != 'user')
                IconButton(
                  tooltip: 'Server management',
                  icon: const Icon(
                    Icons.admin_panel_settings_outlined,
                    size: 20,
                  ),
                  onPressed: _openManage,
                ),
              if (_session != null)
                IconButton(
                  tooltip: 'Profile',
                  icon: const Icon(Icons.account_circle_outlined, size: 20),
                  onPressed: _openProfile,
                ),
              IconButton(
                tooltip: 'Settings',
                icon: const Icon(Icons.settings_outlined, size: 20),
                onPressed: _openSettings,
              ),
              if (_session != null) ...[
                if (!narrow)
                  Text(
                    '$_ownName · id ${_session!.userId}',
                    style: const TextStyle(color: Colors.white70, fontSize: 13),
                  ),
                IconButton(
                  tooltip: 'Disconnect',
                  icon: const Icon(Icons.logout, size: 20),
                  onPressed: _disconnect,
                ),
                const SizedBox(width: 8),
              ],
            ],
          ),
          body: Stack(
            children: [
              if (_session == null)
                LoginView(
                  server: _server,
                  user: _user,
                  password: _password,
                  connecting: _connecting,
                  status: _status,
                  onConnect: () => _connect(),
                  reconnectLabel: _saved == null
                      ? null
                      : 'Reconnect as ${_saved!.user}',
                  onReconnect: _saved == null
                      ? null
                      : () => _connect(token: _saved!.token),
                )
              else
                _sessionView(theme),
            ],
          ),
          floatingActionButton: _session == null ? null : _actionBar(theme),
          floatingActionButtonLocation:
              FloatingActionButtonLocation.centerFloat,
        ),
        // The native title bar is gone; this is the replacement. It is
        // drawn over the app bar only while the pointer is at the top.
        const WindowToolbar(),
      ],
    );
  }

  // --- connected layout: channels on the left, screens + chat on the
  // right. The channel column is as wide as its longest name needs (see
  // [_channelPanelWidth]) so the rest of the window is screens and chat.

  Widget _sessionView(ThemeData theme) {
    final mobile = MediaQuery.sizeOf(context).width < 760;
    final content = Padding(
      // Bottom room for the floating share/mute bar.
      padding: EdgeInsets.fromLTRB(16, 12, 16, mobile ? 72 : 80),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          if (!mobile || _mobileDetailsVisible) ...[
            _connectionStrip(theme),
            const SizedBox(height: 12),
          ],
          Expanded(
            child: LayoutBuilder(
              builder: (context, c) {
                if (c.maxWidth < 760) {
                  // Phone layout: channels own the height while the
                  // chat is collapsed. An open chat shares the height
                  // with the channels, and the share picture yields to
                  // the keyboard so the composer can never overflow.
                  final keyboardOpen =
                      MediaQuery.viewInsetsOf(context).bottom > 0;
                  final tiles = keyboardOpen
                      ? const <ScreenTile>[]
                      : _screenTiles();
                  final screenHeight = tiles.isEmpty
                      ? 0.0
                      : math.min(180.0, c.maxHeight * 0.28);
                  return Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      Expanded(
                        flex: _mobileChatExpanded ? 6 : 1,
                        child: _channelsPanel(theme, pullToReveal: true),
                      ),
                      if (tiles.isNotEmpty) ...[
                        const SizedBox(height: 10),
                        _screensPanel(theme, c.maxWidth, screenHeight),
                      ],
                      const SizedBox(height: 10),
                      if (_mobileChatExpanded)
                        Expanded(
                          flex: 5,
                          child: _chatPanel(
                            theme,
                            collapsible: true,
                            collapsed: false,
                          ),
                        )
                      else
                        SizedBox(
                          height: _mobileChatDockHeight,
                          child: _chatPanel(
                            theme,
                            collapsible: true,
                            collapsed: true,
                          ),
                        ),
                    ],
                  );
                }
                final channels = _channelPanelWidth(theme, c.maxWidth);
                return Row(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    SizedBox(
                      key: const ValueKey('channels-column'),
                      width: channels,
                      child: _channelsPanel(theme),
                    ),
                    const SizedBox(width: 16),
                    Expanded(child: _rightPane(theme)),
                  ],
                );
              },
            ),
          ),
        ],
      ),
    );
    if (!mobile) return content;
    return NotificationListener<ScrollNotification>(
      onNotification: _onMobileOverscroll,
      child: content,
    );
  }

  static const double _mobileChatDockHeight = 54;

  /// Pull down deliberately far at the top to reveal the connection line.
  /// Hiding is the opposite: the first upward movement folds it away, so
  /// putting the strip back is never a second long gesture. The sign of the
  /// drag comes from the pointer, so this does not depend on the platform's
  /// overscroll sign convention.
  static const double _mobileDetailsRevealPull = 420;

  bool _onMobileOverscroll(ScrollNotification n) {
    if (n is ScrollEndNotification) {
      _mobileDetailsPull = 0;
      return false;
    }
    if (n.metrics.axis != Axis.vertical) return false;
    // Once the strip is open, the first upward movement hides it even if
    // the channel list is not at the top. Requiring a second overscroll
    // would make the gesture feel stuck after the layout shift that
    // revealed the strip.
    if (_mobileDetailsVisible && n is ScrollUpdateNotification) {
      final delta = n.dragDetails?.delta.dy;
      if (delta == null || delta == 0) return false;
      if (delta < 0) {
        _mobileDetailsPull = 0;
        setState(() => _mobileDetailsVisible = false);
      } else {
        _mobileDetailsPull = 0;
      }
      return false;
    }
    if (n is! OverscrollNotification) return false;
    if (n.metrics.extentBefore > 0) {
      _mobileDetailsPull = 0;
      return false;
    }
    final delta = n.dragDetails?.delta.dy;
    if (delta == null || delta == 0) return false;
    // Down is +, up is -. The reveal threshold is deliberately long: the
    // strip is a diagnostic, not something that should flash while
    // browsing. Hiding is immediate, not thresholded.
    if (_mobileDetailsVisible) {
      if (delta < 0) {
        _mobileDetailsPull = 0;
        setState(() => _mobileDetailsVisible = false);
      } else {
        _mobileDetailsPull = 0;
      }
    } else {
      if (delta > 0) {
        _mobileDetailsPull += delta;
        if (_mobileDetailsPull >= _mobileDetailsRevealPull) {
          setState(() {
            _mobileDetailsVisible = true;
            _mobileDetailsPull = 0;
          });
        }
      } else {
        _mobileDetailsPull = 0;
      }
    }
    return false;
  }

  /// A share section sized for the phone's fixed strip above the chat.
  Widget _screensPanel(ThemeData theme, double width, double availableHeight) {
    final tiles = _screenTiles();
    if (tiles.isEmpty) return const SizedBox.shrink();
    final ids = {for (final t in tiles) t.userId};
    final open = [
      for (final id in _watched)
        if (ids.contains(id)) id,
    ];
    final height = ScreensPanel.heightFor(
      tileCount: tiles.length,
      openCount: open.length,
      width: width,
      availableHeight: availableHeight,
    );
    return SizedBox(
      height: height,
      child: ScreensPanel(
        tiles: tiles,
        open: open,
        onWatch: _watch,
        onClose: _unwatch,
        onFullscreen: _enterFullscreen,
        onPreviewEnabled: _setPreviewEnabled,
        onVolume: _applyShareVolumeForMedia,
      ),
    );
  }

  /// The width the channel column needs: the longest name it will ever
  /// print, plus the chrome every row carries (icon, Join button,
  /// padding). Clamped so a long username cannot eat the screens area,
  /// and floored so the panel stays legible.
  ///
  /// The floor is deliberately generous — the roster is the one list a
  /// user reads to know who is in voice, and the same column holds the
  /// channel cards — so between a narrow measured width and a roomy one
  /// the panel takes the roomy one.
  double _channelPanelWidth(ThemeData theme, double available) {
    var needed = 0.0;
    void measure(String text, TextStyle style, double chrome) {
      final painter = TextPainter(
        text: TextSpan(text: text, style: style),
        maxLines: 1,
        textDirection: TextDirection.ltr,
      )..layout();
      needed = math.max(needed, painter.width + chrome);
      painter.dispose();
    }

    // Header: "Channels" + "N online".
    measure(
      'Channels',
      theme.textTheme.titleMedium ?? const TextStyle(fontSize: 16),
      90.0,
    );
    // A channel row: card padding (10+6), icon 18 + gap 8, the trailing
    // Join/Leave button 64 + gap.
    const channelChrome = 10.0 + 6 + 18 + 8 + 64 + 8;
    for (final c in _channels) {
      measure(
        c.name,
        const TextStyle(fontSize: 15, fontWeight: FontWeight.w600),
        channelChrome,
      );
    }
    // A roster row: padding 24, icon 15 + gap 9, the volume label 34,
    // plus breathing room so the longest name is not flush against the
    // edge (the speaker list is the one place a long handle must stay
    // readable).
    // 24 card padding + 28 avatar column + 15 mic icon + 9 + 34 + 12.
    const rowChrome = 24.0 + 28 + 15 + 9 + 34 + 12;
    for (final u in _presence) {
      final name = u.userId == _session?.userId
          ? '${_nameOf(u.userId)} (you)'
          : _nameOf(u.userId);
      measure(name, const TextStyle(fontSize: 13), rowChrome);
    }
    // The idle card's title has only its own icon as chrome.
    measure('Online, not in a channel', const TextStyle(fontSize: 13), 46.0);
    final (lower, upper) = channelPanelBounds(available);
    return needed.clamp(lower, upper);
  }

  /// The right-hand split: the screens area (sized to its content) on
  /// top, the chat below it. With no screens the chat owns the pane.
  Widget _rightPane(ThemeData theme) {
    return LayoutBuilder(
      builder: (context, c) {
        final tiles = _screenTiles();
        if (tiles.isEmpty) return _chatPanel(theme);
        final ids = {for (final t in tiles) t.userId};
        final open = [
          for (final id in _watched)
            if (ids.contains(id)) id,
        ];
        final height = ScreensPanel.heightFor(
          tileCount: tiles.length,
          openCount: open.length,
          width: c.maxWidth,
          availableHeight: c.maxHeight,
        );
        return Column(
          children: [
            SizedBox(
              height: height,
              child: ScreensPanel(
                tiles: tiles,
                open: open,
                onWatch: _watch,
                onClose: _unwatch,
                onFullscreen: _enterFullscreen,
                onPreviewEnabled: _setPreviewEnabled,
                onVolume: _applyShareVolumeForMedia,
              ),
            ),
            const SizedBox(height: 12),
            Expanded(child: _chatPanel(theme)),
          ],
        );
      },
    );
  }

  Widget _connectionStrip(ThemeData theme) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Row(
          children: [
            Icon(
              _voiceUp && !_micMuted ? Icons.mic : Icons.mic_off,
              size: 16,
              color: _voiceUp && !_micMuted ? accentSoft : Colors.white38,
            ),
            const SizedBox(width: 8),
            Expanded(
              child: Text(
                _status,
                style: const TextStyle(color: Colors.white70, fontSize: 13),
              ),
            ),
            if (_sharing)
              const Pill(text: 'sharing', color: Colors.greenAccent),
          ],
        ),
        const SizedBox(height: 4),
        SelectableText(
          'fingerprint: ${_session!.fingerprint}',
          style: const TextStyle(
            color: Colors.white38,
            fontSize: 11,
            fontFamily: 'monospace',
          ),
        ),
      ],
    );
  }

  // --- channels: one card per channel, with its live roster. The
  // column fills the left pane and scrolls on its own.

  Widget _channelsPanel(ThemeData theme, {bool pullToReveal = false}) {
    final idle = [
      for (final u in _presence)
        if (!_voiceChannel.containsKey(u.userId)) u.userId,
    ];
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Row(
          children: [
            Text('Channels', style: theme.textTheme.titleMedium),
            const SizedBox(width: 8),
            Text(
              '${_presence.length} online',
              style: const TextStyle(color: Colors.white38, fontSize: 12),
            ),
          ],
        ),
        const SizedBox(height: 8),
        Expanded(
          child: ListView(
            // Keep the pull gesture available even when the list is
            // shorter than the pane: it is how the connection strip is
            // revealed on a phone. Desktop keeps its normal physics.
            physics: pullToReveal
                ? const AlwaysScrollableScrollPhysics()
                : null,
            children: [
              for (final c in _channels) _channelCard(theme, c),
              if (idle.isNotEmpty) _idleCard(theme, idle),
            ],
          ),
        ),
      ],
    );
  }

  Widget _channelCard(ThemeData theme, ChannelInfo c) {
    final joined = _joinedChannelId == c.id;
    final members = _membersOf(c.id);
    final accent = theme.colorScheme.primary;
    return Container(
      margin: const EdgeInsets.only(bottom: 8),
      padding: const EdgeInsets.fromLTRB(10, 6, 6, 8),
      decoration: BoxDecoration(
        color: joined
            ? accent.withValues(alpha: 0.16)
            : Colors.white.withValues(alpha: 0.04),
        borderRadius: BorderRadius.circular(10),
        border: Border.all(
          color: joined ? accent : Colors.white.withValues(alpha: 0.10),
        ),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Row(
            children: [
              Icon(
                joined
                    ? Icons.graphic_eq
                    : (c.mode == 'music' ? Icons.music_note : Icons.mic),
                size: 18,
                color: joined ? accent : Colors.white54,
              ),
              const SizedBox(width: 8),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      c.name,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(
                        fontWeight: FontWeight.w600,
                        fontSize: 15,
                      ),
                    ),
                    Text(
                      members.isEmpty
                          ? 'voice empty'
                          : '${members.length} in voice',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(
                        color: Colors.white38,
                        fontSize: 12,
                      ),
                    ),
                  ],
                ),
              ),
              joined
                  ? _joinButton('Leave', _leaveChannel)
                  : _joinButton('Join', () => _joinChannel(c)),
            ],
          ),
          // Speakers are a VERTICAL list: one row per person, so a long
          // roster grows downwards and names never get squeezed into a
          // chip that wraps mid-name.
          for (final id in members) _memberRow(id),
        ],
      ),
    );
  }

  Widget _joinButton(String label, VoidCallback onPressed) {
    return TextButton(
      onPressed: onPressed,
      style: TextButton.styleFrom(
        minimumSize: const Size(64, 32),
        padding: const EdgeInsets.symmetric(horizontal: 8),
        tapTargetSize: MaterialTapTargetSize.shrinkWrap,
        visualDensity: VisualDensity.compact,
      ),
      child: Text(label),
    );
  }

  Widget _idleCard(ThemeData theme, List<int> ids) {
    return Container(
      margin: const EdgeInsets.only(bottom: 8),
      padding: const EdgeInsets.fromLTRB(10, 8, 6, 8),
      decoration: BoxDecoration(
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: Colors.white.withValues(alpha: 0.06)),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          const Row(
            children: [
              Icon(Icons.people_outline, size: 18, color: Colors.white38),
              SizedBox(width: 8),
              Expanded(
                child: Text(
                  'Online, not in a channel',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(color: Colors.white54, fontSize: 13),
                ),
              ),
            ],
          ),
          for (final id in ids) _memberRow(id, idle: true),
        ],
      ),
    );
  }

  /// A cached picture in a circle, or the name's initial as a fallback.
  /// Presence announces a revision first; the bytes arrive a moment later.
  Widget _avatar(int userId, {double size = 22}) {
    final bytes = _avatars[userId];
    if (bytes != null) {
      return CircleAvatar(
        radius: size / 2,
        backgroundImage: MemoryImage(bytes),
      );
    }
    final name = _nameOf(userId);
    return CircleAvatar(
      radius: size / 2,
      backgroundColor: barSurface,
      child: Text(
        name.isEmpty ? '?' : name[0].toUpperCase(),
        style: TextStyle(fontSize: size * 0.46, color: Colors.white70),
      ),
    );
  }

  /// One roster row. It lights up while that person is actually making
  /// sound (local peak meter, not a flag), shows a muted mic when they say
  /// they are muted, and opens the volume dialog on click.
  /// A compact phone/desktop hint beside a roster name. Presence is one
  /// row per account; these are the live devices behind it.
  Widget _deviceBadges(int userId) {
    final entry = _presence.where((u) => u.userId == userId).firstOrNull;
    if (entry == null || entry.devices.isEmpty) return const SizedBox.shrink();
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        for (final kind in entry.devices.take(3))
          Padding(
            padding: const EdgeInsets.only(left: 4),
            child: Tooltip(
              message: kind == 'mobile' ? 'phone' : 'desktop',
              child: Icon(
                kind == 'mobile'
                    ? Icons.phone_android
                    : Icons.desktop_windows_outlined,
                size: 13,
                color: Colors.white38,
              ),
            ),
          ),
      ],
    );
  }

  Widget _memberRow(int userId, {bool idle = false}) {
    final self = userId == _session?.userId;
    final level = self ? _selfLevel : (_levels[userId] ?? 0.0);
    final speaking = !idle && level > 0.05;
    final muted = _mutedUsers.contains(userId);
    final volume = _volume[userId] ?? 1.0;
    final name = self ? '${_nameOf(userId)} (you)' : _nameOf(userId);
    // Away text is channel-time news (SetStatus): the presence-only idle
    // rows never have one to show.
    final away = idle ? null : _statuses[userId];
    final hot = speaking
        ? accentSoft
        : (self ? accentSoft : Colors.greenAccent);
    // Your own volume is not a thing the mix can apply (your voice never
    // comes back to you); only other people's rows open the dialog.
    final adjustable = !idle && !self;
    final row = Tooltip(
      message: self
          ? name
          : (adjustable
                ? '$name · click for volume / poke'
                : '$name · click to poke'),
      child: InkWell(
        borderRadius: BorderRadius.circular(6),
        onTap: self ? null : () => _showUserDialog(userId, idle: idle),
        child: AnimatedContainer(
          duration: const Duration(milliseconds: 110),
          margin: const EdgeInsets.only(top: 4),
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 6),
          decoration: BoxDecoration(
            color: speaking
                ? accent.withValues(alpha: 0.30)
                : Colors.white.withValues(alpha: 0.05),
            borderRadius: BorderRadius.circular(6),
            border: Border.all(
              color: speaking
                  ? accentSoft
                  : Colors.white.withValues(alpha: 0.05),
            ),
            boxShadow: speaking
                ? [
                    BoxShadow(
                      color: accentSoft.withValues(alpha: 0.45),
                      blurRadius: 9,
                      spreadRadius: 1,
                    ),
                  ]
                : const [],
          ),
          child: Row(
            children: [
              _avatar(userId, size: 22),
              const SizedBox(width: 6),
              if (idle)
                Container(
                  width: 6,
                  height: 6,
                  margin: const EdgeInsets.only(left: 3, right: 4),
                  decoration: const BoxDecoration(
                    shape: BoxShape.circle,
                    color: Colors.white24,
                  ),
                )
              else
                Icon(
                  muted
                      ? Icons.mic_off
                      : (speaking ? Icons.graphic_eq : Icons.mic_none),
                  size: 15,
                  color: muted ? Colors.white38 : hot,
                ),
              const SizedBox(width: 9),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Row(
                      children: [
                        Flexible(
                          child: Text(
                            name,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: const TextStyle(fontSize: 13),
                          ),
                        ),
                        _deviceBadges(userId),
                      ],
                    ),
                    if (away != null)
                      Text(
                        away,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: const TextStyle(
                          fontSize: 11,
                          fontStyle: FontStyle.italic,
                          color: Color(0xFFFFB74D),
                        ),
                      ),
                  ],
                ),
              ),
              if (volume != 1.0)
                Text(
                  '${(volume * 100).round()}%',
                  style: const TextStyle(
                    fontSize: 11,
                    color: Colors.white54,
                    fontFamily: 'monospace',
                  ),
                ),
            ],
          ),
        ),
      ),
    );
    if (!adjustable) return row;
    // Wheel over a member trims their voice without opening the dialog.
    // The same 0..2 clamp as the slider, in 5% steps.
    //
    // Two input paths land here: a mouse wheel is one ~53px scroll event
    // per notch, while a touchpad is either a stream of tiny scroll
    // events or a pan/zoom sequence. All of them accumulate into one
    // per-user distance, so a two-finger swipe nudges the level instead
    // of slamming it to 0% or 200%.
    return Listener(
      onPointerSignal: (event) {
        if (event is! PointerScrollEvent) return;
        // Claim the event: the roster sits in a ListView, and a wheel
        // notch that trims a level must not also scroll the list out
        // from under the pointer.
        GestureBinding.instance.pointerSignalResolver.register(event, (_) {
          _scrollVolume(userId, volume, event.scrollDelta.dy);
        });
      },
      onPointerPanZoomUpdate: (event) {
        _scrollVolume(userId, volume, event.panDelta.dy);
      },
      child: RawGestureDetector(
        // Pan/zoom is also a scroll for the list underneath. Claiming the
        // sequence here means a two-finger swipe over a name trims that
        // user without moving the roster; touch and mouse drags are left
        // alone (see _PanZoomClaim).
        gestures: <Type, GestureRecognizerFactory>{
          _PanZoomClaim: GestureRecognizerFactoryWithHandlers<_PanZoomClaim>(
            () => _PanZoomClaim(debugOwner: this),
            (_) {},
          ),
        },
        child: row,
      ),
    );
  }

  // --- chat

  Widget _chatPanel(
    ThemeData theme, {
    bool collapsible = false,
    bool collapsed = false,
  }) {
    final joinedName = _joinedChannelId == null
        ? null
        : _channels
              .where((c) => c.id == _joinedChannelId)
              .map((c) => c.name)
              .firstOrNull;
    final title = joinedName == null ? 'Chat' : 'Chat · $joinedName';
    final header = collapsible
        ? InkWell(
            borderRadius: BorderRadius.circular(10),
            onTap: () =>
                setState(() => _mobileChatExpanded = !_mobileChatExpanded),
            child: Padding(
              padding: const EdgeInsets.fromLTRB(12, 6, 6, 6),
              child: Row(
                children: [
                  Expanded(
                    child: Text(
                      title,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: theme.textTheme.titleSmall,
                    ),
                  ),
                  Tooltip(
                    message: collapsed ? 'Show chat' : 'Hide chat',
                    child: Icon(
                      collapsed ? Icons.expand_less : Icons.expand_more,
                      size: 20,
                      color: Colors.white54,
                    ),
                  ),
                ],
              ),
            ),
          )
        : Padding(
            padding: const EdgeInsets.fromLTRB(12, 10, 12, 6),
            child: Text(title, style: theme.textTheme.titleSmall),
          );
    return Container(
      decoration: BoxDecoration(
        border: Border.all(color: Colors.white24),
        borderRadius: BorderRadius.circular(10),
      ),
      child: collapsed
          ? header
          : Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                header,
                const Divider(height: 1),
                Expanded(
                  child: _joinedChannelId == null
                      ? const Center(
                          child: Text(
                            'Join a channel to chat.',
                            style: TextStyle(color: Colors.white38),
                          ),
                        )
                      : SelectionArea(
                          child: ListView.builder(
                            controller: _chatScroll,
                            padding: const EdgeInsets.all(10),
                            itemCount: _chat.length,
                            itemBuilder: (_, i) {
                              final m = _chat[i];
                              final own = m.userId == _session!.userId;
                              return Padding(
                                padding: const EdgeInsets.symmetric(
                                  vertical: 2,
                                ),
                                child: Row(
                                  crossAxisAlignment: CrossAxisAlignment.start,
                                  children: [
                                    Padding(
                                      padding: const EdgeInsets.only(top: 1),
                                      child: _avatar(m.userId, size: 20),
                                    ),
                                    const SizedBox(width: 6),
                                    if (m.pinned)
                                      const Padding(
                                        padding: EdgeInsets.only(
                                          top: 3,
                                          right: 4,
                                        ),
                                        child: Tooltip(
                                          message: 'Pinned — kept after 24 h',
                                          child: Icon(
                                            Icons.push_pin,
                                            size: 13,
                                            color: accentSoft,
                                          ),
                                        ),
                                      ),
                                    Expanded(
                                      child: Column(
                                        crossAxisAlignment:
                                            CrossAxisAlignment.start,
                                        children: [
                                          Text.rich(
                                            TextSpan(
                                              style: const TextStyle(
                                                fontSize: 13,
                                              ),
                                              children: [
                                                TextSpan(
                                                  text: '${m.username} ',
                                                  style: TextStyle(
                                                    color: own
                                                        ? accentSoft
                                                        : Colors.white70,
                                                    fontWeight: FontWeight.bold,
                                                  ),
                                                ),
                                                TextSpan(
                                                  text:
                                                      '${chatStamp(DateTime.fromMillisecondsSinceEpoch(m.timestampMs.toInt()))}  ',
                                                  style: const TextStyle(
                                                    color: Colors.white38,
                                                    fontSize: 11,
                                                  ),
                                                ),
                                                TextSpan(
                                                  text: m.text,
                                                  style: const TextStyle(
                                                    color: Colors.white,
                                                  ),
                                                ),
                                              ],
                                            ),
                                          ),
                                          if (m.attachmentId != BigInt.zero)
                                            _attachmentChip(m),
                                        ],
                                      ),
                                    ),
                                    IconButton(
                                      onPressed: () => _togglePin(m),
                                      tooltip: m.pinned
                                          ? 'Unpin (it will expire again)'
                                          : 'Pin — keep after 24 h',
                                      visualDensity: VisualDensity.compact,
                                      padding: EdgeInsets.zero,
                                      constraints: const BoxConstraints(
                                        minWidth: 26,
                                        minHeight: 26,
                                      ),
                                      icon: Icon(
                                        m.pinned
                                            ? Icons.push_pin
                                            : Icons.push_pin_outlined,
                                        size: 14,
                                        color: Colors.white38,
                                      ),
                                    ),
                                  ],
                                ),
                              );
                            },
                          ),
                        ),
                ),
                if (_joinedChannelId != null) ...[
                  const Divider(height: 1),
                  Padding(
                    padding: const EdgeInsets.all(8),
                    child: Row(
                      children: [
                        Expanded(
                          child: TextField(
                            controller: _chatInput,
                            onSubmitted: (_) => _sendChat(),
                            decoration: const InputDecoration(
                              labelText: 'Message',
                              isDense: true,
                              border: OutlineInputBorder(),
                            ),
                          ),
                        ),
                        IconButton(
                          onPressed: _attachFile,
                          tooltip: 'Attach a file',
                          icon: const Icon(Icons.attach_file, size: 20),
                        ),
                        const SizedBox(width: 4),
                        ElevatedButton(
                          onPressed: _sendChat,
                          child: const Text('Send'),
                        ),
                      ],
                    ),
                  ),
                ],
              ],
            ),
    );
  }

  // --- screens: the 16:9 grid and its open/strip states live in
  // widgets/screens_panel.dart (layout math and interactions are
  // widget-tested there); this is just the session state behind it.

  /// Everyone who has a screen to show: ourselves while sharing, then
  /// the other sharers alphabetically (a stable order — cards must not
  /// jump around on refresh).
  List<int> _screenIds() {
    final own = _session?.mediaId;
    final me = _session?.userId;
    final ids = [
      for (final id in _videos.keys)
        if (id != own && _shareAccount[id] != me) id,
    ];
    ids.sort(
      (a, b) =>
          _shareName(a).toLowerCase().compareTo(_shareName(b).toLowerCase()),
    );
    if (_sharing && own != null) ids.insert(0, own);
    return ids;
  }

  /// The panel's model for every current share. Our own tile's picture
  /// is the capture preview; its size/rate are the ENCODER's negotiation
  /// (so a cap shows as the real thing), falling back to the preview's
  /// own dimensions before the first frame.
  List<ScreenTile> _screenTiles() {
    final tiles = <ScreenTile>[];
    final me = _session?.userId;
    for (final id in _screenIds()) {
      final own = id == _session?.mediaId;
      final v = own ? null : _videos[id];
      final stats = own ? _shareStats : null;
      final preview = own ? _preview : null;
      final showing = !own || _settings.showSharePreview;
      tiles.add(
        ScreenTile(
          userId: id,
          name: own ? '${_nameOf(me ?? 0)} (you)' : _shareName(id),
          own: own,
          textureId: showing ? (own ? preview?.textureId : v?.$1) : null,
          width: own
              ? (stats?.width.toInt() ?? preview?.width.toInt() ?? 0)
              : (v?.$2 ?? 0),
          height: own
              ? (stats?.height.toInt() ?? preview?.height.toInt() ?? 0)
              : (v?.$3 ?? 0),
          fps: own ? (stats?.fps.toInt() ?? 0) : (v?.$4 ?? 0),
          notice: !showing
              ? 'preview off'
              : (own && preview == null
                    ? (_previewError ?? 'waiting for the first frame\u2026')
                    : (own ? null : 'connecting\u2026')),
          previewEnabled: _settings.showSharePreview,
          volume: _shareVolume[_shareAccount[id] ?? id] ?? 1.0,
        ),
      );
    }
    return tiles;
  }

  /// Apply stored shortcut settings to the native side only when they
  /// changed, so returning from Settings does not re-open the desktop
  /// portal's shortcut dialog for the same bindings.
  Future<void> _applyShortcutsIfChanged() async {
    if (!shortcutsSupported) return;
    final s = _settings;
    final signature =
        '${s.shortcutToggleMute}|${s.shortcutToggleDeafen}|'
        '${s.shortcutToggleAfk}|${s.shortcutCloseStream}';
    if (signature == _appliedShortcuts) return;
    final previous = _appliedShortcuts;
    _appliedShortcuts = signature;
    final error = await applyGlobalShortcuts(s);
    if (error != null) {
      if (_appliedShortcuts == signature) _appliedShortcuts = previous;
      debugPrint('shortcuts: $error');
    }
  }

  /// Handle one activation from the portal stream (Linux) or the Win32
  /// runner. Shortcuts only act while the app has a live session; audio
  /// and AFK controls follow the same in-channel rule as the main bar.
  Future<void> _handleShortcut(String id) async {
    if (!mounted) return;
    final inVoice =
        _session != null && _joinedChannelId != null && !_connecting;
    switch (id) {
      case shortcutToggleMute:
        if (inVoice && !_outputMuted && _afkStatus == null) await _toggleMic();
      case shortcutToggleDeafen:
        if (inVoice) await _toggleHeadphones();
      case shortcutToggleAfk:
        if (inVoice) await _toggleAfkQuick();
      case shortcutCloseStream:
        if (_sharing) await _stopShare();
      default:
        break;
    }
    _scheduleTraySync();
  }

  /// Enter AFK (muted, default "Away" note) or leave it, without asking
  /// for a note: tray and shortcuts cannot show the dialog.
  Future<void> _toggleAfkQuick() async {
    if (_afkStatus != null) {
      await _exitAfk();
      return;
    }
    final session = _session;
    if (session == null || _joinedChannelId == null || _connecting) return;
    final me = session.userId;
    const text = 'Away';
    try {
      if (!_micMuted) {
        await setMicMuted(sessionId: session.sessionId, muted: true);
      }
      await setStatus(sessionId: session.sessionId, text: text);
    } catch (e) {
      if (mounted) setState(() => _status = 'away failed: $e');
      return;
    }
    if (!mounted) return;
    setState(() {
      _afkStatus = text;
      _micMuted = true;
      _selfLevel = 0;
      _mutedUsers.add(me);
      _status = 'away';
    });
    _scheduleTraySync();
  }

  /// Start a camera share directly from the tray (no options dialog) with
  /// the saved resolution/frame-rate caps. Video only, like the dialog's
  /// camera mode.
  Future<void> _startCameraShare() async {
    final session = _session;
    if (session == null ||
        _joinedChannelId == null ||
        _connecting ||
        _sharing ||
        !_cameraShareSupported) {
      return;
    }
    _shareIsCamera = true;
    _shareHeight = _settings.shareHeight;
    _shareFps = _settings.shareFps;
    _shareCameraOverlay = false;
    _shareAudioOn = false;
    _shareAudioKeys = {};
    _shareAudioKnown.clear();
    _shareAudioOffered.clear();
    _publishShareAudioState();
    try {
      await startScreenShare(
        sessionId: session.sessionId,
        maxHeight: _settings.shareHeight,
        maxFps: _settings.shareFps,
        shareAudio: false,
        audioPlayers: const [],
        camera: true,
        cameraOverlay: false,
      );
    } catch (e) {
      _clearShareSettings();
      _shareIsCamera = false;
      if (mounted) setState(() => _status = 'share failed: $e');
    }
    _scheduleTraySync();
  }

  /// Tray dashboard actions (Linux/Windows runner -> parley/tray).
  Future<void> _handleTrayAction(dynamic raw) async {
    if (!mounted || raw is! Map) return;
    final action = raw['action'];
    if (action is! String) return;
    final id = raw['id'];
    final connected = _session != null;
    final inVoice = connected && _joinedChannelId != null && !_connecting;
    switch (action) {
      case 'toggleMute':
        if (inVoice && !_outputMuted && _afkStatus == null) await _toggleMic();
      case 'toggleDeafen':
        if (inVoice) await _toggleHeadphones();
      case 'toggleAfk':
        if (inVoice) await _toggleAfkQuick();
      case 'shareScreen':
        if (inVoice && _screenShareSupported && !_sharing) {
          await _startShare();
        }
      case 'shareCamera':
        if (inVoice && _cameraShareSupported && !_sharing) {
          await _startCameraShare();
        }
      case 'manageStream':
        if (_sharing) await _manageShare();
      case 'stopShare':
        if (_sharing) await _stopShare();
      case 'joinChannel':
        if (connected && id is String) {
          for (final c in _channels) {
            if (c.id.toString() == id && c.id != _joinedChannelId) {
              await _joinChannel(c);
              break;
            }
          }
        }
      case 'leaveChannel':
        if (connected) await _leaveChannel();
      case 'poke':
        if (connected) {
          final userId = id is int ? id : int.tryParse('$id');
          if (userId != null) await _poke(userId);
        }
      default:
        break;
    }
    _scheduleTraySync();
  }

  Map<String, Object?> _buildTrayState() {
    final session = _session;
    final connected = session != null;
    final joined = _joinedChannelId;
    String joinedName = '';
    if (joined != null) {
      for (final c in _channels) {
        if (c.id == joined) {
          joinedName = c.name;
          break;
        }
      }
    }
    final status = !connected
        ? 'Not connected'
        : joined != null
        ? 'In ${joinedName.isEmpty ? 'a channel' : joinedName}'
              '${_ownName.isEmpty ? '' : ' as $_ownName'}'
        : 'Online as ${_ownName.isEmpty ? 'user' : _ownName}';
    final online = [..._presence]
      ..sort(
        (a, b) =>
            a.username.toLowerCase().compareTo(b.username.toLowerCase()),
      );
    String channelNameFor(int userId) {
      final id = _voiceChannel[userId];
      if (id == null) return '';
      for (final c in _channels) {
        if (c.id == id) return c.name;
      }
      return '';
    }

    return {
      'enabled': _settings.systemTray,
      'connected': connected,
      'inChannel': joined != null,
      'status': status,
      'username': connected ? _ownName : '',
      'micMuted': _micMuted,
      'deafened': _outputMuted,
      'afk': _afkStatus != null,
      'sharing': _sharing,
      'sharingCamera': _shareIsCamera,
      'canShareScreen': _screenShareSupported,
      'canShareCamera': _cameraShareSupported,
      'channels': [
        for (final c in _channels)
          {
            'id': c.id.toString(),
            'name': c.name,
            'current': c.id == joined,
          },
      ],
      'online': [
        for (final u in online)
          {
            'id': u.userId,
            'name': u.username,
            'self': u.userId == session?.userId,
            'channelId': _voiceChannel[u.userId]?.toString() ?? '',
            'channelName': channelNameFor(u.userId),
            'muted': _mutedUsers.contains(u.userId),
            'status': _statuses[u.userId] ?? '',
          },
      ],
    };
  }

  void _scheduleTraySync() {
    if (!traySupported) return;
    _trayTimer?.cancel();
    _trayTimer = Timer(const Duration(milliseconds: 60), () {
      if (!mounted) return;
      unawaited(setTrayState(_buildTrayState()));
    });
  }

  Future<void> _toggleMic() async {
    final sessionId = _session?.sessionId;
    if (sessionId == null) return;
    // Deafened is one state, not two independent switches: there is no
    // useful "mic on while I hear nothing" halfway point. The only way
    // out is undeafen, which restores both directions.
    if (_outputMuted) {
      await _toggleHeadphones();
      return;
    }
    final me = _session?.userId;
    final next = !_micMuted;
    try {
      await setMicMuted(sessionId: sessionId, muted: next);
    } catch (e) {
      if (mounted) setState(() => _status = 'mute failed: $e');
      return;
    }
    if (!mounted) return;
    setState(() {
      _micMuted = next;
      _selfLevel = 0;
      if (me != null) {
        if (next) {
          _mutedUsers.add(me);
        } else {
          _mutedUsers.remove(me);
        }
      }
      _status = next ? 'mic muted' : 'mic live';
    });
    _scheduleTraySync();
  }

  /// AFK's amber, shared with the roster's away line.
  static const Color _afkAmber = Color(0xFFFFB300);

  /// Mute BOTH directions at once: the announced mic flag and the local
  /// playback device (voices, share audio, chimes). Turning it off makes
  /// everything live again — including leaving AFK, since AFK's contract
  /// is "muted until I come back".
  Future<void> _toggleHeadphones() async {
    final sessionId = _session?.sessionId;
    if (sessionId == null) return;
    final me = _session?.userId;
    final next = !_outputMuted;
    try {
      await setOutputMuted(sessionId: sessionId, muted: next);
      await setMicMuted(sessionId: sessionId, muted: next);
      if (!next && _afkStatus != null) {
        await setStatus(sessionId: sessionId, text: '');
      }
    } catch (e) {
      if (mounted) setState(() => _status = 'mute-all failed: $e');
      return;
    }
    if (!mounted) return;
    setState(() {
      _outputMuted = next;
      _micMuted = next;
      _selfLevel = 0;
      if (me != null) {
        if (next) {
          _mutedUsers.add(me);
        } else {
          _mutedUsers.remove(me);
        }
      }
      if (!next) _afkStatus = null;
      _status = next ? 'mic and sound muted' : 'mic and sound live';
    });
    _scheduleTraySync();
  }

  /// Ask for the away note (the suggestion is prefilled and editable).
  /// Always returns a non-empty text: AFK without a note would be
  /// invisible to everyone else, which is not what the button means.
  Future<String?> _askAwayText() async {
    // Local to the dialog: not disposed here — the route keeps the field
    // alive through its exit animation, and an explicit dispose would
    // race that (the object is garbage once the dialog is gone).
    final controller = TextEditingController(text: 'Coming back later\u2026');
    final answer = await showDialog<String>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Go away'),
        content: SizedBox(
          width: 360,
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              const Text(
                'Your mic stays muted and this note shows next to your '
                'name. Press the AFK button again to come back.',
                style: TextStyle(color: Colors.white54, fontSize: 12),
              ),
              const SizedBox(height: 12),
              TextField(
                controller: controller,
                autofocus: true,
                maxLength: 120,
                decoration: const InputDecoration(
                  labelText: 'Status message',
                  hintText: 'Coming back later\u2026',
                ),
                onSubmitted: (v) => Navigator.pop(context, v),
              ),
            ],
          ),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(context, controller.text),
            child: const Text('Go AFK'),
          ),
        ],
      ),
    );
    if (answer == null) return null;
    final trimmed = answer.trim();
    return trimmed.isEmpty ? 'Away' : trimmed;
  }

  /// Enter AFK: muted already (that is how the button appears), publish
  /// the note, and swap the mic button for the AFK one.
  Future<void> _enterAfk() async {
    final sessionId = _session?.sessionId;
    if (sessionId == null) return;
    final text = await _askAwayText();
    if (text == null || !mounted) return;
    try {
      await setStatus(sessionId: sessionId, text: text);
    } catch (e) {
      if (mounted) setState(() => _status = 'away failed: $e');
      return;
    }
    if (!mounted) return;
    setState(() {
      _afkStatus = text;
      _status = 'away';
    });
    _scheduleTraySync();
  }

  /// Leave AFK: normal again — live mic, audible output, no note.
  Future<void> _exitAfk() async {
    final sessionId = _session?.sessionId;
    final me = _session?.userId;
    if (sessionId == null) return;
    try {
      await setStatus(sessionId: sessionId, text: '');
      await setMicMuted(sessionId: sessionId, muted: false);
      if (_outputMuted) {
        await setOutputMuted(sessionId: sessionId, muted: false);
      }
    } catch (e) {
      if (mounted) setState(() => _status = 'wake failed: $e');
      return;
    }
    if (!mounted) return;
    setState(() {
      _afkStatus = null;
      _micMuted = false;
      _outputMuted = false;
      _selfLevel = 0;
      if (me != null) _mutedUsers.remove(me);
      _status = 'back';
    });
    _scheduleTraySync();
  }

  // --- floating bottom bar: mute + AFK + headphone mute + share.

  Widget _actionBar(ThemeData theme) {
    final inVoice = _joinedChannelId != null && !_connecting;
    return Material(
      elevation: 10,
      color: theme.colorScheme.surfaceContainerHigh,
      shape: const StadiumBorder(),
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            // Deafened replaces the mic and AFK controls with a disabled
            // reminder; the headset button is the single way back. That
            // removes the contradictory "unmute my mic but keep hearing
            // nothing" state the old two switches allowed.
            if (_outputMuted)
              TextButton.icon(
                onPressed: null,
                style: TextButton.styleFrom(
                  disabledForegroundColor: Colors.white30,
                ),
                icon: const Icon(Icons.mic_off, size: 20),
                label: const Text('Deafened'),
              )
            // While away the AFK button REPLACES the mic button: one
            // control for the state you are in, not two ways out of it.
            else if (_afkStatus != null)
              TextButton.icon(
                onPressed: inVoice ? _exitAfk : null,
                style: TextButton.styleFrom(foregroundColor: _afkAmber),
                icon: const Icon(Icons.bedtime, size: 20, color: _afkAmber),
                label: const Text('Back'),
              )
            else
              TextButton.icon(
                onPressed: inVoice ? _toggleMic : null,
                icon: Icon(_micMuted ? Icons.mic_off : Icons.mic, size: 20),
                label: Text(_micMuted ? 'Unmute' : 'Mute'),
              ),
            // Away is one click from a muted mic, next to it — the
            // muted state is what makes AFK meaningful. Deafened owns the
            // whole audio state, so AFK is not offered there.
            if (!_outputMuted && _afkStatus == null && _micMuted)
              TextButton.icon(
                onPressed: inVoice ? _enterAfk : null,
                style: TextButton.styleFrom(foregroundColor: _afkAmber),
                icon: const Icon(
                  Icons.bedtime_outlined,
                  size: 20,
                  color: _afkAmber,
                ),
                label: const Text('AFK'),
              ),
            // Icon-only: its own symbol (slashed headset) is the point,
            // and the bar must stay narrow on small windows.
            Tooltip(
              message: _outputMuted
                  ? 'Undeafen your mic and sound'
                  : 'Deafen: mute your mic and everything you hear',
              child: IconButton(
                onPressed: inVoice ? _toggleHeadphones : null,
                iconSize: 20,
                icon: Icon(_outputMuted ? Icons.headset_off : Icons.headset),
              ),
            ),
            if (_screenShareSupported) ...[
              Container(
                width: 1,
                height: 24,
                color: Colors.white.withValues(alpha: 0.12),
              ),
              TextButton.icon(
                onPressed: inVoice
                    ? (_sharing ? _manageShare : _startShare)
                    : null,
                icon: Icon(
                  _sharing ? Icons.tune : Icons.screen_share,
                  size: 20,
                ),
                label: Text(_sharing ? 'Manage stream' : 'Share screen'),
              ),
              if (AndroidPlatform.supported && _sharing && _shareIsCamera)
                Tooltip(
                  message: 'Switch front/back camera',
                  child: IconButton(
                    onPressed: _switchCamera,
                    iconSize: 20,
                    icon: const Icon(Icons.cameraswitch),
                  ),
                ),
            ],
            // The hardware-encode switch moved to Settings → Video: one
            // source of truth for a preference that is already persisted
            // and only takes effect on the NEXT share.
          ],
        ),
      ),
    );
  }
}

/// Takes a trackpad pan/zoom sequence away from the roster's scroll view,
/// so the same two-finger swipe that trims a volume does not also scroll
/// the channel list. Ordinary pointers are deliberately not tracked: a
/// mouse or touch drag over a name still belongs to the list.
class _PanZoomClaim extends VerticalDragGestureRecognizer {
  _PanZoomClaim({super.debugOwner});

  @override
  void addAllowedPointer(PointerDownEvent event) {
    // No super call: this recognizer competes for pan/zoom only.
  }
}
