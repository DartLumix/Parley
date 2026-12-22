import 'dart:async';

import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/material.dart';

import '../rust/api/players.dart';

/// How often an open share dialog (and the post-share watcher) asks the
/// audio graph what is playing. New apps appear and vanished ones go away
/// while the dialog is open, without the user reopening it.
const Duration shareAudioRefreshInterval = Duration(seconds: 1);

/// What the pre-share dialog returns: caps for one share plus its audio
/// choice. 0 means "the capture's own" for both caps.
///
/// `audio` off ⇒ no audio at all. On ⇒ `audioPlayers` holds stable
/// application keys (`ShareAudioPlayer.key`; see `listShareAudioPlayers`).
/// The running share locks onto those apps — it never falls back to the
/// whole output — so Parley's own voice is never part of the share.
/// `audioKnown` is every player row the dialog saw, selected or not; the
/// post-share watcher uses it so an app that was already listed (and
/// deliberately left unchecked) is never announced as a new stream.
typedef ShareOptions = ({
  int height,
  int fps,
  bool audio,
  List<String> audioPlayers,
  List<ShareAudioPlayer> audioKnown,
  bool camera,
  bool cameraOverlay,
});

/// The settings of a running share, as the manage dialog shows them.
typedef LiveShareSettings = ({
  int height,
  int fps,
  bool audio,
  Set<String> audioPlayers,
  bool camera,
  bool cameraOverlay,
});

/// The live audio part of a running share, published by the home page so
/// an open manage dialog follows changes made elsewhere (a notification
/// action including a new stream).
typedef ShareAudioState = ({bool audio, Set<String> keys});

/// Called by the manage dialog for every change, immediately. The caller
/// applies it to the running share (no stream restart) and completes when
/// the change was accepted; a thrown error is shown inside the dialog.
typedef ShareSettingsChanged =
    Future<void> Function({
      required int height,
      required int fps,
      required bool audio,
      required List<String> audioPlayers,
    });

/// Poll the platform player list. Null means "could not read it right
/// now" (featureless build, test binary): keep the last list we had.
Future<List<ShareAudioPlayer>?> _pollPlayers() async {
  try {
    return await listShareAudioPlayers();
  } catch (_) {
    return null;
  }
}

/// Ask for resolution, frame rate and audio before the source picker opens.
///
/// The audio list is live: while the dialog is open it refreshes once a
/// second, so an app that starts playing after the dialog opened appears
/// as a selectable row (and is checked by default while audio is on). An
/// app that goes silent keeps its selection so the running share will
/// capture it again when it returns.
///
/// `players` is the snapshot taken just before opening; `refreshPlayers`
/// replaces it with newer snapshots (injected by tests). "Entire system
/// audio" is deliberately not an option here: only named applications
/// are captured, never Parley and never the default output.
/// The screen source itself is chosen in the platform dialog that opens
/// afterwards — the XDG portal on Linux, the Windows Graphics Capture
/// picker on Windows.
Future<ShareOptions?> showShareOptionsDialog(
  BuildContext context, {
  required int height,
  required int fps,
  List<ShareAudioPlayer> players = const [],
  bool cameraSupported = true,
  bool audioSupported = true,
  bool cameraOverlaySupported = true,
  Future<List<ShareAudioPlayer>?> Function()? refreshPlayers,
}) {
  return showDialog<ShareOptions>(
    context: context,
    builder: (context) => _ShareOptionsDialog(
      height: height,
      fps: fps,
      initialPlayers: players,
      cameraSupported: cameraSupported,
      audioSupported: audioSupported,
      cameraOverlaySupported: cameraOverlaySupported,
      refreshPlayers: refreshPlayers ?? _pollPlayers,
    ),
  );
}

class _ShareOptionsDialog extends StatefulWidget {
  const _ShareOptionsDialog({
    required this.height,
    required this.fps,
    required this.initialPlayers,
    required this.cameraSupported,
    required this.audioSupported,
    required this.cameraOverlaySupported,
    required this.refreshPlayers,
  });

  final int height;
  final int fps;
  final List<ShareAudioPlayer> initialPlayers;
  final bool cameraSupported;
  final bool audioSupported;
  final bool cameraOverlaySupported;
  final Future<List<ShareAudioPlayer>?> Function() refreshPlayers;

  @override
  State<_ShareOptionsDialog> createState() => _ShareOptionsDialogState();
}

