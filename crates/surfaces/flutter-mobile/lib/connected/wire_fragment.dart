import 'dart:convert';

class WireFragmentException implements Exception {
  const WireFragmentException(this.code, this.message);

  final String code;
  final String message;

  @override
  String toString() => 'WireFragmentException($code): $message';
}

/// Reassembles incoming microcrab v0.6.19 `wire.part` (v: 2) frames.
///
/// Mirrors `crates/surfaces/server/src/route/socket/fragment.rs`:
/// - Exactly 5 keys: `v`, `type`, `index`, `last`, `text`
/// - `v == 2`, `type == "wire.part"`, contiguous `index` from 0, non-empty `text`
/// - No interleaved non-part frames while an assembly is open
/// - Reassembled payload must be a JSON object and cannot be a nested `wire.part`
///   or `conversation_host` lane frame.
class WireFragmentReassembler {
  WireFragmentReassembler({this.maxMessageBytes = 16 * 1024 * 1024});

  final int maxMessageBytes;
  final StringBuffer _buffer = StringBuffer();
  int _expectedIndex = 0;
  int _accumulatedBytes = 0;

  bool get isInProgress => _expectedIndex > 0;

  void reset() {
    _buffer.clear();
    _expectedIndex = 0;
    _accumulatedBytes = 0;
  }

  /// Feeds one raw WebSocket text frame.
  ///
  /// Returns the decoded logical JSON object once complete, or `null` when
  /// waiting for more `wire.part` chunks.
  Map<String, dynamic>? pushFrame(String rawFrame) {
    final dynamic decoded;
    try {
      decoded = jsonDecode(rawFrame);
    } on FormatException catch (e) {
      reset();
      throw WireFragmentException('invalid_command', 'Malformed JSON frame: ${e.message}');
    }

    if (decoded is! Map<String, dynamic>) {
      reset();
      throw const WireFragmentException('invalid_frame', 'Top-level frame must be a JSON object');
    }

    final isWirePart = decoded['type'] == 'wire.part';
    if (!isWirePart) {
      if (isInProgress) {
        reset();
        throw const WireFragmentException(
          'invalid_frame',
          'Interleaved non-part frame received while wire.part sequence is open',
        );
      }
      return decoded;
    }

    _validatePartEnvelope(decoded);
    final index = decoded['index'] as int;
    final last = decoded['last'] as bool;
    final text = decoded['text'] as String;

    if (index != _expectedIndex) {
      reset();
      throw WireFragmentException(
        'invalid_frame',
        'Unexpected wire.part index $index (expected $_expectedIndex)',
      );
    }

    _accumulatedBytes += utf8.encode(text).length;
    if (_accumulatedBytes > maxMessageBytes) {
      reset();
      throw const WireFragmentException('frame_too_large', 'Reassembled message exceeds max size');
    }

    _buffer.write(text);
    _expectedIndex += 1;

    if (!last) {
      return null;
    }

    final combined = _buffer.toString();
    reset();

    final dynamic logical;
    try {
      logical = jsonDecode(combined);
    } on FormatException catch (e) {
      throw WireFragmentException('invalid_frame', 'Reassembled payload is invalid JSON: ${e.message}');
    }

    if (logical is! Map<String, dynamic>) {
      throw const WireFragmentException('invalid_frame', 'Reassembled payload must be a JSON object');
    }
    if (logical['type'] == 'wire.part') {
      throw const WireFragmentException('invalid_frame', 'Nested wire.part frame is forbidden');
    }
    if (logical['lane'] == 'conversation_host') {
      throw const WireFragmentException(
        'invalid_frame',
        'conversation_host lane cannot be fragmented inside wire.part',
      );
    }

    return logical;
  }

  void _validatePartEnvelope(Map<String, dynamic> part) {
    const allowedKeys = {'v', 'type', 'index', 'last', 'text'};
    if (part.length != 5 || !part.keys.every(allowedKeys.contains)) {
      reset();
      throw const WireFragmentException(
        'invalid_frame',
        'wire.part envelope must have exactly 5 keys: v, type, index, last, text',
      );
    }
    if (part['v'] != 2) {
      reset();
      throw const WireFragmentException('invalid_frame', 'wire.part requires v == 2');
    }
    if (part['index'] is! int || (part['index'] as int) < 0) {
      reset();
      throw const WireFragmentException('invalid_frame', 'wire.part index must be a non-negative int');
    }
    if (part['last'] is! bool) {
      reset();
      throw const WireFragmentException('invalid_frame', 'wire.part last must be a bool');
    }
    if (part['text'] is! String || (part['text'] as String).isEmpty) {
      reset();
      throw const WireFragmentException('invalid_frame', 'wire.part text must be a non-empty string');
    }
  }
}

/// Splits outgoing logical JSON messages into `wire.part` v2 frames when the
/// encoded UTF-8 byte length exceeds [maxFrameBytes] (default 1 MiB, min 1024).
class WireFragmentSplitter {
  WireFragmentSplitter({this.maxFrameBytes = 1024 * 1024}) {
    if (maxFrameBytes < 1024) {
      throw const WireFragmentException(
        'invalid_frame_configuration',
        'maxFrameBytes must be at least 1024 bytes',
      );
    }
  }

  final int maxFrameBytes;

  List<String> splitJson(Map<String, dynamic> payload) {
    return splitRaw(jsonEncode(payload));
  }

  List<String> splitRaw(String body) {
    if (body.isEmpty) return const [];
    final totalBytes = utf8.encode(body).length;
    if (totalBytes <= maxFrameBytes) {
      return [body];
    }

    final frames = <String>[];
    final runes = body.runes.toList(growable: false);
    var runeOffset = 0;
    var index = 0;

    while (runeOffset < runes.length) {
      final envelopeOverhead = utf8
          .encode(jsonEncode({
            'v': 2,
            'type': 'wire.part',
            'index': index,
            'last': false,
            'text': '',
          }))
          .length;
      var budget = maxFrameBytes - envelopeOverhead;
      final chunkBuffer = StringBuffer();

      while (runeOffset < runes.length) {
        final rune = runes[runeOffset];
        final width = _jsonEscapedUtf8Width(rune);
        if (width > budget) {
          break;
        }
        budget -= width;
        chunkBuffer.writeCharCode(rune);
        runeOffset += 1;
      }

      if (chunkBuffer.isEmpty) {
        throw const WireFragmentException('frame_too_large', 'Single character exceeds frame budget');
      }

      final last = runeOffset == runes.length;
      final frame = jsonEncode({
        'v': 2,
        'type': 'wire.part',
        'index': index,
        'last': last,
        'text': chunkBuffer.toString(),
      });
      frames.add(frame);
      index += 1;
    }

    return frames;
  }

  int _jsonEscapedUtf8Width(int rune) {
    if (rune == 0x22 || // "
        rune == 0x5c || // \
        rune == 0x08 || // \b
        rune == 0x09 || // \t
        rune == 0x0a || // \n
        rune == 0x0c || // \f
        rune == 0x0d) { // \r
      return 2;
    }
    if (rune >= 0 && rune <= 0x1f) {
      return 6; // \u00XX
    }
    if (rune <= 0x7f) return 1;
    if (rune <= 0x7ff) return 2;
    if (rune <= 0xffff) return 3;
    return 4;
  }
}
