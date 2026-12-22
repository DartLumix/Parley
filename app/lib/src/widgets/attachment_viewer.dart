import 'dart:io';
import 'dart:math' as math;

import 'package:flutter/material.dart';

import '../theme.dart';

const Set<String> _imageExtensions = {
  'png',
  'jpg',
  'jpeg',
  'gif',
  'webp',
  'bmp',
  'heic',
  'heif',
  'avif',
};

const Set<String> _videoExtensions = {
  'mp4',
  'webm',
  'mkv',
  'mov',
  'avi',
  'm4v',
  '3gp',
};

String _extensionOf(String name) {
  final base = name.replaceAll('\\', '/').split('/').last;
  final dot = base.lastIndexOf('.');
  if (dot <= 0 || dot == base.length - 1) return '';
  return base.substring(dot + 1).toLowerCase();
}

/// Whether an attachment should be shown as an image (thumbnail and
/// in-app zoom viewer). Trusts the server MIME first, then the extension
/// for servers or older clients that sent octet-stream.
bool isImageAttachment(String mime, String name) {
  if (mime.toLowerCase().startsWith('image/')) return true;
  return _imageExtensions.contains(_extensionOf(name));
}

/// Whether an attachment is a video. Videos hand off to the system
/// player; only images are decoded inside the app.
bool isVideoAttachment(String mime, String name) {
  if (mime.toLowerCase().startsWith('video/')) return true;
  return _videoExtensions.contains(_extensionOf(name));
}

/// A zoomable image viewer for one chat attachment.
class AttachmentViewer extends StatelessWidget {
  const AttachmentViewer({
    super.key,
    required this.name,
    required this.mime,
    required this.sizeLabel,
    required this.path,
    required this.onSaveCopy,
    required this.onOpenExternal,
  });

  final String name;
  final String mime;
  final String sizeLabel;
  final String path;
  final Future<void> Function() onSaveCopy;
  final Future<void> Function() onOpenExternal;

  @override
  Widget build(BuildContext context) {
    final screen = MediaQuery.sizeOf(context);
    final width = math.min(920.0, math.max(280.0, screen.width - 40));
    final height = math.min(760.0, math.max(260.0, screen.height - 80));
    final meta = mime.isEmpty ? sizeLabel : '$sizeLabel · $mime';
    return Dialog(
      backgroundColor: const Color(0xFF141418),
      insetPadding: const EdgeInsets.all(20),
      clipBehavior: Clip.antiAlias,
      child: SizedBox(
        width: width,
        height: height,
        child: Column(
          children: [
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 8, 4, 8),
              child: Row(
                children: [
                  const Icon(Icons.image_outlined, size: 18, color: accentSoft),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(
                          name,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: const TextStyle(
                            fontSize: 13,
                            fontWeight: FontWeight.w600,
                          ),
                        ),
                        Text(
                          meta,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: const TextStyle(
                            color: Colors.white38,
                            fontSize: 11,
                          ),
                        ),
                      ],
                    ),
                  ),
                  IconButton(
                    tooltip: 'Close',
                    icon: const Icon(Icons.close, size: 18),
                    onPressed: () => Navigator.of(context).pop(),
                  ),
                ],
              ),
            ),
            const Divider(height: 1),
            Expanded(
              child: Container(
                color: Colors.black,
                alignment: Alignment.center,
                child: InteractiveViewer(
                  minScale: 0.5,
                  maxScale: 8,
                  child: Image.file(
                    File(path),
                    fit: BoxFit.contain,
                    errorBuilder: (context, error, stack) => const Padding(
                      padding: EdgeInsets.all(24),
                      child: Column(
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          Icon(
                            Icons.broken_image_outlined,
                            size: 40,
                            color: Colors.white38,
                          ),
                          SizedBox(height: 10),
                          Text(
                            'Could not preview this image.\n'
                            'Open it with a system app instead.',
                            textAlign: TextAlign.center,
                            style: TextStyle(
                              color: Colors.white54,
                              fontSize: 12,
                            ),
                          ),
                        ],
                      ),
                    ),
                  ),
                ),
              ),
            ),
            const Divider(height: 1),
            Padding(
              padding: const EdgeInsets.fromLTRB(12, 8, 12, 10),
              child: Wrap(
                spacing: 8,
                runSpacing: 4,
                alignment: WrapAlignment.end,
                children: [
                  TextButton.icon(
                    onPressed: () => onOpenExternal(),
                    icon: const Icon(Icons.open_in_new, size: 16),
                    label: const Text('Open externally'),
                  ),
                  TextButton.icon(
                    onPressed: () => onSaveCopy(),
                    icon: const Icon(Icons.download, size: 16),
                    label: const Text('Save a copy…'),
                  ),
                  FilledButton(
                    onPressed: () => Navigator.of(context).pop(),
                    child: const Text('Close'),
                  ),
                ],
              ),
            ),
          ],
        ),
      ),
    );
  }
}

/// Show [AttachmentViewer] as a dialog over the chat.
Future<void> showAttachmentViewer(
  BuildContext context, {
  required String name,
  required String mime,
  required String sizeLabel,
  required String path,
  required Future<void> Function() onSaveCopy,
  required Future<void> Function() onOpenExternal,
}) {
  return showDialog<void>(
    context: context,
    barrierColor: Colors.black87,
    builder: (context) => AttachmentViewer(
      name: name,
      mime: mime,
      sizeLabel: sizeLabel,
      path: path,
      onSaveCopy: onSaveCopy,
      onOpenExternal: onOpenExternal,
    ),
  );
}