class _ShareOptionsDialogState extends State<_ShareOptionsDialog> {
  late int _height;
  late int _fps;
  late bool _camera;
  // Off by default: the camera is a deliberate choice, never something a
  // screen share turns on for someone who did not ask.
  late bool _cameraOverlay;
  late bool _audioOn;
  bool _audioTouched = false;
  late List<ShareAudioPlayer> _players;
  // Every row the dialog has ever shown, so the caller can tell an
  // already-listed app from a newly spawned one after the share starts.
  final Map<String, ShareAudioPlayer> _seen = {};
  // Selected application keys. A key whose app goes silent stays here:
  // the selection is per app, not per transient playback node.
  final Set<String> _selected = {};
  Timer? _poll;
  bool _polling = false;
  bool _refreshQueued = false;

  @override
  void initState() {
    super.initState();
    _height = widget.height;
    _fps = widget.fps;
    _camera = false;
    _cameraOverlay = false;
    _players = List.of(widget.initialPlayers);
    for (final player in _players) {
      _seen[player.key] = player;
    }
    // Everything playing is checked by default: the old whole-output
    // behaviour, minus this app itself.
    _audioOn = widget.audioSupported && _players.isNotEmpty;
    if (widget.audioSupported) {
      _selected.addAll(_players.map((p) => p.key));
    }
    _poll = Timer.periodic(
      shareAudioRefreshInterval,
      (_) => unawaited(_refresh()),
    );
  }

  @override
  void dispose() {
    _poll?.cancel();
    super.dispose();
  }

  Future<void> _refresh() async {
    if (_polling) {
      _refreshQueued = true;
      return;
    }
    _polling = true;
    try {
      do {
        _refreshQueued = false;
        final next = await widget.refreshPlayers();
        if (!mounted) return;
        if (next != null) _mergePlayers(next);
      } while (_refreshQueued && mounted);
    } catch (_) {
      // A failed poll keeps the list we have; the next tick retries.
    } finally {
      _polling = false;
    }
  }

