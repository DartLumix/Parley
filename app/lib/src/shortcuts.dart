//! System-wide keyboard shortcuts.
//!
//! Settings stores four normalized combo strings (`ctrl+alt+m`, empty =
//! unbound). This file owns the combo format, the recording helpers and
//! the overlap checks. Registration is native: on Linux through the XDG
//! GlobalShortcuts portal (Rust bridge, `api/shortcuts.rs`), on Windows
//! through `RegisterHotKey` in the runner. Mobile has no shortcuts.

import 'dart:io' show Platform;

import 'package:flutter/services.dart';

import 'app_log.dart';
import 'rust/api/settings.dart' as settings_api;
import 'rust/api/shortcuts.dart' as shortcuts_api;

/// Platforms that support global shortcuts. Mobile is deliberately out.
bool get shortcutsSupported => Platform.isLinux || Platform.isWindows;

/// The Windows runner's shortcut channel (`windows/runner/flutter_window.cpp`).
const MethodChannel shortcutsChannel = MethodChannel('parley/shortcuts');

/// Action ids shared with the native side and the portal module.
const String shortcutToggleMute = 'toggle_mute';
const String shortcutToggleDeafen = 'toggle_deafen';
const String shortcutToggleAfk = 'toggle_afk';
const String shortcutCloseStream = 'close_stream';

/// Human names, also shown in the desktop portal's shortcut dialog.
const Map<String, String> shortcutLabels = {
  shortcutToggleMute: 'Toggle mute',
  shortcutToggleDeafen: 'Toggle deafen',
  shortcutToggleAfk: 'Toggle AFK',
  shortcutCloseStream: 'Close my stream (sender)',
};

/// Settings fields in the same order as [shortcutLabels].
const List<String> shortcutSettingFields = [
  'shortcutToggleMute',
  'shortcutToggleDeafen',
  'shortcutToggleAfk',
  'shortcutCloseStream',
];

const List<String> _modifierOrder = ['ctrl', 'alt', 'shift', 'super'];

const Map<String, String> _specialKeys = {
  'space': 'Space',
  'enter': 'Enter',
  'tab': 'Tab',
  'escape': 'Esc',
  'backspace': 'Backspace',
  'delete': 'Delete',
  'insert': 'Insert',
  'home': 'Home',
  'end': 'End',
  'pageup': 'PageUp',
  'pagedown': 'PageDown',
  'up': 'Up',
  'down': 'Down',
  'left': 'Left',
  'right': 'Right',
  'printscreen': 'Print Screen',
  'pause': 'Pause',
};

final Map<PhysicalKeyboardKey, String> _physicalKeyTokens = {
  for (var i = 0; i < 26; i++)
    PhysicalKeyboardKey(0x00070004 + i):
        String.fromCharCode(97 + i), // keyA..keyZ
  for (var i = 0; i < 9; i++)
    PhysicalKeyboardKey(0x0007001e + i): '${i + 1}', // digit1..digit9
  PhysicalKeyboardKey.digit0: '0',
  for (var i = 1; i <= 12; i++)
    PhysicalKeyboardKey(0x0007003a + (i - 1)): 'f$i', // f1..f12
  PhysicalKeyboardKey.space: 'space',
  PhysicalKeyboardKey.enter: 'enter',
  PhysicalKeyboardKey.tab: 'tab',
  PhysicalKeyboardKey.escape: 'escape',
  PhysicalKeyboardKey.backspace: 'backspace',
  PhysicalKeyboardKey.delete: 'delete',
  PhysicalKeyboardKey.insert: 'insert',
  PhysicalKeyboardKey.home: 'home',
  PhysicalKeyboardKey.end: 'end',
  PhysicalKeyboardKey.pageUp: 'pageup',
  PhysicalKeyboardKey.pageDown: 'pagedown',
  PhysicalKeyboardKey.arrowUp: 'up',
  PhysicalKeyboardKey.arrowDown: 'down',
  PhysicalKeyboardKey.arrowLeft: 'left',
  PhysicalKeyboardKey.arrowRight: 'right',
  PhysicalKeyboardKey.printScreen: 'printscreen',
  PhysicalKeyboardKey.pause: 'pause',
};

/// Build the normalized combo for a key-down event, or null when the
/// event is only a modifier (recording keeps listening) or an unsupported
/// key. Modifiers are read from the live keyboard state so pressing the
/// main key after holding Ctrl+Alt still sees both modifiers.
String? shortcutComboFromEvent(KeyEvent event) {
  if (event is! KeyDownEvent) return null;
  final key = _physicalKeyTokens[event.physicalKey];
  if (key == null) return null;
  final kb = HardwareKeyboard.instance;
  final mods = <String>[];
  if (kb.isControlPressed) mods.add('ctrl');
  if (kb.isAltPressed) mods.add('alt');
  if (kb.isShiftPressed) mods.add('shift');
  if (kb.isMetaPressed) mods.add('super');
  if (mods.isEmpty) return key;
  return [...mods, key].join('+');
}

/// True for keys that only change the modifier state (the recorder waits
/// for the next real key instead of rejecting the press).
bool isModifierKey(LogicalKeyboardKey key) =>
    key == LogicalKeyboardKey.controlLeft ||
    key == LogicalKeyboardKey.controlRight ||
    key == LogicalKeyboardKey.altLeft ||
    key == LogicalKeyboardKey.altRight ||
    key == LogicalKeyboardKey.shiftLeft ||
    key == LogicalKeyboardKey.shiftRight ||
    key == LogicalKeyboardKey.metaLeft ||
    key == LogicalKeyboardKey.metaRight ||
    key == LogicalKeyboardKey.superKey;

