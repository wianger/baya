import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:app/data/storage/local_database.dart';
import 'package:flutter/services.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:path_provider/path_provider.dart';

/// Minimal asynchronous key-value store abstraction.
///
/// Separates non-sensitive local state (UI preferences, cached session lists)
/// from Android Keystore-backed [FlutterSecureStorage], avoiding costly
/// hardware-backed crypto IPC on every UI read/write.
abstract interface class KeyValueStore {
  Future<String?> read(String key);
  Future<void> write(String key, String value);
  Future<void> delete(String key);
  Future<Map<String, String>> readAll();
  Future<void> deleteByPrefix(String prefix);
}

/// Adapter backed by [FlutterSecureStorage] for tests and sensitive callers.
class SecureKeyValueStore implements KeyValueStore {
  const SecureKeyValueStore([this._secure = const FlutterSecureStorage()]);

  final FlutterSecureStorage _secure;

  @override
  Future<String?> read(String key) => _secure.read(key: key);

  @override
  Future<void> write(String key, String value) =>
      _secure.write(key: key, value: value);

  @override
  Future<void> delete(String key) => _secure.delete(key: key);

  @override
  Future<Map<String, String>> readAll() => _secure.readAll();

  @override
  Future<void> deleteByPrefix(String prefix) async {
    final all = await _secure.readAll();
    for (final key in all.keys) {
      if (key.startsWith(prefix)) {
        await _secure.delete(key: key);
      }
    }
  }
}

/// In-memory [KeyValueStore] for unit tests.
class MemoryKeyValueStore implements KeyValueStore {
  MemoryKeyValueStore([Map<String, String>? initial])
    : _data = Map<String, String>.of(initial ?? const {});

  final Map<String, String> _data;

  @override
  Future<String?> read(String key) async => _data[key];

  @override
  Future<void> write(String key, String value) async {
    _data[key] = value;
  }

  @override
  Future<void> delete(String key) async {
    _data.remove(key);
  }

  @override
  Future<Map<String, String>> readAll() async => Map<String, String>.of(_data);

  @override
  Future<void> deleteByPrefix(String prefix) async {
    _data.removeWhere((k, _) => k.startsWith(prefix));
  }
}

/// Fast, crash-safe JSON file store inside the app support directory.
///
/// Hydrates once into memory, serves reads from RAM, and serializes writes via
/// temp-file + atomic rename so a crash mid-write never corrupts saved state.
class JsonFileKeyValueStore implements KeyValueStore {
  JsonFileKeyValueStore(
    this.fileName, {
    Future<Directory> Function()? directoryProvider,
  }) : _directoryProvider = directoryProvider ?? getApplicationSupportDirectory;

  final String fileName;
  final Future<Directory> Function() _directoryProvider;

  Map<String, String>? _cache;
  File? _file;
  bool _inMemoryOnly = false;
  Future<void>? _loading;
  Future<void> _writes = Future<void>.value();

  Future<Map<String, String>> _ensureLoaded() async {
    final cached = _cache;
    if (cached != null) return cached;
    final pending = _loading;
    if (pending != null) {
      await pending;
      return _cache!;
    }
    final loader = _load();
    _loading = loader;
    try {
      await loader;
    } finally {
      _loading = null;
    }
    return _cache!;
  }

  Future<void> _load() async {
    final map = <String, String>{};
    try {
      final dir = await _directoryProvider();
      final file = File('${dir.path}${Platform.pathSeparator}$fileName');
      _file = file;
      if (file.existsSync()) {
        final raw = await file.readAsString();
        final decoded = jsonDecode(raw);
        if (decoded is Map) {
          for (final entry in decoded.entries) {
            if (entry.key is String && entry.value is String) {
              map[entry.key as String] = entry.value as String;
            }
          }
        }
      }
    } on MissingPluginException {
      _inMemoryOnly = true;
    } catch (_) {
      // Corrupt or unreadable cache file: start clean and overwrite on next save.
    }
    _cache = map;
  }

  Future<void> _persist(Map<String, String> snapshot) {
    if (_inMemoryOnly) return Future<void>.value();
    final next = _writes.then((_) async {
      final file = _file;
      if (file == null) return;
      await file.parent.create(recursive: true);
      final tmp = File('${file.path}.tmp');
      await tmp.writeAsString(jsonEncode(snapshot), flush: true);
      await tmp.rename(file.path);
    });
    _writes = next.catchError((Object _) {});
    return next;
  }

