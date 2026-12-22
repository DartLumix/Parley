import 'package:flutter_test/flutter_test.dart';
import 'package:parley/src/notifications.dart';

/// The text is the part of a system notification that has no native
/// dependency, and it is what the user reads if the banner is all they see.
void main() {
  test('a poke names the sender and the channel', () {
    expect(pokeNotificationTitle('Alice'), 'Alice poked you');
    expect(
      pokeNotificationBody(channel: 'Lounge'),
      'In “Lounge” · Open Parley to poke back',
    );
  });

  test('a poke without a channel still says how to answer', () {
    expect(pokeNotificationBody(), 'Open Parley to poke back');
    expect(pokeNotificationBody(channel: ''), 'Open Parley to poke back');
  });

  test('a chat notification names the sender and previews the message', () {
    expect(chatNotificationTitle('Alice'), 'Alice');
    expect(chatNotificationTitle('  '), 'New chat message');
    expect(
      chatNotificationBody(text: 'hello\n  there', channel: 'Lounge'),
      'Lounge: hello there',
    );
    expect(chatNotificationBody(text: 'hi'), 'hi');
    expect(chatNotificationBody(text: 'hi', channel: ''), 'hi');
  });

  test('a chat file message is named instead of left empty', () {
    expect(
      chatNotificationBody(text: '', attachmentName: 'photo.png'),
      'Sent a file: photo.png',
    );
    expect(
      chatNotificationBody(text: '   ', channel: 'Lounge'),
      'Lounge: New message',
    );
    final long = chatNotificationBody(text: 'x' * 400);
    expect(long.length, lessThanOrEqualTo(180));
    expect(long.endsWith('…'), isTrue);
  });

  test('a new-audio-stream offer names the app', () {
    expect(
      shareAudioOfferTitle('Firefox'),
      'Include Firefox audio in your stream?',
    );
    expect(
      shareAudioOfferBody('Firefox', 'Firefox audio'),
      'Firefox (Firefox audio) started playing. Include it in the current '
          'stream?',
    );
    expect(
      shareAudioOfferBody('Spotify'),
      'Spotify started playing. Include it in the current stream?',
    );
    expect(
      shareAudioOfferBody('Spotify', 'spotify'),
      'Spotify started playing. Include it in the current stream?',
    );
  });
}
