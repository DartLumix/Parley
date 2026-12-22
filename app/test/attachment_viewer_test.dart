import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:parley/src/theme.dart';
import 'package:parley/src/widgets/attachment_viewer.dart';

void main() {
  test('image and video detection uses MIME or extension', () {
    expect(isImageAttachment('image/png', 'blob'), isTrue);
    expect(isImageAttachment('', 'photo.JPG'), isTrue);
    expect(isImageAttachment('application/octet-stream', 'clip.mp4'), isFalse);
    expect(isVideoAttachment('video/mp4', 'clip'), isTrue);
    expect(isVideoAttachment('', 'clip.webm'), isTrue);
    expect(isVideoAttachment('image/png', 'photo.png'), isFalse);
  });

  testWidgets('the viewer shows an image and runs its actions', (tester) async {
    final dir = Directory.systemTemp.createTempSync('parley-viewer');
    addTearDown(() => dir.deleteSync(recursive: true));
    final file = File('${dir.path}/pixel.png')
      ..writeAsBytesSync(
        base64Decode(
          'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk'
          '+A8AAQUBAScY42YAAAAASUVORK5CYII=',
        ),
      );
    var saved = false;
    var opened = false;
    await tester.pumpWidget(
      MaterialApp(
        theme: buildParleyTheme(),
        home: Scaffold(
          body: AttachmentViewer(
            name: 'pixel.png',
            mime: 'image/png',
            sizeLabel: '70 B',
            path: file.path,
            onSaveCopy: () async => saved = true,
            onOpenExternal: () async => opened = true,
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    expect(find.text('pixel.png'), findsOneWidget);
    expect(find.byType(InteractiveViewer), findsOneWidget);
    expect(find.byType(Image), findsOneWidget);

    await tester.tap(find.text('Save a copy…'));
    await tester.pumpAndSettle();
    expect(saved, isTrue);

    await tester.tap(find.text('Open externally'));
    await tester.pumpAndSettle();
    expect(opened, isTrue);
  });
}
