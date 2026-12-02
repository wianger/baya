import 'dart:convert';
import 'dart:io';

import 'package:app/acp/json_rpc.dart';
import 'package:app/data/transport/epk_encoding.dart';
import 'package:sqlite3/sqlite3.dart';

/// A ranked full-text search hit returned by SQLite FTS5.
class TranscriptSearchHit {
  const TranscriptSearchHit({
    required this.hostKey,
    required this.sessionId,
    required this.snippet,
  });

  final String hostKey;
  final String sessionId;
  final String snippet;
}

/// Persisted snapshot of one session's recent `session/update` payloads.
class CachedTranscriptRecord {
  const CachedTranscriptRecord({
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

/// Local SQLite (WAL + FTS5) database for cached session transcripts and
/// millisecond full-text search across conversations.
class LocalTranscriptDatabase {
  LocalTranscriptDatabase._(this._db, this.path) {
    _initSchema();
  }

  static const int maxSessions = 64;
  static const int maxUpdatesPerSession = 1200;
  static const int _maxIndexedChars = 128 * 1024;

  final Database _db;
  final String? path;
  bool _closed = false;

  static LocalTranscriptDatabase openFile(String dbPath) {
    final parent = File(dbPath).parent;
    if (!parent.existsSync()) parent.createSync(recursive: true);
    final db = sqlite3.open(dbPath);
    db.execute('PRAGMA journal_mode = WAL;');
    db.execute('PRAGMA synchronous = NORMAL;');
    db.execute('PRAGMA busy_timeout = 3000;');
    return LocalTranscriptDatabase._(db, dbPath);
  }

  static LocalTranscriptDatabase openInMemory() {
    return LocalTranscriptDatabase._(sqlite3.openInMemory(), null);
  }

  void _initSchema() {
    _db.execute('''
      CREATE TABLE IF NOT EXISTS transcripts (
        host_key TEXT NOT NULL,
        session_id TEXT NOT NULL,
        epoch TEXT,
        seq INTEGER NOT NULL DEFAULT 0,
        earliest_index INTEGER NOT NULL DEFAULT 0,
        updates_json TEXT NOT NULL,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (host_key, session_id)
      );
    ''');
    _db.execute('''
      CREATE INDEX IF NOT EXISTS idx_transcripts_updated
      ON transcripts (updated_at DESC);
    ''');
    _db.execute('''
      CREATE VIRTUAL TABLE IF NOT EXISTS transcript_fts USING fts5(
        host_key UNINDEXED,
        session_id UNINDEXED,
        body,
        tokenize = 'unicode61'
      );
    ''');
    _db.execute('''
      CREATE TABLE IF NOT EXISTS kv_store (
        namespace TEXT NOT NULL,
        k TEXT NOT NULL,
        v TEXT NOT NULL,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (namespace, k)
      );
    ''');
  }

  static String normHostKey(String key) {
    try {
      return toStandardB64(key);
    } catch (_) {
      return key;
    }
  }

  CachedTranscriptRecord? load(String hostKey, String sessionId) {
    if (_closed) return null;
    final norm = normHostKey(hostKey);
    final rows = _db.select(
      'SELECT epoch, seq, earliest_index, updates_json '
      'FROM transcripts WHERE host_key = ? AND session_id = ? LIMIT 1',
      [norm, sessionId],
    );
    if (rows.isEmpty) return null;
    final row = rows.first;
    try {
      final raw = jsonDecode(row['updates_json'] as String);
      if (raw is! List) return null;
      final updates = <Json>[
        for (final item in raw)
          if (item is Map) item.cast<String, dynamic>(),
      ];
      return CachedTranscriptRecord(
        epoch: row['epoch'] as String?,
        seq: (row['seq'] as num?)?.toInt() ?? 0,
        earliestIndex: (row['earliest_index'] as num?)?.toInt() ?? 0,
        updates: updates,
      );
    } catch (_) {
      return null;
    }
  }

  void save(String hostKey, String sessionId, CachedTranscriptRecord snapshot) {
    if (_closed || snapshot.updates.isEmpty) return;
    final norm = normHostKey(hostKey);
    final dropped = snapshot.updates.length > maxUpdatesPerSession
        ? snapshot.updates.length - maxUpdatesPerSession
        : 0;
    final trimmed = dropped > 0
        ? snapshot.updates.sublist(dropped)
        : snapshot.updates;
    final updatesJson = jsonEncode(trimmed);
    final bodyText = extractSearchableText(trimmed);
    final now = DateTime.now().millisecondsSinceEpoch;

    _db.execute('BEGIN IMMEDIATE;');
    try {
      _db.execute(
        '''
        INSERT INTO transcripts (host_key, session_id, epoch, seq, earliest_index, updates_json, updated_at)
        VALUES (?, ?, ?, ?, ?, ?, ?)
        ON CONFLICT(host_key, session_id) DO UPDATE SET
          epoch = excluded.epoch,
          seq = excluded.seq,
          earliest_index = excluded.earliest_index,
          updates_json = excluded.updates_json,
          updated_at = excluded.updated_at
        ''',
        [
          norm,
          sessionId,
          snapshot.epoch,
          snapshot.seq,
          snapshot.earliestIndex + dropped,
          updatesJson,
          now,
        ],
      );
      _db.execute(
        'DELETE FROM transcript_fts WHERE host_key = ? AND session_id = ?',
        [norm, sessionId],
      );
      if (bodyText.isNotEmpty) {
        _db.execute(
          'INSERT INTO transcript_fts (host_key, session_id, body) VALUES (?, ?, ?)',
          [norm, sessionId, bodyText],
        );
      }
      _pruneInTx();
      _db.execute('COMMIT;');
    } catch (_) {
      _db.execute('ROLLBACK;');
      rethrow;
    }
  }

  void _pruneInTx() {
    final stale = _db.select(
      'SELECT host_key, session_id FROM transcripts '
      'ORDER BY updated_at DESC LIMIT -1 OFFSET ?',
      [maxSessions],
    );
    for (final row in stale) {
      final hk = row['host_key'] as String;
      final sid = row['session_id'] as String;
      _db.execute(
        'DELETE FROM transcripts WHERE host_key = ? AND session_id = ?',
        [hk, sid],
      );
      _db.execute(
        'DELETE FROM transcript_fts WHERE host_key = ? AND session_id = ?',
        [hk, sid],
      );
    }
  }

  /// Full-text search across cached transcripts using FTS5 BM25 ranking.
  List<TranscriptSearchHit> search(String rawQuery, {int limit = 25}) {
    if (_closed) return const [];
    final ftsQuery = buildFtsQuery(rawQuery);
    if (ftsQuery == null) return const [];
    try {
      final rows = _db.select(
        '''
        SELECT host_key, session_id,
               snippet(transcript_fts, 2, '', '', '…', 14) AS snip
        FROM transcript_fts
        WHERE transcript_fts MATCH ?
        ORDER BY bm25(transcript_fts)
        LIMIT ?
        ''',
        [ftsQuery, limit],
      );
      return [
        for (final row in rows)
          TranscriptSearchHit(
            hostKey: row['host_key'] as String,
            sessionId: row['session_id'] as String,
            snippet: (row['snip'] as String? ?? '')
                .replaceAll(RegExp(r'\s+'), ' ')
                .trim(),
          ),
      ];
    } catch (_) {
      return const [];
    }
  }

  void clearHost(String hostKey) {
    if (_closed) return;
    final norm = normHostKey(hostKey);
    _db.execute('BEGIN IMMEDIATE;');
    try {
      _db.execute('DELETE FROM transcripts WHERE host_key = ?', [norm]);
      _db.execute('DELETE FROM transcript_fts WHERE host_key = ?', [norm]);
      _db.execute('COMMIT;');
    } catch (_) {
      _db.execute('ROLLBACK;');
    }
  }

  void retainHosts(Set<String> pairedHosts) {
    if (_closed) return;
    final normalized = {for (final k in pairedHosts) normHostKey(k)};
    final rows = _db.select('SELECT DISTINCT host_key FROM transcripts');
    for (final row in rows) {
      final hk = row['host_key'] as String;
      if (!normalized.contains(hk)) {
        clearHost(hk);
      }
    }
  }

  void clearAll() {
    if (_closed) return;
    _db.execute('BEGIN IMMEDIATE;');
    try {
      _db.execute('DELETE FROM transcripts');
      _db.execute('DELETE FROM transcript_fts');
      _db.execute('COMMIT;');
    } catch (_) {
      _db.execute('ROLLBACK;');
    }
  }

  // ── Unified key-value storage (preferences & cached session lists) ─────

  String? kvRead(String namespace, String key) {
    if (_closed) return null;
    final rows = _db.select(
      'SELECT v FROM kv_store WHERE namespace = ? AND k = ? LIMIT 1',
      [namespace, key],
    );
    if (rows.isEmpty) return null;
    return rows.first['v'] as String?;
  }

  void kvWrite(String namespace, String key, String value) {
    if (_closed) return;
    final now = DateTime.now().millisecondsSinceEpoch;
    _db.execute(
      '''
      INSERT INTO kv_store (namespace, k, v, updated_at)
      VALUES (?, ?, ?, ?)
      ON CONFLICT(namespace, k) DO UPDATE SET
        v = excluded.v,
        updated_at = excluded.updated_at
      ''',
      [namespace, key, value, now],
    );
  }

  void kvDelete(String namespace, String key) {
    if (_closed) return;
    _db.execute('DELETE FROM kv_store WHERE namespace = ? AND k = ?', [
      namespace,
      key,
    ]);
  }

  Map<String, String> kvReadAll(String namespace) {
    if (_closed) return const {};
    final rows = _db.select('SELECT k, v FROM kv_store WHERE namespace = ?', [
      namespace,
    ]);
    return {for (final row in rows) row['k'] as String: row['v'] as String};
  }

  void kvDeleteByPrefix(String namespace, String prefix) {
    if (_closed) return;
    final all = kvReadAll(namespace);
    final doomed = all.keys.where((k) => k.startsWith(prefix)).toList();
    if (doomed.isEmpty) return;
    _db.execute('BEGIN IMMEDIATE;');
    try {
      for (final key in doomed) {
        _db.execute('DELETE FROM kv_store WHERE namespace = ? AND k = ?', [
          namespace,
          key,
        ]);
      }
      _db.execute('COMMIT;');
    } catch (_) {
      _db.execute('ROLLBACK;');
    }
  }

  void close() {
    if (_closed) return;
    _closed = true;
    _db.dispose();
  }

  /// Builds a safe FTS5 prefix MATCH expression from arbitrary user input.
  static String? buildFtsQuery(String raw) {
    final tokens = raw
        .trim()
        .split(RegExp(r'\s+'))
        .map((t) => t.replaceAll('"', '').trim())
        .where((t) => t.isNotEmpty)
        .take(8)
        .toList(growable: false);
    if (tokens.isEmpty) return null;
    return tokens.map((t) => '"$t"*').join(' AND ');
  }

  /// Extracts compact searchable text from ACP `session/update` payloads.
  static String extractSearchableText(List<Json> updates) {
    final buf = StringBuffer();
    void append(String? text) {
      if (text == null) return;
      final clean = text.trim();
      if (clean.isEmpty) return;
      if (buf.length >= _maxIndexedChars) return;
      if (buf.isNotEmpty) buf.write('\n');
      final room = _maxIndexedChars - buf.length;
      buf.write(clean.length <= room ? clean : clean.substring(0, room));
    }

    for (final u in updates) {
      if (buf.length >= _maxIndexedChars) break;
      final kind = u['sessionUpdate'];
      if (kind == 'user_message_chunk' ||
          kind == 'agent_message_chunk' ||
          kind == 'agent_thought_chunk') {
        final content = u['content'];
        if (content is Map && content['text'] is String) {
          append(content['text'] as String);
        }
      } else if (kind == 'tool_call' || kind == 'tool_call_update') {
        if (u['title'] is String) append(u['title'] as String);
        final rawIn = u['rawInput'];
        if (rawIn is String) {
          append(rawIn);
        } else if (rawIn is Map && rawIn['command'] is String) {
          append(rawIn['command'] as String);
        }
      }
    }
    return buf.toString();
  }
}
