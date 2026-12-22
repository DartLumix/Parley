import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:parley/src/rust/api/settings.dart';
import 'package:parley/src/widgets/settings_page.dart';
import 'package:parley/src/theme.dart';

/// The settings page's job is to move one persisted value per interaction
/// and never to leave the UI and the file disagreeing. The Rust half is
/// injected, so these tests are about the wiring — the round-trip through
/// `settings.toml` is covered by the Rust test next to the module.
void main() {
  const initial = AppSettings(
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

  Future<AudioDevices> devices() async => const AudioDevices(
    inputs: ['USB Mic', 'Built-in Mic'],
    outputs: ['Headphones', 'Speakers'],
  );

  Widget host(
    List<AppSettings> saved, {
    bool hw = true,
    Future<String?> Function()? pickDirectory,
  }) {
    return MaterialApp(
      theme: buildParleyTheme(),
      home: SettingsPage(
        settings: initial,
        hwEncodeSupported: hw,
        server: 'chat.example:4443',
        user: 'elliot',
        onSave: (s) async => saved.add(s),
        loadAudioDevices: devices,
        pickDirectory: pickDirectory,
      ),
    );
  }

  testWidgets('toggling a switch persists exactly that change', (tester) async {
    final saved = <AppSettings>[];
    await tester.pumpWidget(host(saved));
    await tester.pumpAndSettle();

    await tester.tap(find.text('Echo cancellation'));
    await tester.pumpAndSettle();

    expect(saved, hasLength(1));
    expect(saved.single.echoCancel, isFalse);
    // Everything else is carried over, not reset to defaults.
    expect(saved.single.shareHeight, initial.shareHeight);
    expect(saved.single.showSharePreview, initial.showSharePreview);
  });

  testWidgets('the preview lives on the screen tile, not in Settings', (
    tester,
  ) async {
    await tester.pumpWidget(host(<AppSettings>[]));
    await tester.pumpAndSettle();
    expect(find.text('Show my own stream while sharing'), findsNothing);
    expect(find.textContaining('small preview'), findsNothing);
  });

  testWidgets('resolution and frame-rate choices persist', (tester) async {
    final saved = <AppSettings>[];
    await tester.pumpWidget(host(saved));
    await tester.pumpAndSettle();

    // Open the resolution and frame-rate dropdowns by key (new settings
    // add more int dropdowns to the page).
    await tester.tap(find.byKey(const Key('share-height-dropdown')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('720p').last);
    await tester.pumpAndSettle();

    expect(saved.last.shareHeight, 720);

    await tester.tap(find.byKey(const Key('share-fps-dropdown')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('30 fps').last);
    await tester.pumpAndSettle();

    expect(saved.last.shareFps, 30);
    expect(saved.last.shareHeight, 720, reason: 'the two choices compose');
  });

  testWidgets('auto-download threshold and folder persist', (tester) async {
    final saved = <AppSettings>[];
    await tester.pumpWidget(
      host(saved, pickDirectory: () async => '/tmp/parley-picked'),
    );
    await tester.pumpAndSettle();

    await tester.scrollUntilVisible(
      find.text('Auto-download files under'),
      200,
    );
    await tester.tap(find.byKey(const Key('auto-download-threshold')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('5 MB').last);
    await tester.pumpAndSettle();
    expect(saved.last.autoDownloadMaxMb, 5);
    expect(saved.last.autoDownloadDir, '');

    await tester.scrollUntilVisible(
      find.byKey(const Key('download-folder-choose')),
      200,
    );
    await tester.tap(find.byKey(const Key('download-folder-choose')));
    await tester.pumpAndSettle();
    expect(saved.last.autoDownloadDir, '/tmp/parley-picked');
    expect(saved.last.autoDownloadMaxMb, 5, reason: 'the two compose');

    // The custom folder is shown and can be reset to the Parley folder.
    expect(find.text('/tmp/parley-picked'), findsOneWidget);
    await tester.scrollUntilVisible(
      find.byKey(const Key('download-folder-reset')),
      200,
    );
    await tester.tap(find.byKey(const Key('download-folder-reset')));
    await tester.pumpAndSettle();
    expect(saved.last.autoDownloadDir, '');
    expect(saved.last.autoDownloadMaxMb, 5);
  });

  testWidgets('the account section shows the live session and sign-out', (
    tester,
  ) async {
    var signedOut = false;
    await tester.pumpWidget(
      MaterialApp(
        theme: buildParleyTheme(),
        home: SettingsPage(
          settings: initial,
          hwEncodeSupported: false,
          server: 'chat.example:4443',
          user: 'elliot',
          onSave: (_) async {},
          loadAudioDevices: devices,
          onSignOut: () async => signedOut = true,
        ),
      ),
    );
    await tester.pumpAndSettle();

    await tester.scrollUntilVisible(find.text('chat.example:4443'), 200);
    expect(find.text('chat.example:4443'), findsOneWidget);
    await tester.scrollUntilVisible(find.text('Signed in as'), 200);
    expect(find.text('elliot'), findsOneWidget);
    // No hardware switch when the build has no VAAPI backend.
    expect(find.text('Hardware encoding'), findsNothing);

    // The account section is at the bottom of a scrollable page.
    await tester.scrollUntilVisible(find.text('Sign out'), 200);
    await tester.tap(find.text('Sign out'));
    await tester.pumpAndSettle();
    expect(signedOut, isTrue);
  });

  testWidgets('input and output devices persist by their exact names', (
    tester,
  ) async {
    final saved = <AppSettings>[];
    await tester.pumpWidget(host(saved));
    await tester.pumpAndSettle();

    await tester.tap(find.byType(DropdownButton<String>).first);
    await tester.pumpAndSettle();
    await tester.tap(find.text('USB Mic').last);
    await tester.pumpAndSettle();
    expect(saved.last.inputDevice, 'USB Mic');

    await tester.tap(find.byType(DropdownButton<String>).last);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Speakers').last);
    await tester.pumpAndSettle();
    expect(saved.last.outputDevice, 'Speakers');
    expect(saved.last.inputDevice, 'USB Mic', reason: 'the two compose');
  });

  testWidgets('auto gain is opt-in and its target is saved on release', (
    tester,
  ) async {
    final saved = <AppSettings>[];
    await tester.pumpWidget(host(saved));
    await tester.pumpAndSettle();

    await tester.scrollUntilVisible(find.text('Microphone auto gain'), 200);
    await tester.tap(find.text('Microphone auto gain'));
    await tester.pumpAndSettle();
    expect(saved.last.micAutogain, isTrue);
    await tester.scrollUntilVisible(find.text('Target level'), 200);
    expect(find.text('Target level'), findsOneWidget);

    await tester.drag(find.byType(Slider).last, const Offset(-80, 0));
    await tester.pumpAndSettle();
    expect(saved.last.micAutogainTargetDb, lessThan(-18));
    expect(saved.last.micAutogainTargetDb, greaterThanOrEqualTo(-36));
  });

  testWidgets('chat notifications can be turned off and persist', (
    tester,
  ) async {
    final saved = <AppSettings>[];
    await tester.pumpWidget(host(saved));
    await tester.pumpAndSettle();

    await tester.scrollUntilVisible(find.text('Chat notifications'), 200);
    await tester.tap(find.text('Chat notifications'));
    await tester.pumpAndSettle();

    expect(saved.last.chatNotifications, isFalse);
    expect(saved.last.pokeNotifications, initial.pokeNotifications);
    expect(saved.last.echoCancel, initial.echoCancel, reason: 'one control');
  });

  testWidgets('poke system notifications are opt-in and persisted', (
    tester,
  ) async {
    final saved = <AppSettings>[];
    await tester.pumpWidget(host(saved));
    await tester.pumpAndSettle();

    await tester.scrollUntilVisible(find.text('Poke notifications'), 200);
    await tester.tap(find.text('Poke notifications'));
    await tester.pumpAndSettle();

    expect(saved.last.pokeNotifications, isTrue);
    expect(saved.last.echoCancel, initial.echoCancel, reason: 'one control');
  });


  testWidgets('the opt-in tray switch persists and stays off by default', (
    tester,
  ) async {
    final saved = <AppSettings>[];
    await tester.pumpWidget(host(saved));
    await tester.pumpAndSettle();

    await tester.scrollUntilVisible(
      find.byKey(const Key('system-tray-switch')),
      200,
    );
    expect(find.text('SYSTEM TRAY'), findsOneWidget);
    final tile = tester.widget<SwitchListTile>(
      find.byKey(const Key('system-tray-switch')),
    );
    expect(tile.value, isFalse);

    await tester.tap(find.byKey(const Key('system-tray-switch')));
    await tester.pumpAndSettle();
    expect(saved.last.systemTray, isTrue);
    expect(saved.last.shortcutToggleMute, '');
    expect(saved.last.pokeNotifications, initial.pokeNotifications);
  });

  testWidgets('shortcut recorder saves combos and rejects overlaps', (
    tester,
  ) async {
    final saved = <AppSettings>[];
    await tester.pumpWidget(host(saved));
    await tester.pumpAndSettle();

    await tester.scrollUntilVisible(find.text('Toggle mute'), 200);
    expect(find.text('KEYBOARD SHORTCUTS'), findsOneWidget);
    expect(find.text('Set shortcut'), findsWidgets);

    await tester.tap(
      find.descendant(
        of: find.byKey(const Key('shortcut-recorder-shortcutToggleMute')),
        matching: find.byType(OutlinedButton),
      ),
    );
    await tester.pumpAndSettle();
    await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
    await tester.sendKeyDownEvent(LogicalKeyboardKey.altLeft);
    await tester.sendKeyDownEvent(LogicalKeyboardKey.keyM);
    await tester.pumpAndSettle();
    await tester.sendKeyUpEvent(LogicalKeyboardKey.keyM);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.altLeft);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
    await tester.pumpAndSettle();
    expect(saved.last.shortcutToggleMute, 'ctrl+alt+m');

    await tester.scrollUntilVisible(find.text('Toggle deafen'), 200);
    await tester.tap(
      find.descendant(
        of: find.byKey(const Key('shortcut-recorder-shortcutToggleDeafen')),
        matching: find.byType(OutlinedButton),
      ),
    );
    await tester.pumpAndSettle();
    await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
    await tester.sendKeyDownEvent(LogicalKeyboardKey.altLeft);
    await tester.sendKeyDownEvent(LogicalKeyboardKey.keyM);
    await tester.pumpAndSettle();
    await tester.sendKeyUpEvent(LogicalKeyboardKey.keyM);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.altLeft);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
    await tester.pumpAndSettle();
    expect(saved.last.shortcutToggleDeafen, '');
    expect(find.textContaining('already used by Toggle mute'), findsOneWidget);

    await tester.scrollUntilVisible(
      find.byKey(const Key('shortcut-recorder-shortcutToggleMute')),
      -200,
    );
    await tester.tap(
      find.descendant(
        of: find.byKey(const Key('shortcut-recorder-shortcutToggleMute')),
        matching: find.byKey(const Key('shortcut-clear-button')),
      ),
    );
    await tester.pumpAndSettle();
    expect(saved.last.shortcutToggleMute, '');
  });

  testWidgets('shortcut recorder says when a combo lacks a real modifier', (
    tester,
  ) async {
    final saved = <AppSettings>[];
    await tester.pumpWidget(host(saved));
    await tester.pumpAndSettle();

    await tester.scrollUntilVisible(find.text('Toggle AFK'), 200);
    await tester.tap(
      find.descendant(
        of: find.byKey(const Key('shortcut-recorder-shortcutToggleAfk')),
        matching: find.byType(OutlinedButton),
      ),
    );
    await tester.pumpAndSettle();
    await tester.sendKeyDownEvent(LogicalKeyboardKey.shiftLeft);
    await tester.sendKeyDownEvent(LogicalKeyboardKey.keyA);
    await tester.pumpAndSettle();
    await tester.sendKeyUpEvent(LogicalKeyboardKey.keyA);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.shiftLeft);
    await tester.pumpAndSettle();
    expect(saved, isEmpty);
    expect(find.textContaining('Use Ctrl, Alt or Super'), findsOneWidget);
  });

  testWidgets('echo and noise strength are separate persisted levels', (
    tester,
  ) async {
    final saved = <AppSettings>[];
    await tester.pumpWidget(host(saved));
    await tester.pumpAndSettle();

    await tester.scrollUntilVisible(find.text('Noise reduction'), 200);
    expect(find.text('Noise reduction'), findsOneWidget);
    // The label can be at the viewport edge while its slider is still below
    // it; bring the control itself into view before dragging.
    await tester.ensureVisible(find.byType(Slider).last);
    await tester.pumpAndSettle();
    await tester.drag(find.byType(Slider).last, const Offset(-120, 0));
    await tester.pumpAndSettle();
    expect(saved.last.noiseLevel, lessThan(initial.noiseLevel));
    expect(
      saved.last.echoLevel,
      initial.echoLevel,
      reason: 'changing noise must not change echo strength',
    );
  });
}