List<String> _comboParts(String combo) => combo
    .trim()
    .toLowerCase()
    .split('+')
    .map((p) => p.trim())
    .where((p) => p.isNotEmpty)
    .toList();

/// Normalize a combo's spelling; returns the input unchanged when it is
/// empty or malformed enough that validation rejects it later.
String normalizeShortcut(String combo) {
  final parts = _comboParts(combo);
  if (parts.isEmpty) return '';
  final mods = <String>[];
  final keys = <String>[];
  for (final part in parts) {
    if (_modifierOrder.contains(part)) {
      mods.add(part);
    } else {
      keys.add(part);
    }
  }
  if (keys.length != 1) return combo.trim().toLowerCase();
  final ordered = [
    for (final m in _modifierOrder)
      if (mods.contains(m)) m,
    keys.single,
  ];
  return ordered.join('+');
}

bool _isSupportedKey(String key) {
  if (key.length == 1) {
    final code = key.codeUnitAt(0);
    return (code >= 97 && code <= 122) || (code >= 48 && code <= 57);
  }
  if (_specialKeys.containsKey(key)) return true;
  if (key.startsWith('f')) {
    final n = int.tryParse(key.substring(1));
    return n != null && n >= 1 && n <= 12;
  }
  return false;
}

/// Why a combo cannot be saved, or null when it is valid. A global
/// shortcut needs Ctrl, Alt or Super (Shift alone would steal ordinary
/// typing keys everywhere) plus one supported non-modifier key.
String? shortcutValidationError(String combo) {
  final parts = _comboParts(combo);
  if (parts.isEmpty) return null; // empty means unbound
  final mods = <String>{};
  final keys = <String>[];
  for (final part in parts) {
    if (_modifierOrder.contains(part)) {
      if (!mods.add(part)) {
        return 'Use each modifier only once.';
      }
    } else {
      keys.add(part);
    }
  }
  if (keys.isEmpty) {
    return 'Press a key together with the modifier.';
  }
  if (keys.length > 1) {
    return 'Use only one non-modifier key.';
  }
  if (!mods.contains('ctrl') && !mods.contains('alt') && !mods.contains('super')) {
    return 'Use Ctrl, Alt or Super with another key.';
  }
  if (!_isSupportedKey(keys.single)) {
    return 'That key is not supported. Use a letter, digit, F1-F12, arrow or navigation key.';
  }
  return null;
}

/// Display label for a stored combo (`Ctrl+Alt+M`, `Super+F5`).
String formatShortcut(String combo) {
  final normalized = normalizeShortcut(combo);
  if (normalized.isEmpty) return '';
  final parts = normalized.split('+');
  final key = parts.removeLast();
  final labels = <String>[];
  for (final mod in parts) {
    labels.add(switch (mod) {
      'ctrl' => 'Ctrl',
      'alt' => 'Alt',
      'shift' => 'Shift',
      'super' => 'Super',
      _ => mod,
    });
  }
  if (_specialKeys.containsKey(key)) {
    labels.add(_specialKeys[key]!);
  } else if (key.startsWith('f') && key.length > 1) {
    labels.add('F${key.substring(1).toUpperCase()}');
  } else {
    labels.add(key.toUpperCase());
  }
  return labels.join('+');
}

/// The label of another action already using [combo], or null when the
/// combo is free. [others] maps action id -> stored combo.
String? shortcutConflict(
  String combo,
  Map<String, String> others, {
  Map<String, String> labels = shortcutLabels,
}) {
  final target = normalizeShortcut(combo);
  if (target.isEmpty) return null;
  for (final entry in others.entries) {
    if (normalizeShortcut(entry.value) == target) {
      return labels[entry.key] ?? entry.key;
    }
  }
  return null;
}

/// Build the four stored combos as an action-id -> combo map.
Map<String, String> shortcutMapFromSettings(settings_api.AppSettings s) => {
  shortcutToggleMute: s.shortcutToggleMute,
  shortcutToggleDeafen: s.shortcutToggleDeafen,
  shortcutToggleAfk: s.shortcutToggleAfk,
  shortcutCloseStream: s.shortcutCloseStream,
};

/// Apply the stored shortcuts to the native side. Linux registers them
/// with the GlobalShortcuts portal through the Rust bridge; Windows asks
/// the runner to (re)register its hotkeys. Returns an error text or null.
Future<String?> applyGlobalShortcuts(settings_api.AppSettings settings) async {
  if (!shortcutsSupported) return null;
  final map = shortcutMapFromSettings(settings);
  final normalized = <String, String>{
    for (final entry in map.entries) entry.key: normalizeShortcut(entry.value),
  };
  if (Platform.isLinux) {
    final bindings = [
      for (final entry in normalized.entries)
        if (entry.value.isNotEmpty)
          shortcuts_api.ShortcutBinding(
            id: entry.key,
            label: shortcutLabels[entry.key] ?? entry.key,
            trigger: entry.value,
          ),
    ];
    try {
      await shortcuts_api.registerGlobalShortcuts(bindings: bindings);
      return null;
    } catch (e) {
      AppLog.write('dart', 'shortcuts: portal registration failed: $e');
      return '$e';
    }
  }
  if (Platform.isWindows) {
    try {
      await shortcutsChannel.invokeMethod<void>('set', normalized);
      return null;
    } on MissingPluginException {
      return null;
    } catch (e) {
      AppLog.write('dart', 'shortcuts: native registration failed: $e');
      return '$e';
    }
  }
  return null;
}
