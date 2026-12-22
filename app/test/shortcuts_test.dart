import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:parley/src/shortcuts.dart';

void main() {
  test('formats canonical combos for the settings page', () {
    expect(formatShortcut('ctrl+alt+m'), 'Ctrl+Alt+M');
    expect(formatShortcut('alt+ctrl+m'), 'Ctrl+Alt+M');
    expect(formatShortcut('super+shift+f5'), 'Shift+Super+F5');
    expect(formatShortcut('ctrl+space'), 'Ctrl+Space');
    expect(formatShortcut('ctrl+alt+pageup'), 'Ctrl+Alt+PageUp');
    expect(formatShortcut(''), '');
  });

  test('rejects incomplete or unsafe shortcuts', () {
    expect(shortcutValidationError(''), isNull);
    expect(shortcutValidationError('ctrl+alt+m'), isNull);
    expect(shortcutValidationError('alt+shift+1'), isNull);
    expect(shortcutValidationError('super+f12'), isNull);
    expect(shortcutValidationError('m'), isNotNull);
    expect(shortcutValidationError('shift+m'), isNotNull);
    expect(shortcutValidationError('ctrl'), isNotNull);
    expect(shortcutValidationError('ctrl+alt'), isNotNull);
    expect(shortcutValidationError('ctrl+m+n'), isNotNull);
    expect(shortcutValidationError('ctrl+alt+unknown'), isNotNull);
    expect(shortcutValidationError('ctrl+alt+f13'), isNotNull);
  });

  test('finds overlapping shortcuts after normalization', () {
    const others = {
      shortcutToggleDeafen: 'alt+ctrl+m',
      shortcutToggleAfk: '',
    };
    expect(
      shortcutConflict('ctrl+alt+m', others),
      'Toggle deafen',
    );
    expect(shortcutConflict('ctrl+alt+d', others), isNull);
    expect(shortcutConflict('', others), isNull);
  });

  test('modifier keys are not recorded as the main key', () {
    expect(isModifierKey(LogicalKeyboardKey.controlLeft), isTrue);
    expect(isModifierKey(LogicalKeyboardKey.metaRight), isTrue);
    expect(isModifierKey(LogicalKeyboardKey.keyM), isFalse);
  });
}
