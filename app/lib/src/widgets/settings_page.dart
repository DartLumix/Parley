import 'package:file_selector/file_selector.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../app_log.dart';
import '../notifications.dart';
import '../rust/api/settings.dart' as settings_api;
import '../shortcuts.dart';
import '../tray.dart';
import '../theme.dart';
import 'report_section.dart';
import 'update_section.dart';

/// Audio, video and account preferences.
///
/// Every control saves immediately — there is no Save button to forget,
/// and the Rust side applies the value where it takes effect (the next
/// share's encoder, the next voice connection). The page is pushed as a
/// route so the window can be tall and scrollable without disturbing the
/// session underneath; the session state itself stays in `HomePage`.
class SettingsPage extends StatefulWidget {
  const SettingsPage({
    super.key,
    required this.settings,
    required this.hwEncodeSupported,
    this.server,
    this.user,
    this.onSignOut,
    this.onSave,
    this.loadAudioDevices,
    this.pickDirectory,
  });

  final settings_api.AppSettings settings;
  final bool hwEncodeSupported;

  /// The connected server/account, when there is one.
  final String? server;
  final String? user;

  /// Explicit sign-out (deletes the remembered token). Null while
  /// disconnected — there is nothing to sign out of.
  final Future<void> Function()? onSignOut;

  /// Persists a change. Defaults to the Rust `save`; tests inject their
  /// own so the page's wiring is exercised without Flutter bindings.
  final Future<void> Function(settings_api.AppSettings)? onSave;

  /// Enumerates the host's devices. Injected in tests, where there is no
  /// native bridge; a failure still leaves the default options usable.
  final Future<settings_api.AudioDevices> Function()? loadAudioDevices;

  /// Picks the auto-download folder. Injected in tests; defaults to the
  /// platform directory picker.
  final Future<String?> Function()? pickDirectory;

  @override
  State<SettingsPage> createState() => _SettingsPageState();
}

class _SettingsPageState extends State<SettingsPage> {
  late settings_api.AppSettings _settings = widget.settings;
  late final Future<settings_api.AudioDevices> _audioDevices =
      _loadAudioDevices();
  bool _saving = false;
  String? _error;
  String? _shortcutError;

  Future<settings_api.AudioDevices> _loadAudioDevices() async {
    return (widget.loadAudioDevices ?? settings_api.audioDevices)();
  }

  Future<void> _update(settings_api.AppSettings next) async {
    setState(() {
      _settings = next;
      _saving = true;
      _error = null;
    });
    try {
      if (widget.onSave != null) {
        await widget.onSave!(next);
      } else {
        await settings_api.save(settings: next);
      }
    } catch (e) {
      // Keep the UI honest: the switch moved, the file did not.
      setState(() => _error = 'Could not save: $e');
    } finally {
      if (mounted) setState(() => _saving = false);
    }
  }