  void _mergePlayers(List<ShareAudioPlayer> next) {
    final oldKeys = {for (final p in _players) p.key};
    final wasEmpty = _players.isEmpty;
    setState(() {
      _players = List.of(next);
      for (final player in next) {
        _seen[player.key] = player;
      }
      if (!widget.audioSupported) return;
      // Newly spawned streams join the checked set while audio is on. If
      // nothing was listed when the dialog opened, the switch arms itself
      // at the first stream unless the user explicitly turned it off.
      if (!_audioTouched && wasEmpty && next.isNotEmpty) {
        _audioOn = true;
      }
      if (_audioOn) {
        for (final player in next) {
          if (!oldKeys.contains(player.key)) _selected.add(player.key);
        }
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    final camera = _camera;
    final canToggleAudio = _players.isNotEmpty || _selected.isNotEmpty;
    return AlertDialog(
      title: Text(camera ? 'Share camera' : 'Share screen'),
      content: SizedBox(
        width: 380,
        // Scrollable: the audio list can grow past the dialog's height
        // budget on a small window.
        child: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              if (widget.cameraSupported) ...[
                _choice<bool>(
                  label: 'Source',
                  value: camera,
                  items: const [(false, 'Screen'), (true, 'Camera')],
                  onChanged: (v) => setState(() {
                    _camera = v;
                    if (v) _cameraOverlay = false;
                  }),
                ),
                if (!camera && widget.cameraOverlaySupported)
                  Row(
                    children: [
                      const Expanded(
                        child: Text(
                          'Include camera',
                          style: TextStyle(fontSize: 13),
                        ),
                      ),
                      Switch(
                        value: _cameraOverlay,
                        onChanged: (v) => setState(() => _cameraOverlay = v),
                      ),
                    ],
                  ),
                const SizedBox(height: 8),
              ],
              Text(
                camera
                    ? 'The camera stream uses the same video path as a '
                          'screen share: resolution and frame rate are '
                          'caps, and viewers can watch it like any share.'
                    : _cameraOverlay
                    ? 'The camera is composited into the bottom-right corner '
                          'of the screen stream. If it cannot open, the '
                          'screen share still runs.'
                    : 'Pick the source in the system dialog that opens next. '
                          'These are caps, not upscales — the stream runs at '
                          'the fastest rate the encoder can hold up to the '
                          'frame rate chosen here, and the screen tile shows '
                          'the rate actually being sent.',
                style: const TextStyle(color: Colors.white54, fontSize: 12),
              ),
              const SizedBox(height: 12),
              _choice<int>(
                label: 'Resolution',
                value: _height,
                items: const [
                  (0, 'Source (native)'),
                  (1440, '1440p'),
                  (1080, '1080p'),
                  (720, '720p'),
                  (480, '480p'),
                ],
                onChanged: (v) => setState(() => _height = v),
              ),
              const SizedBox(height: 8),
              _choice<int>(
                label: 'Frame rate',
                value: _fps,
                items: const [
                  (0, 'Source'),
                  (60, '60 fps'),
                  (30, '30 fps'),
                  (15, '15 fps'),
                ],
                onChanged: (v) => setState(() => _fps = v),
              ),
              if (!camera && widget.audioSupported) ...[
                const Divider(height: 24),
                Row(
                  children: [
                    const Expanded(
                      child: Text(
                        'Share audio',
                        style: TextStyle(fontSize: 13),
                      ),
                    ),
                    Switch(
                      value: _audioOn,
                      onChanged: canToggleAudio
                          ? (v) => setState(() {
                              _audioTouched = true;
                              _audioOn = v;
                              if (v) {
                                for (final p in _players) {
                                  _selected.add(p.key);
                                }
                              }
                            })
                          : null,
                    ),
                  ],
                ),
                if (_players.isEmpty)
                  const Text(
                    'No application is playing audio right now. Keep this '
                    'dialog open — new playback appears here as it starts.',
                    style: TextStyle(color: Colors.white54, fontSize: 12),
                  )
                else if (_audioOn)
                  ConstrainedBox(
                    constraints: const BoxConstraints(maxHeight: 190),
                    child: SingleChildScrollView(
                      child: Column(
                        children: [
                          for (final player in _players)
                            CheckboxListTile(
                              key: ValueKey('share-audio-${player.key}'),
                              dense: true,
                              contentPadding: EdgeInsets.zero,
                              value: _selected.contains(player.key),
                              onChanged: (v) => setState(() {
                                _audioTouched = true;
                                if (v == true) {
                                  _selected.add(player.key);
                                } else {
                                  _selected.remove(player.key);
                                }
                              }),
                              title: Text(
                                player.app,
                                style: const TextStyle(fontSize: 13),
                              ),
                              subtitle: Text(
                                player.description,
                                style: const TextStyle(
                                  color: Colors.white54,
                                  fontSize: 11,
                                ),
                              ),
                            ),
                        ],
                      ),
                    ),
                  ),
                if (_players.isNotEmpty || _selected.isNotEmpty)
                  const Padding(
                    padding: EdgeInsets.only(top: 6),
                    child: Text(
                      'Only these apps are captured — Parley itself never is, '
                      'so participants do not hear their own voice back.',
                      style: TextStyle(color: Colors.white38, fontSize: 11),
                    ),
                  ),
              ],
            ],
          ),
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.pop(context),
          child: const Text('Cancel'),
        ),
        FilledButton.icon(
          onPressed: () {
            final audio =
                !camera &&
                widget.audioSupported &&
                _audioOn &&
                _selected.isNotEmpty;
            Navigator.pop<ShareOptions>(context, (
              height: _height,
              fps: _fps,
              audio: audio,
              audioPlayers: audio
                  ? _selected.toList(growable: false)
                  : const <String>[],
              audioKnown: !camera && widget.audioSupported
                  ? List<ShareAudioPlayer>.unmodifiable(_seen.values)
                  : const <ShareAudioPlayer>[],
              camera: camera,
              cameraOverlay: !camera && _cameraOverlay,
            ));
          },
          icon: Icon(camera ? Icons.videocam : Icons.screen_share, size: 18),
          label: Text(camera ? 'Start camera' : 'Start sharing'),
        ),
      ],
    );
  }
}

/// Manage a running share: every setting the share has, with the audio
/// list refreshing once a second. Resolution, frame rate and the audio
/// selection apply immediately through `onChanged` — the broadcast,
/// watchers and capture session are never restarted. The source (and
/// camera overlay) is fixed for a running share and shown read-only.
/// `onStop` is the Stop action; the dialog closes first.
Future<void> showManageShareDialog(
  BuildContext context, {
  required LiveShareSettings settings,
  required ShareSettingsChanged onChanged,
  required VoidCallback onStop,
  List<ShareAudioPlayer> players = const [],
  bool audioSupported = true,
  ValueListenable<ShareAudioState>? audioState,
  Future<List<ShareAudioPlayer>?> Function()? refreshPlayers,
}) {
  return showDialog<void>(
    context: context,
    builder: (context) => _ManageShareDialog(
      settings: settings,
      onChanged: onChanged,
      onStop: onStop,
      initialPlayers: players,
      audioSupported: audioSupported,
      audioState: audioState,
      refreshPlayers: refreshPlayers ?? _pollPlayers,
    ),
  );
}

