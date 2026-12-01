import 'dart:convert';
import 'dart:io';

import 'package:app/acp/json_rpc.dart';
import 'package:app/data/transport/epk_encoding.dart';
import 'package:path_provider/path_provider.dart';

/// Persisted snapshot of one session's recent `session/update` payloads so
/// reopening a long chat renders immediately and catches up incrementally.
class CachedTranscript {
  const CachedTranscript({
    required this.epoch,
    required this.seq,
    required this.earliestIndex,
    required this.updates,
  });

  final String? epoch;
  final int seq;
  final int earliestIndex;
  final List<Json> updates;
}

/// Lightweight on-disk LRU cache for chat transcripts (`baya_transcripts/`).
/// Silently no-ops when platform storage is unavailable (e.g. unit tests).
class TranscriptCache {
  TranscriptCache._();

  static const int _maxFiles = 12;
  static const int _maxUpdates = 1000;
  static Future<void> _pending = Future.value();

  // A revoked computer's deletion must run after any writes already queued.
  static Future<T> _serialize<T>(Future<T> Function() operation) {
    final next = _pending.then((_) => operation());
    _pending = next.then<void>((_) {}, onError: (Object _, StackTrace _) {});
    return next;
  }

  static Future<Directory?> _dir() async {
    try {
      final root = await getApplicationSupportDirectory();
      final dir = Directory('${root.path}/baya_transcripts');
      if (!dir.existsSync()) await dir.create(recursive: true);
      return dir;
    } catch (_) {
      return null;
    }
  }

  static String _fileName(String hostKey, String sessionId) {
    final encoded = base64Url.encode(utf8.encode('$hostKey|$sessionId'));
    // Keep file names bounded on all filesystems.
    final safe = encoded.length <= 96
        ? encoded
        : '${encoded.substring(0, 64)}_${encoded.hashCode.toUnsigned(32).toRadixString(16)}';
    return '$safe.json';
  }

  static Future<CachedTranscript?> load(String hostKey, String sessionId) =>
      _serialize(() async {
        final dir = await _dir();
        if (dir == null) return null;
        try {
          final file = File('${dir.path}/${_fileName(hostKey, sessionId)}');
          if (!file.existsSync()) return null;
          final decoded = jsonDecode(await file.readAsString());
          if (decoded is! Map) return null;
          final rawUpdates = decoded['updates'];
          if (rawUpdates is! List) return null;
          final updates = <Json>[
            for (final item in rawUpdates)
              if (item is Map) item.cast<String, dynamic>(),
          ];
          return CachedTranscript(
            epoch: decoded['epoch'] as String?,
            seq: (decoded['seq'] as num?)?.toInt() ?? 0,
            earliestIndex: (decoded['earliestIndex'] as num?)?.toInt() ?? 0,
            updates: updates,
          );
        } catch (_) {
          return null;
        }
      });

  static Future<void> save(
    String hostKey,
    String sessionId,
    CachedTranscript snapshot,
  ) => _serialize(() async {
    if (snapshot.updates.isEmpty) return;
    final dir = await _dir();
    if (dir == null) return;
    try {
      final dropped = snapshot.updates.length > _maxUpdates
          ? snapshot.updates.length - _maxUpdates
          : 0;
      final trimmed = dropped > 0
          ? snapshot.updates.sublist(dropped)
          : snapshot.updates;
      final payload = jsonEncode({
        'epoch': snapshot.epoch,
        'seq': snapshot.seq,
        'earliestIndex': snapshot.earliestIndex + dropped,
        'updates': trimmed,
      });
      final target = File('${dir.path}/${_fileName(hostKey, sessionId)}');
      final tmp = File('${target.path}.tmp');
      await tmp.writeAsString(payload, flush: true);
      await tmp.rename(target.path);
      await _prune(dir);
    } catch (_) {
      // Best-effort cache write.
    }
  });

  static String _normKey(String key) {
    try {
      return toStandardB64(key);
    } catch (_) {
      return key;
    }
  }

  static Future<void> clearHost(String hostKey) {
    final target = _normKey(hostKey);
    return _removeHostsWhere((key) => _normKey(key) == target);
  }

  /// Also removes orphaned files written by older app versions.
  static Future<void> retainHosts(Set<String> pairedHosts) {
    final normalized = {for (final k in pairedHosts) _normKey(k)};
    return _removeHostsWhere((key) => !normalized.contains(_normKey(key)));
  }

  static Future<void> _removeHostsWhere(
    bool Function(String) remove,
  ) => _serialize(() async {
    final dir = await _dir();
    if (dir == null) return;
    await for (final entry in dir.list()) {
      if (entry is! File) continue;
      final name = entry.uri.pathSegments.last;
      if (!name.endsWith('.json') && !name.endsWith('.json.tmp')) continue;
      final stem = name.substring(0, name.indexOf('.'));
      // Older long filenames kept the first 64 base64 characters and a hash.
      // The prefix still contains the 32-byte host's full encoded public key.
      final head = stem.length > 64 ? stem.substring(0, 64) : stem;
      try {
        final decoded = utf8.decode(
          base64Url.decode(base64Url.normalize(head)),
          allowMalformed: true,
        );
        final separator = decoded.indexOf('|');
        if (separator > 0 && remove(decoded.substring(0, separator))) {
          await entry.delete();
        }
      } catch (_) {
        // A file may already have been removed, or belong to an older format.
      }
    }
  });

  static Future<void> clearAll() => _serialize(() async {
    final dir = await _dir();
    if (dir == null) return;
    try {
      if (dir.existsSync()) await dir.delete(recursive: true);
    } catch (_) {
      // Best-effort cleanup.
    }
  });

  static Future<void> _prune(Directory dir) async {
    final files = dir
        .listSync()
        .whereType<File>()
        .where((f) => f.path.endsWith('.json'))
        .toList();
    if (files.length <= _maxFiles) return;
    files.sort((a, b) => a.lastModifiedSync().compareTo(b.lastModifiedSync()));
    for (final stale in files.take(files.length - _maxFiles)) {
      try {
        await stale.delete();
      } catch (_) {}
    }
  }
}