  Future<void> _chooseDownloadFolder() async {
    String? picked;
    try {
      picked =
          await (widget.pickDirectory ??
              () => getDirectoryPath(confirmButtonText: 'Choose folder'))();
    } catch (e) {
      if (mounted) {
        setState(() => _error = 'Could not open the folder picker: $e');
      }
      return;
    }
    if (picked == null || picked.trim().isEmpty) return;
    await _update(_copy(autoDownloadDir: picked.trim()));
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final s = _settings;
    return Scaffold(
      appBar: AppBar(
        title: const Text('Settings'),
        actions: [
          if (_saving)
            const Padding(
              padding: EdgeInsets.only(right: 16),
              child: Center(
                child: SizedBox(
                  width: 14,
                  height: 14,
                  child: CircularProgressIndicator(strokeWidth: 2),
                ),
              ),
            ),
        ],
      ),
      body: ListView(
        key: const Key('settings-scroll'),
        padding: const EdgeInsets.fromLTRB(20, 8, 20, 24),
        children: [
          if (_error != null)
            Padding(
              padding: const EdgeInsets.only(bottom: 12),
              child: Text(
                _error!,
                style: const TextStyle(color: Colors.redAccent, fontSize: 12),
              ),
            ),
          _section(theme, 'Video'),
          if (widget.hwEncodeSupported)
            SwitchListTile(
              contentPadding: EdgeInsets.zero,
              title: const Text('Hardware encoding'),
              subtitle: const Text(
                'Uses the platform GPU encoder (VA-API, Media Foundation '
                'or MediaCodec) for the next share. Software is the safe '
                'fallback; switch back if the GPU misbehaves.',
              ),
              value: s.hwEncode,
              onChanged: (v) => _update(_copy(hwEncode: v)),
            ),
          const SizedBox(height: 8),
          _dropdown<int>(
            dropdownKey: const Key('share-height-dropdown'),
            label: 'Share resolution',
            caption:
                'A cap for the next share — the capture is scaled down, '
                'never up.',
            value: s.shareHeight,
            items: const [
              (0, 'Source (native)'),
              (1440, '1440p'),
              (1080, '1080p'),
              (720, '720p'),
              (480, '480p'),
            ],
            onChanged: (v) => _update(_copy(shareHeight: v)),
          ),
          _dropdown<int>(
            dropdownKey: const Key('share-fps-dropdown'),
            label: 'Share frame rate',
            caption:
                'Capped further by what this machine can encode. Source '
                'follows the compositor.',
            value: s.shareFps,
            items: const [
              (0, 'Source'),
              (60, '60 fps'),
              (30, '30 fps'),
              (15, '15 fps'),
            ],
            onChanged: (v) => _update(_copy(shareFps: v)),
          ),
          const SizedBox(height: 16),
          _section(theme, 'Audio'),
          FutureBuilder<settings_api.AudioDevices>(
            future: _audioDevices,
            builder: (context, snapshot) {
              final devices = snapshot.data;
              if (snapshot.hasError) {
                return const Padding(
                  padding: EdgeInsets.only(bottom: 4),
                  child: Text(
                    'Could not list audio devices; system defaults are used.',
                    style: TextStyle(color: Colors.amberAccent, fontSize: 11),
                  ),
                );
              }
              return Column(
                children: [
                  _deviceDropdown(
                    label: 'Microphone',
                    caption:
                        'Capture device for voice. Applies to the next '
                        'channel you join; a removed device falls back to '
                        'the system default.',
                    value: s.inputDevice,
                    items: _deviceItems(
                      devices?.inputs ?? const [],
                      s.inputDevice,
                    ),
                    onChanged: (v) => _update(_copy(inputDevice: v)),
                  ),
                  _deviceDropdown(
                    label: 'Speakers / output',
                    caption:
                        'Where voices and shared audio play. Applies to '
                        'the next channel you join.',
                    value: s.outputDevice,
                    items: _deviceItems(
                      devices?.outputs ?? const [],
                      s.outputDevice,
                    ),
                    onChanged: (v) => _update(_copy(outputDevice: v)),
                  ),
                  if (snapshot.connectionState == ConnectionState.waiting)
                    const Padding(
                      padding: EdgeInsets.only(bottom: 4),
                      child: LinearProgressIndicator(minHeight: 2),
                    ),
                ],
              );
            },
          ),
          SwitchListTile(
            contentPadding: EdgeInsets.zero,
            title: const Text('Echo cancellation'),
            subtitle: const Text(
              'Removes your speakers from your microphone on speech '
              'channels. Music channels never use it. Applies to the '
              'next channel you join.',
            ),
            value: s.echoCancel,
            onChanged: (v) => _update(_copy(echoCancel: v)),
          ),
          if (s.echoCancel)
            _levelSlider(
              label: 'Echo reduction strength',
              caption:
                  'Light is the mobile canceller; Balanced and Strong use '
                  'AEC3. A phone on speaker usually needs Strong. Applies '
                  'to the next channel you join.',
              value: s.echoLevel.clamp(1, 3),
              min: 1,
              names: const ['Light', 'Balanced', 'Strong'],
              onChanged: (v) => setState(() => _settings = _copy(echoLevel: v)),
              onChangeEnd: (v) => _update(_copy(echoLevel: v)),
            ),
          _levelSlider(
            label: 'Noise reduction',
            caption:
                'How hard the speech processor removes steady background '
                'noise. High still keeps consonants; use Off for music or a '
                'clean interface. Applies to the next channel you join.',
            value: s.noiseLevel.clamp(0, 3),
            min: 0,
            names: const ['Off', 'Low', 'Medium', 'High'],
            onChanged: (v) => setState(() => _settings = _copy(noiseLevel: v)),
            onChangeEnd: (v) => _update(_copy(noiseLevel: v)),
          ),
          SwitchListTile(
            contentPadding: EdgeInsets.zero,
            title: const Text('Microphone auto gain'),
            subtitle: const Text(
              'Lifts a quiet microphone and turns a hot one down before '
              'encoding. Off by default; it changes the signal, so a good '
              'interface can stay untouched. Applies to the next channel '
              'you join.',
            ),
            value: s.micAutogain,
            onChanged: (v) => _update(_copy(micAutogain: v)),
          ),
          if (s.micAutogain)
            Padding(
              padding: const EdgeInsets.only(top: 2, bottom: 4),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Row(
                    children: [
                      const Expanded(
                        child: Text(
                          'Target level',
                          style: TextStyle(fontSize: 14),
                        ),
                      ),
                      Text(
                        '${s.micAutogainTargetDb} dBFS',
                        style: const TextStyle(
                          color: Colors.white70,
                          fontSize: 12,
                        ),
                      ),
                    ],
                  ),
                  Slider(
                    value: s.micAutogainTargetDb.clamp(-36, -6).toDouble(),
                    min: -36,
                    max: -6,
                    divisions: 30,
                    label: '${s.micAutogainTargetDb} dBFS',
                    onChanged: (v) => setState(
                      () => _settings = _copy(micAutogainTargetDb: v.round()),
                    ),
                    onChangeEnd: (v) =>
                        _update(_copy(micAutogainTargetDb: v.round())),
                  ),
                  const Text(
                    'The auto gain aims for this average level. Lower it if '
                    'your voice sounds too loud to peers; raise it for a '
                    'quiet headset.',
                    style: TextStyle(color: Colors.white38, fontSize: 11),
                  ),
                ],
              ),
            ),
          const SizedBox(height: 16),
          _section(theme, 'Chat files'),
          _dropdown<int>(
            dropdownKey: const Key('auto-download-threshold'),
            label: 'Auto-download files under',
            caption:
                'Incoming chat attachments smaller than this are fetched '
                'automatically so images and videos open with one press. Off '
                'by default.',
            value: s.autoDownloadMaxMb,
            items: _thresholdItems(s.autoDownloadMaxMb),
            onChanged: (v) => _update(_copy(autoDownloadMaxMb: v)),
          ),
          _downloadFolder(),
          if (systemNotificationsSupported) ...[
            const SizedBox(height: 16),
            _section(theme, 'Notifications'),
            SwitchListTile(
              contentPadding: EdgeInsets.zero,
              title: const Text('Chat notifications'),
              subtitle: const Text(
                'Raise a system notification for new chat messages from '
                'other people. Messages in the open app still appear in the '
                'chat panel. On by default; Android asks for notification '
                'permission the first time.',
              ),
              value: s.chatNotifications,
              onChanged: (v) async {
                if (v) {
                  final granted = await requestSystemNotificationPermission();
                  if (!granted) {
                    if (mounted) {
                      setState(
                        () => _error =
                            'Notification permission is required for chat notifications.',
                      );
                    }
                    return;
                  }
                }
                if (mounted) await _update(_copy(chatNotifications: v));
              },
            ),
            SwitchListTile(
              contentPadding: EdgeInsets.zero,
              title: const Text('Poke notifications'),
              subtitle: const Text(
                'Raise a system notification when someone pokes you, so '
                'the poke reaches you while Parley is in the background. '
                'The in-app notice and the poke sound stay on either way. '
                'Off by default.',
              ),
              value: s.pokeNotifications,
              onChanged: (v) async {
                if (v) {
                  final granted = await requestSystemNotificationPermission();
                  if (!granted) {
                    if (mounted) {
                      setState(
                        () => _error =
                            'Notification permission is required for poke notifications.',
                      );
                    }
                    return;
                  }
                }
                if (mounted) await _update(_copy(pokeNotifications: v));
              },
            ),
          ],
          if (traySupported) ...[
            const SizedBox(height: 16),
            _section(theme, 'System tray'),
            SwitchListTile(
              key: const Key('system-tray-switch'),
              contentPadding: EdgeInsets.zero,
              title: const Text('Tray control dashboard'),
              subtitle: const Text(
                'Keep a tray icon with quick controls for mute, deafen, '
                'AFK, screen and camera sharing, channel switching and '
                'poking online people. Off by default.',
              ),
              value: s.systemTray,
              onChanged: (v) => _update(_copy(systemTray: v)),
            ),
          ],
          if (shortcutsSupported) ...[
            const SizedBox(height: 16),
            _section(theme, 'Keyboard shortcuts'),
            const Text(
              'Global shortcuts work while Parley is open, even when its '
              'window is not focused. Click Set shortcut, then press a key '
              'combination (Esc cancels). Empty by default.',
              style: TextStyle(color: Colors.white54, fontSize: 12),
            ),
            ..._shortcutRows(),
          ],
          const SizedBox(height: 16),
          _section(theme, 'Account'),
          ListTile(
            contentPadding: EdgeInsets.zero,
            leading: const Icon(Icons.dns_outlined, size: 20),
            title: const Text('Server'),
            subtitle: Text(widget.server ?? 'not connected'),
          ),
          ListTile(
            contentPadding: EdgeInsets.zero,
            leading: const Icon(Icons.person_outline, size: 20),
            title: const Text('Signed in as'),
            subtitle: Text(widget.user ?? 'nobody'),
          ),
          const SizedBox(height: 8),
          if (widget.onSignOut != null)
            OutlinedButton.icon(
              onPressed: () async {
                await widget.onSignOut!();
                if (context.mounted) Navigator.of(context).pop();
              },
              icon: const Icon(Icons.logout, size: 18),
              label: const Text('Sign out'),
              style: OutlinedButton.styleFrom(
                foregroundColor: Colors.redAccent,
                side: BorderSide(
                  color: Colors.redAccent.withValues(alpha: 0.5),
                ),
                alignment: Alignment.centerLeft,
              ),
            ),
          const SizedBox(height: 6),
          const Text(
            'Signing out forgets the saved session on this machine. '
            'Closing the window does not — it reconnects on the next launch.',
            style: TextStyle(color: Colors.white38, fontSize: 11),
          ),
          const SizedBox(height: 20),
          _section(theme, 'Support'),
          ListTile(
            contentPadding: EdgeInsets.zero,
            leading: const Icon(Icons.bug_report_outlined, size: 20),
            title: const Text('Report a problem'),
            subtitle: const Text(
              'Collect logs, the previous session, system and driver details, '
              'and an optional screenshot for a GitHub issue.',
            ),
            trailing: const Icon(Icons.chevron_right),
            onTap: () => Navigator.of(context).push(
              MaterialPageRoute<void>(builder: (context) => const ReportPage()),
            ),
          ),
          const SizedBox(height: 20),
          _section(theme, 'Updates'),
          const UpdateSection(),
        ],
      ),
    );
  }

  static const Map<String, String> _shortcutActionByField = {
    'shortcutToggleMute': shortcutToggleMute,
    'shortcutToggleDeafen': shortcutToggleDeafen,
    'shortcutToggleAfk': shortcutToggleAfk,
    'shortcutCloseStream': shortcutCloseStream,
  };

  static const Map<String, String> _shortcutDescriptions = {
    'shortcutToggleMute': 'Mute or unmute your microphone.',
    'shortcutToggleDeafen': 'Deafen or undeafen your microphone and sound.',
    'shortcutToggleAfk': 'Enter AFK (muted, Away note) or come back.',
    'shortcutCloseStream': 'Stop your own outgoing screen or camera stream.',
  };

  String _shortcutValue(String field) => switch (field) {
    'shortcutToggleMute' => _settings.shortcutToggleMute,
    'shortcutToggleDeafen' => _settings.shortcutToggleDeafen,
    'shortcutToggleAfk' => _settings.shortcutToggleAfk,
    'shortcutCloseStream' => _settings.shortcutCloseStream,
    _ => '',
  };

  List<Widget> _shortcutRows() {
    return [
      for (final field in shortcutSettingFields)
        Padding(
          padding: const EdgeInsets.only(top: 12),
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.center,
            children: [
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      shortcutLabels[_shortcutActionByField[field]] ?? field,
                      style: const TextStyle(fontSize: 14),
                    ),
                    const SizedBox(height: 2),
                    Text(
                      _shortcutDescriptions[field] ?? '',
                      style: const TextStyle(
                        color: Colors.white54,
                        fontSize: 12,
                      ),
                    ),
                  ],
                ),
              ),
              const SizedBox(width: 12),
              ShortcutRecorderButton(
                key: Key('shortcut-recorder-$field'),
                value: _shortcutValue(field),
                onRecorded: (combo) => _recordShortcut(field, combo),
                onUnsupported: () {
                  if (!mounted) return;
                  setState(() {
                    _shortcutError =
                        'That key is not supported. Use a letter, digit, '
                        'F1-F12, arrow or navigation key.';
                  });
                },
                onClear: _shortcutValue(field).isEmpty
                    ? null
                    : () => _clearShortcut(field),
              ),
            ],
          ),
        ),
      if (_shortcutError != null)
        Padding(
          padding: const EdgeInsets.only(top: 10),
          child: Text(
            _shortcutError!,
            key: const Key('shortcut-error'),
            style: const TextStyle(color: Colors.amberAccent, fontSize: 12),
          ),
        ),
    ];
  }

  Future<void> _recordShortcut(String field, String rawCombo) async {
    final combo = normalizeShortcut(rawCombo);
    final validation = shortcutValidationError(combo);
    if (validation != null) {
      if (mounted) setState(() => _shortcutError = validation);
      return;
    }
    final action = _shortcutActionByField[field]!;
    final others = <String, String>{};
    for (final entry in _shortcutActionByField.entries) {
      if (entry.value == action) continue;
      others[entry.value] = _shortcutValue(entry.key);
    }
    final conflict = shortcutConflict(combo, others);
    if (conflict != null) {
      if (mounted) {
        setState(() {
          _shortcutError =
              '${formatShortcut(combo)} is already used by $conflict.';
        });
      }
      return;
    }
    if (mounted) setState(() => _shortcutError = null);
    await _update(_copyShortcut(field, combo));
  }

  Future<void> _clearShortcut(String field) async {
    if (mounted) setState(() => _shortcutError = null);
    await _update(_copyShortcut(field, ''));
  }

  settings_api.AppSettings _copyShortcut(String field, String value) {
    return switch (field) {
      'shortcutToggleMute' => _copy(shortcutToggleMute: value),
      'shortcutToggleDeafen' => _copy(shortcutToggleDeafen: value),
      'shortcutToggleAfk' => _copy(shortcutToggleAfk: value),
      'shortcutCloseStream' => _copy(shortcutCloseStream: value),
      _ => _settings,
    };
  }

  /// A copy with one field changed — `AppSettings` is immutable generated
  /// glue, deliberately: the saved file and the UI can never drift by
  /// aliasing the same object.
  settings_api.AppSettings _copy({
    bool? hwEncode,
    int? shareHeight,
    int? shareFps,
    bool? echoCancel,
    int? echoLevel,
    int? noiseLevel,
    String? inputDevice,
    String? outputDevice,
    bool? micAutogain,
    int? micAutogainTargetDb,
    bool? pokeNotifications,
    bool? chatNotifications,
    int? autoDownloadMaxMb,
    String? autoDownloadDir,
    bool? systemTray,
    String? shortcutToggleMute,
    String? shortcutToggleDeafen,
    String? shortcutToggleAfk,
    String? shortcutCloseStream,
  }) {
    final s = _settings;
    return settings_api.AppSettings(
      hwEncode: hwEncode ?? s.hwEncode,
      showSharePreview: s.showSharePreview,
      shareHeight: shareHeight ?? s.shareHeight,
      shareFps: shareFps ?? s.shareFps,
      echoCancel: echoCancel ?? s.echoCancel,
      echoLevel: echoLevel ?? s.echoLevel,
      noiseLevel: noiseLevel ?? s.noiseLevel,
      inputDevice: inputDevice ?? s.inputDevice,
      outputDevice: outputDevice ?? s.outputDevice,
      micAutogain: micAutogain ?? s.micAutogain,
      micAutogainTargetDb: micAutogainTargetDb ?? s.micAutogainTargetDb,
      pokeNotifications: pokeNotifications ?? s.pokeNotifications,
      chatNotifications: chatNotifications ?? s.chatNotifications,
      autoDownloadMaxMb: autoDownloadMaxMb ?? s.autoDownloadMaxMb,
      autoDownloadDir: autoDownloadDir ?? s.autoDownloadDir,
      systemTray: systemTray ?? s.systemTray,
      shortcutToggleMute: shortcutToggleMute ?? s.shortcutToggleMute,
      shortcutToggleDeafen: shortcutToggleDeafen ?? s.shortcutToggleDeafen,
      shortcutToggleAfk: shortcutToggleAfk ?? s.shortcutToggleAfk,
      shortcutCloseStream: shortcutCloseStream ?? s.shortcutCloseStream,
    );
  }

  List<(int, String)> _thresholdItems(int selected) {
    final items = <(int, String)>[
      (0, 'Off'),
      (1, '1 MB'),
      (5, '5 MB'),
      (10, '10 MB'),
      (25, '25 MB'),
      (50, '50 MB'),
      (100, '100 MB'),
    ];
    if (!items.any((item) => item.$1 == selected)) {
      items.add((selected, '$selected MB'));
    }
    items.sort((a, b) => a.$1.compareTo(b.$1));
    return items;
  }

  Widget _downloadFolder() {
    final custom = _settings.autoDownloadDir.trim();
    final resolved = custom.isEmpty ? appDataDir().path : custom;
    return Padding(
      padding: const EdgeInsets.only(top: 2, bottom: 4),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          const Text('Download folder', style: TextStyle(fontSize: 14)),
          const SizedBox(height: 2),
          const Text(
            'Where auto-downloaded attachments are saved. The default is '
            'the Parley folder itself; choose another folder to keep them '
            'somewhere else.',
            style: TextStyle(color: Colors.white38, fontSize: 11),
          ),
          const SizedBox(height: 6),
          Container(
            width: double.infinity,
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
            decoration: BoxDecoration(
              color: barSurface,
              borderRadius: BorderRadius.circular(6),
              border: Border.all(color: Colors.white12),
            ),
            child: Text(
              resolved,
              style: const TextStyle(fontSize: 12, fontFamily: 'monospace'),
            ),
          ),
          const SizedBox(height: 6),
          Wrap(
            spacing: 8,
            runSpacing: 4,
            children: [
              OutlinedButton.icon(
                key: const Key('download-folder-choose'),
                onPressed: _chooseDownloadFolder,
                icon: const Icon(Icons.folder_open, size: 16),
                label: const Text('Choose folder…'),
              ),
              if (custom.isNotEmpty)
                TextButton(
                  key: const Key('download-folder-reset'),
                  onPressed: () => _update(_copy(autoDownloadDir: '')),
                  child: const Text('Use Parley folder'),
                ),
            ],
          ),
        ],
      ),
    );
  }

  /// A discrete slider: the labels are what the user picks, the integer is
  /// what crosses the bridge. `onChanged` previews locally while dragging;
  /// `onChangeEnd` persists once, so a drag does not write the file per pixel.
  Widget _levelSlider({
    required String label,
    required String caption,
    required int value,
    required int min,
    required List<String> names,
    required ValueChanged<int> onChanged,
    required ValueChanged<int> onChangeEnd,
  }) {
    return Padding(
      padding: const EdgeInsets.only(top: 2, bottom: 8),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Expanded(
                child: Text(label, style: const TextStyle(fontSize: 14)),
              ),
              Text(
                names[value - min],
                style: const TextStyle(color: Colors.white70, fontSize: 12),
              ),
            ],
          ),
          Slider(
            value: value.toDouble(),
            min: min.toDouble(),
            max: (min + names.length - 1).toDouble(),
            divisions: names.length - 1,
            label: names[value - min],
            onChanged: (v) => onChanged(v.round()),
            onChangeEnd: (v) => onChangeEnd(v.round()),
          ),
          Text(
            caption,
            style: const TextStyle(color: Colors.white38, fontSize: 11),
          ),
        ],
      ),
    );
  }

  List<(String, String)> _deviceItems(List<String> names, String selected) {
    final seen = <String>{''};
    final items = <(String, String)>[('', 'System default')];
    for (final name in names) {
      if (name.isNotEmpty && seen.add(name)) items.add((name, name));
    }
    // A saved device may have disappeared since the list was loaded. Keep
    // it visible so the dropdown can render the user's actual value.
    if (selected.isNotEmpty && seen.add(selected)) {
      items.add((selected, '$selected (unavailable)'));
    }
    return items;
  }

  Widget _deviceDropdown({
    required String label,
    required String caption,
    required String value,
    required List<(String, String)> items,
    required ValueChanged<String> onChanged,
  }) {
    return _dropdown<String>(
      label: label,
      caption: caption,
      value: value,
      items: items,
      onChanged: onChanged,
    );
  }

  Widget _section(ThemeData theme, String title) {
    return Padding(
      padding: const EdgeInsets.only(top: 8, bottom: 4),
      child: Text(
        title.toUpperCase(),
        style: TextStyle(
          color: accentSoft,
          fontSize: 11,
          letterSpacing: 1.2,
          fontWeight: FontWeight.w700,
        ),
      ),
    );
  }

  Widget _dropdown<T>({
    Key? dropdownKey,
    required String label,
    required String caption,
    required T value,
    required List<(T, String)> items,
    required ValueChanged<T> onChanged,
  }) {
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 6),
      child: Row(
        children: [
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(label, style: const TextStyle(fontSize: 14)),
                const SizedBox(height: 2),
                Text(
                  caption,
                  style: const TextStyle(color: Colors.white38, fontSize: 11),
                ),
              ],
            ),
          ),
          const SizedBox(width: 16),
          DropdownButton<T>(
            key: dropdownKey,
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
      ),
    );
  }
}