class _ManageShareDialog extends StatefulWidget {
  const _ManageShareDialog({
    required this.settings,
    required this.onChanged,
    required this.onStop,
    required this.initialPlayers,
    required this.audioSupported,
    required this.audioState,
    required this.refreshPlayers,
  });

  final LiveShareSettings settings;
  final ShareSettingsChanged onChanged;
  final VoidCallback onStop;
  final List<ShareAudioPlayer> initialPlayers;
  final bool audioSupported;
  final ValueListenable<ShareAudioState>? audioState;
  final Future<List<ShareAudioPlayer>?> Function() refreshPlayers;

  @override
  State<_ManageShareDialog> createState() => _ManageShareDialogState();
}

class _ManageShareDialogState extends State<_ManageShareDialog> {
  late int _height;
  late int _fps;
  late bool _audioOn;
  late Set<String> _selected;
  late List<ShareAudioPlayer> _players;
  String? _error;
  Timer? _poll;
  bool _polling = false;
  bool _refreshQueued = false;

  bool get _isCamera => widget.settings.camera;
  bool get _showAudio => !_isCamera && widget.audioSupported;

  @override
  void initState() {
    super.initState();
    _height = widget.settings.height;
    _fps = widget.settings.fps;
    _audioOn = widget.settings.audio;
    _selected = {...widget.settings.audioPlayers};
    _players = List.of(widget.initialPlayers);
    widget.audioState?.addListener(_syncAudioState);
    if (_showAudio) {
      _poll = Timer.periodic(
        shareAudioRefreshInterval,
        (_) => unawaited(_refresh()),
      );
    }
  }

  @override
  void dispose() {
    widget.audioState?.removeListener(_syncAudioState);
    _poll?.cancel();
    super.dispose();
  }

  /// Changes made outside this dialog (a notification's Include action)
  /// arrive on the shared audio state; follow them so the switches and
  /// checkboxes show what the running share is really capturing.
  void _syncAudioState() {
    final state = widget.audioState?.value;
    if (!mounted || state == null) return;
    if (state.audio == _audioOn &&
        state.keys.length == _selected.length &&
        state.keys.containsAll(_selected)) {
      return;
    }
    setState(() {
      _audioOn = state.audio;
      _selected = {...state.keys};
    });
  }

  Future<void> _refresh() async {
    if (_polling) {
      _refreshQueued = true;
      return;
    }
    _polling = true;
    try {
      do {
        _refreshQueued = false;
        final next = await widget.refreshPlayers();
        if (!mounted) return;
        if (next != null) {
          // New streams appear as additional rows, unchecked: the user
          // (or the new-stream notification) decides whether to add them.
          setState(() => _players = List.of(next));
        }
      } while (_refreshQueued && mounted);
    } catch (_) {
      // Keep the last list; the next tick retries.
    } finally {
      _polling = false;
    }
  }

  Future<void> _apply() async {
    try {
      await widget.onChanged(
        height: _height,
        fps: _fps,
        audio: _showAudio && _audioOn,
        audioPlayers: _showAudio && _audioOn
            ? _selected.toList(growable: false)
            : const <String>[],
      );
      if (mounted && _error != null) setState(() => _error = null);
    } catch (e) {
      if (mounted) setState(() => _error = 'Could not update the stream: $e');
    }
  }