  @override
  Future<String?> read(String key) async => (await _ensureLoaded())[key];

  @override
  Future<void> write(String key, String value) async {
    final map = await _ensureLoaded();
    if (map[key] == value) return;
    map[key] = value;
    await _persist(Map<String, String>.of(map));
  }

  @override
  Future<void> delete(String key) async {
    final map = await _ensureLoaded();
    if (!map.containsKey(key)) return;
    map.remove(key);
    await _persist(Map<String, String>.of(map));
  }

  @override
  Future<Map<String, String>> readAll() async =>
      Map<String, String>.of(await _ensureLoaded());

  @override
  Future<void> deleteByPrefix(String prefix) async {
    final map = await _ensureLoaded();
    final before = map.length;
    map.removeWhere((k, _) => k.startsWith(prefix));
    if (map.length == before) return;
    await _persist(Map<String, String>.of(map));
  }
}

/// Unified SQLite WAL-backed [KeyValueStore] storing non-sensitive App state
/// (`preferences`, `sessions`) inside `baya_cache.db` alongside transcripts.
///
/// Hydrates once into RAM for zero-jank reads and writes through to SQLite
/// ACID WAL transactions. Gracefully degrades to in-memory storage when
/// platform storage or `sqlite3` FFI is unavailable (e.g. headless widget tests).
class SqliteKeyValueStore implements KeyValueStore {
  SqliteKeyValueStore(
    this.namespace, {
    LocalTranscriptDatabase? database,
    Future<Directory> Function()? directoryProvider,
    this.dbFileName = 'baya_cache.db',
  }) : _injectedDb = database,
       _directoryProvider = directoryProvider ?? getApplicationSupportDirectory;

  final String namespace;
  final String dbFileName;
  final LocalTranscriptDatabase? _injectedDb;
  final Future<Directory> Function() _directoryProvider;

  LocalTranscriptDatabase? _ownedDb;
  Map<String, String>? _cache;
  bool _inMemoryOnly = false;
  Future<void>? _loading;

  LocalTranscriptDatabase? get _db => _injectedDb ?? _ownedDb;

  Future<Map<String, String>> _ensureLoaded() async {
    final cached = _cache;
    if (cached != null) return cached;
    final pending = _loading;
    if (pending != null) {
      await pending;
      return _cache!;
    }
    final loader = _load();
    _loading = loader;
    try {
      await loader;
    } finally {
      _loading = null;
    }
    return _cache!;
  }

  Future<void> _load() async {
    final map = <String, String>{};
    try {
      var db = _injectedDb;
      if (db == null) {
        final dir = await _directoryProvider();
        final path = '${dir.path}${Platform.pathSeparator}$dbFileName';
        db = LocalTranscriptDatabase.openFile(path);
        _ownedDb = db;
      }
      map.addAll(db.kvReadAll(namespace));
    } on MissingPluginException {
      _inMemoryOnly = true;
    } catch (_) {
      _inMemoryOnly = true;
    }
    _cache = map;
  }

  @override
  Future<String?> read(String key) async => (await _ensureLoaded())[key];

  @override
  Future<void> write(String key, String value) async {
    final map = await _ensureLoaded();
    if (map[key] == value) return;
    map[key] = value;
    if (!_inMemoryOnly) {
      try {
        _db?.kvWrite(namespace, key, value);
      } catch (_) {}
    }
  }

  @override
  Future<void> delete(String key) async {
    final map = await _ensureLoaded();
    if (!map.containsKey(key)) return;
    map.remove(key);
    if (!_inMemoryOnly) {
      try {
        _db?.kvDelete(namespace, key);
      } catch (_) {}
    }
  }

  @override
  Future<Map<String, String>> readAll() async =>
      Map<String, String>.of(await _ensureLoaded());

  @override
  Future<void> deleteByPrefix(String prefix) async {
    final map = await _ensureLoaded();
    final before = map.length;
    map.removeWhere((k, _) => k.startsWith(prefix));
    if (map.length == before) return;
    if (!_inMemoryOnly) {
      try {
        _db?.kvDeleteByPrefix(namespace, prefix);
      } catch (_) {}
    }
  }

  /// Releases the owned SQLite connection (used in tests and app teardown).
  void close() {
    _ownedDb?.close();
    _ownedDb = null;
  }
}
