import 'dart:io';

import '../app_log.dart';
import 'android_platform.dart';

/// Open a URL in the platform's browser without adding a URL-launcher
/// dependency. Returns false when no opener is available.
Future<bool> openExternalUrl(Uri url) async {
  try {
    final Process process;
    if (Platform.isWindows) {
      process = await Process.start('cmd', ['/c', 'start', '', url.toString()]);
    } else if (Platform.isMacOS) {
      process = await Process.start('open', [url.toString()]);
    } else if (Platform.isAndroid) {
      process = await Process.start('am', [
        'start',
        '-a',
        'android.intent.action.VIEW',
        '-d',
        url.toString(),
      ]);
    } else {
      process = await Process.start('xdg-open', [url.toString()]);
    }
    // Do not wait for a browser to exit; just detect an immediate failure.
    final code = await process.exitCode.timeout(
      const Duration(seconds: 2),
      onTimeout: () => 0,
    );
    return code == 0;
  } on Object catch (e) {
    AppLog.write('open', 'could not open $url: $e');
    return false;
  }
}

/// Open a local file in the platform's default application. Android goes
/// through the activity's FileProvider so the receiving app gets a
/// readable content URI; desktops use the usual opener command.
Future<bool> openExternalFile(String path, {String mime = ''}) async {
  if (Platform.isAndroid) {
    try {
      return await AndroidPlatform.openFile(path, mime: mime);
    } on Object catch (e) {
      AppLog.write('open', 'could not open $path: $e');
      return false;
    }
  }
  try {
    final Process process;
    if (Platform.isWindows) {
      process = await Process.start('cmd', ['/c', 'start', '', path]);
    } else if (Platform.isMacOS) {
      process = await Process.start('open', [path]);
    } else {
      process = await Process.start('xdg-open', [path]);
    }
    // Detached viewers keep running; only an immediate failure counts.
    final code = await process.exitCode.timeout(
      const Duration(seconds: 2),
      onTimeout: () => 0,
    );
    return code == 0;
  } on Object catch (e) {
    AppLog.write('open', 'could not open $path: $e');
    return false;
  }
}
