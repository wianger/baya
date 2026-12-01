import 'dart:io';

import 'package:app/acp/json_rpc.dart';
import 'package:app/data/storage/local_database.dart';
import 'package:path_provider/path_provider.dart';

export 'package:app/data/storage/local_database.dart' show TranscriptSearchHit;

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

/// Local SQLite (WAL + FTS5) cache for chat transcripts (`baya_cache.db`).
/// Silently no-ops when platform storage or sqlite3 FFI is unavailable.
class TranscriptCache {
  TranscriptCache._();

  static Future<void> _pending = Future.value();
  static LocalTranscriptDatabase? _db;
  static String? _dbPath;

  // A revoked computer's deletion must run after any writes already queued.
  static Future<T> _serialize<T>(Future<T> Function() operation) {
    final next = _pending.then((_) => operation());
    _pending = next.then<void>((_) {}, onError: (Object _, StackTrace _) {});
    return next;
  }

  static Future<LocalTranscriptDatabase?> _open() async {
    try {
      final root = await getApplicationSupportDirectory();
      final targetPath = '${root.path}/baya_cache.db';
      if (_db != null && _dbPath == targetPath) return _db;
      _db?.close();
      _db = LocalTranscriptDatabase.openFile(targetPath);
      _dbPath = targetPath;
      return _db;
    } catch (_) {
      return null;
    }
  }

  static Future<CachedTranscript?> load(String hostKey, String sessionId) =>
      _serialize(() async {
        final db = await _open();
        if (db == null) return null;
        final rec = db.load(hostKey, sessionId);
        if (rec == null) return null;
        return CachedTranscript(
          epoch: rec.epoch,
          seq: rec.seq,
          earliestIndex: rec.earliestIndex,
          updates: rec.updates,
        );
      });

  static Future<void> save(
    String hostKey,
    String sessionId,
    CachedTranscript snapshot,
  ) => _serialize(() async {
    if (snapshot.updates.isEmpty) return;
    final db = await _open();
    if (db == null) return;
    try {
      db.save(
        hostKey,
        sessionId,
        CachedTranscriptRecord(
          epoch: snapshot.epoch,
          seq: snapshot.seq,
          earliestIndex: snapshot.earliestIndex,
          updates: snapshot.updates,
        ),
      );
    } catch (_) {
      // Best-effort cache write.
    }
  });

  /// Millisecond full-text search across cached transcripts via SQLite FTS5.
  static Future<List<TranscriptSearchHit>> search(
    String query, {
    int limit = 25,
  }) => _serialize(() async {
    if (query.trim().isEmpty) return const [];
    final db = await _open();
    if (db == null) return const [];
    return db.search(query, limit: limit);
  });

  static Future<void> clearHost(String hostKey) => _serialize(() async {
    final db = await _open();
    db?.clearHost(hostKey);
  });

  static Future<void> retainHosts(Set<String> pairedHosts) =>
      _serialize(() async {
        final db = await _open();
        db?.retainHosts(pairedHosts);
      });

  static Future<void> close() => _serialize(() async {
    _db?.close();
    _db = null;
    _dbPath = null;
  });

  static Future<void> clearAll() => _serialize(() async {
    final db = await _open();
    if (db != null) {
      db.clearAll();
      db.close();
      _db = null;
      final path = _dbPath;
      _dbPath = null;
      if (path != null) {
        for (final suffix in const ['', '-wal', '-shm']) {
          try {
            final f = File('$path$suffix');
            if (f.existsSync()) await f.delete();
          } catch (_) {}
        }
      }
    }
  });
}
