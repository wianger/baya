import 'dart:async';
import 'dart:convert';
import 'dart:io';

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
