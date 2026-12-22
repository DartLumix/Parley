import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:parley/src/rust/api/players.dart';
import 'package:parley/src/theme.dart';
import 'package:parley/src/widgets/share_dialog.dart';

/// The dialogs are the only place a share's caps and audio are chosen.
/// These tests pin the behaviours that matter: the remembered defaults
/// come back unchanged on "Start sharing", a changed choice is what the
/// caller receives (the Rust side treats it as a cap), the audio picker
/// hands back exactly the applications that stayed checked, and both
/// dialogs follow the live audio list while they are open.
void main() {
  /// Pump a host page, open the pre-share dialog, and return a reader for
  /// the value the dialog will hand back once it is dismissed.
  Future<ShareOptions? Function()> open(
    WidgetTester tester, {
    int height = 0,
    int fps = 0,
    List<ShareAudioPlayer> players = const [],
    Future<List<ShareAudioPlayer>?> Function()? refreshPlayers,
  }) async {
    ShareOptions? result;
    await tester.pumpWidget(
      MaterialApp(
        theme: buildParleyTheme(),
        home: Builder(
          builder: (context) => Center(
            child: ElevatedButton(
              onPressed: () async {
                result = await showShareOptionsDialog(
                  context,
                  height: height,
                  fps: fps,
                  players: players,
                  refreshPlayers: refreshPlayers,
                );
              },
              child: const Text('open'),
            ),
          ),
        ),
      ),
    );
    await tester.tap(find.text('open'));
    await tester.pumpAndSettle();
    return () => result;
  }

  testWidgets('defaults pass straight through', (tester) async {
    final result = await open(tester, height: 720, fps: 30);

    expect(find.text('720p'), findsOneWidget);
    expect(find.text('30 fps'), findsOneWidget);

    await tester.tap(find.text('Start sharing'));
    await tester.pumpAndSettle();
    final value = result()!;
    expect(value.height, 720);
    expect(value.fps, 30);
    // No app is playing: the audio switch is off and cannot be armed.
    expect(value.audio, isFalse);
    expect(value.audioPlayers, isEmpty);
    expect(value.audioKnown, isEmpty);
    expect(value.camera, isFalse);
    expect(value.cameraOverlay, isFalse, reason: 'the camera is opt-in');
  });

  testWidgets('screen share can include the camera', (tester) async {
    final result = await open(tester);

    // The first switch is the camera overlay; the audio switch is the
    // disabled one below it when nothing is playing.
    await tester.tap(find.byType(Switch).first);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Start sharing'));
    await tester.pumpAndSettle();
    final value = result()!;
    expect(value.camera, isFalse);
    expect(value.cameraOverlay, isTrue);
  });

  testWidgets('changing both choices returns the new caps', (tester) async {
    final result = await open(tester);

    await tester.tap(find.byType(DropdownButton<int>).first);
    await tester.pumpAndSettle();
    await tester.tap(find.text('480p').last);
    await tester.pumpAndSettle();

    await tester.tap(find.byType(DropdownButton<int>).last);
    await tester.pumpAndSettle();
    await tester.tap(find.text('15 fps').last);
    await tester.pumpAndSettle();

    await tester.tap(find.text('Start sharing'));
    await tester.pumpAndSettle();
    final value = result()!;
    expect(value.height, 480);
    expect(value.fps, 15);
  });

  testWidgets('playing apps are all checked and unchecking one drops it', (
    tester,
  ) async {
    final players = [
      const ShareAudioPlayer(
        id: 101,
        key: 'pid:10:firefox',
        app: 'Firefox',
        description: 'Firefox audio',
      ),
      const ShareAudioPlayer(
        id: 102,
        key: 'pid:11:mpv',
        app: 'mpv',
        description: 'mpv audio',
      ),
    ];
    final result = await open(tester, players: players);

    expect(find.text('Firefox'), findsOneWidget);
    expect(find.text('mpv'), findsOneWidget);
    expect(find.textContaining('Parley itself never is'), findsOneWidget);

    // Uncheck mpv; Firefox stays. The dialog scrolls when the window is
    // small, so bring the row into view first.
    final mpvCheckbox = find.descendant(
      of: find.widgetWithText(CheckboxListTile, 'mpv'),
      matching: find.byType(Checkbox),
    );
    await tester.ensureVisible(mpvCheckbox);
    await tester.pumpAndSettle();
    await tester.tap(mpvCheckbox);
    await tester.pumpAndSettle();

    await tester.tap(find.text('Start sharing'));
    await tester.pumpAndSettle();
    final value = result()!;
    expect(value.audio, isTrue);
    expect(value.audioPlayers, ['pid:10:firefox']);
    // Both rows were on screen when the dialog closed, selected or not:
    // neither counts as a newly spawned stream for the watcher.
    expect(
      value.audioKnown.map((p) => p.key),
      containsAll(['pid:10:firefox', 'pid:11:mpv']),
    );
  });

  testWidgets('audio list refreshes while open and a new stream joins', (
    tester,
  ) async {
    const firefox = ShareAudioPlayer(
      id: 1,
      key: 'pid:10:firefox',
      app: 'Firefox',
      description: 'Firefox audio',
    );
    const spotify = ShareAudioPlayer(
      id: 2,
      key: 'pid:20:spotify',
      app: 'Spotify',
      description: 'Spotify audio',
    );
    var polls = 0;
    final result = await open(
      tester,
      players: const [firefox],
      refreshPlayers: () async {
        polls++;
        return polls <= 1 ? const [firefox] : const [firefox, spotify];
      },
    );

    expect(find.text('Spotify'), findsNothing);
    await tester.pump(shareAudioRefreshInterval);
    await tester.pump();
    await tester.pump();
    // First refresh returns the same player: still nothing new.
    expect(find.text('Spotify'), findsNothing);

    await tester.pump(shareAudioRefreshInterval);
    await tester.pump();
    await tester.pump();
    // The app that started playing after the dialog opened is listed and
    // checked while share audio is on.
    expect(find.text('Spotify'), findsOneWidget);
    final spotifyCheckbox = find.descendant(
      of: find.widgetWithText(CheckboxListTile, 'Spotify'),
      matching: find.byType(Checkbox),
    );
    await tester.ensureVisible(spotifyCheckbox);
    await tester.pumpAndSettle();
    expect(tester.widget<Checkbox>(spotifyCheckbox).value, isTrue);

    await tester.tap(find.text('Start sharing'));
    await tester.pumpAndSettle();
    final value = result()!;
    expect(value.audio, isTrue);
    expect(
      value.audioPlayers,
      containsAll(['pid:10:firefox', 'pid:20:spotify']),
    );
    expect(
      value.audioKnown.map((p) => p.key),
      containsAll(['pid:10:firefox', 'pid:20:spotify']),
    );
  });

  testWidgets('a stream spawning into an empty dialog enables audio', (
    tester,
  ) async {
    const firefox = ShareAudioPlayer(
      id: 1,
      key: 'pid:10:firefox',
      app: 'Firefox',
      description: 'Firefox audio',
    );
    final result = await open(
      tester,
      refreshPlayers: () async => const [firefox],
    );

    expect(find.textContaining('new playback appears here'), findsOneWidget);
    await tester.pump(shareAudioRefreshInterval);
    await tester.pump();
    await tester.pump();
    expect(find.text('Firefox'), findsOneWidget);

    await tester.tap(find.text('Start sharing'));
    await tester.pumpAndSettle();
    final value = result()!;
    expect(value.audio, isTrue);
    expect(value.audioPlayers, ['pid:10:firefox']);
  });

  testWidgets('camera source hides audio and is returned', (tester) async {
    final players = [
      const ShareAudioPlayer(
        id: 101,
        key: 'pid:10:firefox',
        app: 'Firefox',
        description: 'audio',
      ),
    ];
    final result = await open(tester, players: players);

    await tester.tap(find.byType(DropdownButton<bool>));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Camera').last);
    await tester.pumpAndSettle();

    expect(find.text('Share audio'), findsNothing);
    expect(find.text('Firefox'), findsNothing);

    await tester.tap(find.text('Start camera'));
    await tester.pumpAndSettle();
    final value = result()!;
    expect(value.camera, isTrue);
    expect(
      value.cameraOverlay,
      isFalse,
      reason: 'a camera share has no screen',
    );
    expect(value.audio, isFalse);
    expect(value.audioPlayers, isEmpty);
    expect(value.audioKnown, isEmpty);
  });

  testWidgets('cancel means no share', (tester) async {
    final result = await open(tester);

    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(result(), isNull);
  });

  testWidgets('manage dialog applies cap and audio edits immediately', (
    tester,
  ) async {
    const firefox = ShareAudioPlayer(
      id: 1,
      key: 'pid:10:firefox',
      app: 'Firefox',
      description: 'Firefox audio',
    );
    final changes =
        <({int height, int fps, bool audio, List<String> audioPlayers})>[];
    var stopped = false;
    await tester.pumpWidget(
      MaterialApp(
        theme: buildParleyTheme(),
        home: Builder(
          builder: (context) => Center(
            child: ElevatedButton(
              onPressed: () {
                showManageShareDialog(
                  context,
                  settings: (
                    height: 1080,
                    fps: 30,
                    audio: true,
                    audioPlayers: {'pid:10:firefox'},
                    camera: false,
                    cameraOverlay: true,
                  ),
                  players: const [firefox],
                  refreshPlayers: () async => const [firefox],
                  onChanged: ({
                    required int height,
                    required int fps,
                    required bool audio,
                    required List<String> audioPlayers,
                  }) async {
                    changes.add((
                      height: height,
                      fps: fps,
                      audio: audio,
                      audioPlayers: audioPlayers,
                    ));
                  },
                  onStop: () => stopped = true,
                );
              },
              child: const Text('manage'),
            ),
          ),
        ),
      ),
    );
    await tester.tap(find.text('manage'));
    await tester.pumpAndSettle();

    expect(find.text('Manage stream'), findsOneWidget);
    expect(find.text('Screen'), findsOneWidget);
    expect(find.text('On'), findsOneWidget);
    expect(find.text('1080p'), findsOneWidget);
    expect(find.text('30 fps'), findsOneWidget);
    final checkbox = find.descendant(
      of: find.widgetWithText(CheckboxListTile, 'Firefox'),
      matching: find.byType(Checkbox),
    );
    expect(tester.widget<Checkbox>(checkbox).value, isTrue);

    // Resolution changes apply immediately, carrying the other settings.
    await tester.tap(find.text('1080p'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('720p').last);
    await tester.pumpAndSettle();
    expect(changes.last.height, 720);
    expect(changes.last.fps, 30);
    expect(changes.last.audio, isTrue);
    expect(changes.last.audioPlayers, ['pid:10:firefox']);

    // Unchecking the last app keeps audio on with an empty list: silence,
    // not a fallback to the system output.
    await tester.ensureVisible(checkbox);
    await tester.pumpAndSettle();
    await tester.tap(checkbox);
    await tester.pumpAndSettle();
    expect(changes.last.audio, isTrue);
    expect(changes.last.audioPlayers, isEmpty);

    await tester.tap(find.text('Stop sharing'));
    await tester.pumpAndSettle();
    expect(stopped, isTrue);
    expect(find.text('Manage stream'), findsNothing);
  });

  testWidgets('manage dialog lists a newly spawned app unchecked', (
    tester,
  ) async {
    const firefox = ShareAudioPlayer(
      id: 1,
      key: 'pid:10:firefox',
      app: 'Firefox',
      description: 'Firefox audio',
    );
    const spotify = ShareAudioPlayer(
      id: 2,
      key: 'pid:20:spotify',
      app: 'Spotify',
      description: 'Spotify audio',
    );
    final changes = <List<String>>[];
    var polls = 0;
    await tester.pumpWidget(
      MaterialApp(
        theme: buildParleyTheme(),
        home: Builder(
          builder: (context) => Center(
            child: ElevatedButton(
              onPressed: () {
                showManageShareDialog(
                  context,
                  settings: (
                    height: 0,
                    fps: 0,
                    audio: true,
                    audioPlayers: {'pid:10:firefox'},
                    camera: false,
                    cameraOverlay: false,
                  ),
                  players: const [firefox],
                  refreshPlayers: () async {
                    polls++;
                    return polls <= 1
                        ? const [firefox]
                        : const [firefox, spotify];
                  },
                  onChanged: ({
                    required int height,
                    required int fps,
                    required bool audio,
                    required List<String> audioPlayers,
                  }) async {
                    changes.add(audioPlayers);
                  },
                  onStop: () {},
                );
              },
              child: const Text('manage'),
            ),
          ),
        ),
      ),
    );
    await tester.tap(find.text('manage'));
    await tester.pumpAndSettle();
    expect(find.text('Spotify'), findsNothing);

    await tester.pump(shareAudioRefreshInterval);
    await tester.pump();
    await tester.pump();
    await tester.pump(shareAudioRefreshInterval);
    await tester.pump();
    await tester.pump();
    expect(find.text('Spotify'), findsOneWidget);

    final spotifyCheckbox = find.descendant(
      of: find.widgetWithText(CheckboxListTile, 'Spotify'),
      matching: find.byType(Checkbox),
    );
    await tester.ensureVisible(spotifyCheckbox);
    await tester.pumpAndSettle();
    expect(
      tester.widget<Checkbox>(spotifyCheckbox).value,
      isFalse,
      reason: 'a new stream is opt-in, not auto-included',
    );
    await tester.tap(spotifyCheckbox);
    await tester.pumpAndSettle();
    expect(changes.last, containsAll(['pid:10:firefox', 'pid:20:spotify']));
  });

  testWidgets('manage dialog follows an include action from outside', (
    tester,
  ) async {
    const firefox = ShareAudioPlayer(
      id: 1,
      key: 'pid:10:firefox',
      app: 'Firefox',
      description: 'Firefox audio',
    );
    const spotify = ShareAudioPlayer(
      id: 2,
      key: 'pid:20:spotify',
      app: 'Spotify',
      description: 'Spotify audio',
    );
    final audioState = ValueNotifier<ShareAudioState>((
      audio: false,
      keys: const <String>{},
    ));
    addTearDown(audioState.dispose);
    await tester.pumpWidget(
      MaterialApp(
        theme: buildParleyTheme(),
        home: Builder(
          builder: (context) => Center(
            child: ElevatedButton(
              onPressed: () {
                showManageShareDialog(
                  context,
                  settings: (
                    height: 0,
                    fps: 0,
                    audio: false,
                    audioPlayers: const <String>{},
                    camera: false,
                    cameraOverlay: false,
                  ),
                  players: const [firefox, spotify],
                  audioState: audioState,
                  refreshPlayers: () async => const [firefox, spotify],
                  onChanged: ({
                    required int height,
                    required int fps,
                    required bool audio,
                    required List<String> audioPlayers,
                  }) async {},
                  onStop: () {},
                );
              },
              child: const Text('manage'),
            ),
          ),
        ),
      ),
    );
    await tester.tap(find.text('manage'));
    await tester.pumpAndSettle();
    expect(tester.widget<Switch>(find.byType(Switch)).value, isFalse);

    // A notification's Include action updates the shared audio state while
    // the dialog is open: the switch and checkbox follow it.
    audioState.value = (audio: true, keys: {'pid:20:spotify'});
    await tester.pumpAndSettle();
    expect(tester.widget<Switch>(find.byType(Switch)).value, isTrue);
    final firefoxCheckbox = find.descendant(
      of: find.widgetWithText(CheckboxListTile, 'Firefox'),
      matching: find.byType(Checkbox),
    );
    final spotifyCheckbox = find.descendant(
      of: find.widgetWithText(CheckboxListTile, 'Spotify'),
      matching: find.byType(Checkbox),
    );
    await tester.ensureVisible(spotifyCheckbox);
    await tester.pumpAndSettle();
    expect(tester.widget<Checkbox>(firefoxCheckbox).value, isFalse);
    expect(tester.widget<Checkbox>(spotifyCheckbox).value, isTrue);

    await tester.tap(find.text('Close'));
    await tester.pumpAndSettle();
  });

  testWidgets('manage dialog for a camera share shows no audio controls', (
    tester,
  ) async {
    await tester.pumpWidget(
      MaterialApp(
        theme: buildParleyTheme(),
        home: Builder(
          builder: (context) => Center(
            child: ElevatedButton(
              onPressed: () {
                showManageShareDialog(
                  context,
                  settings: (
                    height: 720,
                    fps: 30,
                    audio: false,
                    audioPlayers: const <String>{},
                    camera: true,
                    cameraOverlay: false,
                  ),
                  audioSupported: false,
                  refreshPlayers: () async => const [],
                  onChanged: ({
                    required int height,
                    required int fps,
                    required bool audio,
                    required List<String> audioPlayers,
                  }) async {},
                  onStop: () {},
                );
              },
              child: const Text('manage'),
            ),
          ),
        ),
      ),
    );
    await tester.tap(find.text('manage'));
    await tester.pumpAndSettle();
    expect(find.text('Camera'), findsOneWidget);
    expect(find.text('Share audio'), findsNothing);
    expect(find.text('720p'), findsOneWidget);
  });
}