/// A button that records one key combination. Clicking it waits for the
/// next non-modifier key press; Esc cancels. Validation and overlap checks
/// run in the parent's onRecorded callback.
class ShortcutRecorderButton extends StatefulWidget {
  const ShortcutRecorderButton({
    super.key,
    required this.value,
    required this.onRecorded,
    this.onUnsupported,
    this.onClear,
  });

  final String value;
  final ValueChanged<String> onRecorded;
  final VoidCallback? onUnsupported;
  final VoidCallback? onClear;

  @override
  State<ShortcutRecorderButton> createState() => _ShortcutRecorderButtonState();
}

class _ShortcutRecorderButtonState extends State<ShortcutRecorderButton> {
  final FocusNode _focus = FocusNode(debugLabel: 'shortcut-recorder');
  bool _listening = false;

  @override
  void dispose() {
    _focus.dispose();
    super.dispose();
  }

  void _begin() {
    setState(() => _listening = true);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) _focus.requestFocus();
    });
  }

  void _stop() {
    if (_listening && mounted) setState(() => _listening = false);
  }

  KeyEventResult _onKey(FocusNode node, KeyEvent event) {
    if (!_listening) return KeyEventResult.ignored;
    if (event is! KeyDownEvent) return KeyEventResult.handled;
    if (event.logicalKey == LogicalKeyboardKey.escape) {
      _stop();
      return KeyEventResult.handled;
    }
    if (isModifierKey(event.logicalKey)) {
      // Keep listening while the user holds the modifiers.
      return KeyEventResult.handled;
    }
    final combo = shortcutComboFromEvent(event);
    _stop();
    if (combo == null) {
      widget.onUnsupported?.call();
    } else {
      widget.onRecorded(combo);
    }
    return KeyEventResult.handled;
  }

  @override
  Widget build(BuildContext context) {
    final label = _listening
        ? 'Press keys\u2026 (Esc)'
        : widget.value.isEmpty
        ? 'Set shortcut'
        : formatShortcut(widget.value);
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        Focus(
          focusNode: _focus,
          onKeyEvent: _onKey,
          onFocusChange: (hasFocus) {
            if (!hasFocus && _listening) _stop();
          },
          child: OutlinedButton.icon(
            key: const Key('shortcut-set-button'),
            onPressed: _listening ? _stop : _begin,
            icon: Icon(
              _listening ? Icons.keyboard : Icons.keyboard_outlined,
              size: 16,
            ),
            label: Text(label),
            style: OutlinedButton.styleFrom(
              foregroundColor: _listening ? Colors.amberAccent : null,
              side: _listening
                  ? const BorderSide(color: Colors.amberAccent)
                  : null,
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
            ),
          ),
        ),
        if (widget.onClear != null)
          IconButton(
            key: const Key('shortcut-clear-button'),
            tooltip: 'Clear shortcut',
            icon: const Icon(Icons.close, size: 16),
            visualDensity: VisualDensity.compact,
            onPressed: widget.onClear,
          ),
      ],
    );
  }
}