  @override
  Widget build(BuildContext context) {
    final canToggleAudio = _players.isNotEmpty || _selected.isNotEmpty;
    return AlertDialog(
      title: const Text('Manage stream'),
      content: SizedBox(
        width: 380,
        child: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              _readOnly(_label('Source'), _isCamera ? 'Camera' : 'Screen'),
              if (!_isCamera)
                _readOnly(
                  _label('Camera overlay'),
                  widget.settings.cameraOverlay ? 'On' : 'Off',
                ),
              const SizedBox(height: 4),
              const Text(
                'Changes apply immediately to the running stream — watchers '
                'stay connected. The source is fixed until the stream is '
                'restarted.',
                style: TextStyle(color: Colors.white54, fontSize: 12),
              ),
              const SizedBox(height: 12),
              _choice<int>(
                label: 'Resolution',
                value: _height,
                items: const [
                  (0, 'Source (native)'),
                  (1440, '1440p'),
                  (1080, '1080p'),
                  (720, '720p'),
                  (480, '480p'),
                ],
                onChanged: (v) {
                  setState(() => _height = v);
                  unawaited(_apply());
                },
              ),
              const SizedBox(height: 8),
              _choice<int>(
                label: 'Frame rate',
                value: _fps,
                items: const [
                  (0, 'Source'),
                  (60, '60 fps'),
                  (30, '30 fps'),
                  (15, '15 fps'),
                ],
                onChanged: (v) {
                  setState(() => _fps = v);
                  unawaited(_apply());
                },
              ),
              if (_showAudio) ...[
                const Divider(height: 24),
                Row(
                  children: [
                    const Expanded(
                      child: Text(
                        'Share audio',
                        style: TextStyle(fontSize: 13),
                      ),
                    ),
                    Switch(
                      value: _audioOn,
                      onChanged: canToggleAudio
                          ? (v) {
                              setState(() {
                                _audioOn = v;
                                if (v && _selected.isEmpty) {
                                  for (final p in _players) {
                                    _selected.add(p.key);
                                  }
                                }
                              });
                              unawaited(_apply());
                            }
                          : null,
                    ),
                  ],
                ),
                if (_players.isEmpty)
                  Text(
                    _selected.isEmpty
                        ? 'No application is playing audio right now. New '
                              'playback appears here as it starts.'
                        : 'Waiting for the selected app to play again — its '
                              'stream is captured automatically when it '
                              'returns.',
                    style: const TextStyle(
                      color: Colors.white54,
                      fontSize: 12,
                    ),
                  )
                else if (_audioOn)
                  ConstrainedBox(
                    constraints: const BoxConstraints(maxHeight: 190),
                    child: SingleChildScrollView(
                      child: Column(
                        children: [
                          for (final player in _players)
                            CheckboxListTile(
                              key: ValueKey('manage-audio-${player.key}'),
                              dense: true,
                              contentPadding: EdgeInsets.zero,
                              value: _selected.contains(player.key),
                              onChanged: (v) {
                                setState(() {
                                  if (v == true) {
                                    _selected.add(player.key);
                                  } else {
                                    _selected.remove(player.key);
                                  }
                                });
                                unawaited(_apply());
                              },
                              title: Text(
                                player.app,
                                style: const TextStyle(fontSize: 13),
                              ),
                              subtitle: Text(
                                player.description,
                                style: const TextStyle(
                                  color: Colors.white54,
                                  fontSize: 11,
                                ),
                              ),
                            ),
                        ],
                      ),
                    ),
                  ),
                if (_players.isNotEmpty || _selected.isNotEmpty)
                  const Padding(
                    padding: EdgeInsets.only(top: 6),
                    child: Text(
                      'Only these apps are captured — Parley itself never is, '
                      'and there is no fallback to the system output.',
                      style: TextStyle(color: Colors.white38, fontSize: 11),
                    ),
                  ),
              ],
              if (_error != null)
                Padding(
                  padding: const EdgeInsets.only(top: 10),
                  child: Text(
                    _error!,
                    style: TextStyle(
                      color: Theme.of(context).colorScheme.error,
                      fontSize: 12,
                    ),
                  ),
                ),
            ],
          ),
        ),
      ),
      actions: [
        TextButton(
          onPressed: () {
            Navigator.pop(context);
            widget.onStop();
          },
          style: TextButton.styleFrom(
            foregroundColor: Theme.of(context).colorScheme.error,
          ),
          child: const Text('Stop sharing'),
        ),
        FilledButton(
          onPressed: () => Navigator.pop(context),
          child: const Text('Close'),
        ),
      ],
    );
  }
}

Text _label(String text) => Text(text, style: const TextStyle(fontSize: 13));

Widget _readOnly(Widget label, String value) {
  return Padding(
    padding: const EdgeInsets.symmetric(vertical: 4),
    child: Row(
      children: [
        Expanded(child: label),
        Text(
          value,
          style: const TextStyle(color: Colors.white70, fontSize: 13),
        ),
      ],
    ),
  );
}

Widget _choice<T>({
  required String label,
  required T value,
  required List<(T, String)> items,
  required ValueChanged<T> onChanged,
}) {
  return Row(
    children: [
      Expanded(child: Text(label, style: const TextStyle(fontSize: 13))),
      DropdownButton<T>(
        value: value,
        underline: const SizedBox.shrink(),
        onChanged: (v) {
          if (v != null) onChanged(v);
        },
        items: [
          for (final (v, text) in items)
            DropdownMenuItem<T>(value: v, child: Text(text)),
        ],
      ),
    ],
  );
}
