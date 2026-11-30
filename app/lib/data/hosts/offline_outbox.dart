/// Persistent offline prompt queue for weak/disconnected networks.
///
/// Messages sent while a host is offline (or interrupted mid-flight by a drop)
/// are saved locally with their client-generated `messageId` and flushed in
/// FIFO order as soon as the host reconnects. Host-side `seenMessageIds`
/// deduplication guarantees at-most-once execution even across retries.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:path_provider/path_provider.dart';

class OutboxEntry {
  const OutboxEntry({
    required this.messageId,
    required this.hostKey,
    required this.sessionId,
    required this.text,
    required this.createdAtMs,
  });

  final String messageId;
  final String hostKey;
  final String sessionId;
  final String text;
  final int createdAtMs;

  Map<String, dynamic> toJson() => {
    'messageId': messageId,
    'hostKey': hostKey,
    'sessionId': sessionId,
    'text': text,
    'createdAtMs': createdAtMs,
  };

  static OutboxEntry? fromJson(Object? raw) {
    if (raw is! Map) return null;
    final messageId = raw['messageId'];
    final hostKey = raw['hostKey'];
    final sessionId = raw['sessionId'];
    final text = raw['text'];
    final createdAtMs = raw['createdAtMs'];
    if (messageId is! String ||
        hostKey is! String ||
        sessionId is! String ||
        text is! String) {
      return null;
    }
    return OutboxEntry(
      messageId: messageId,
      hostKey: hostKey,
      sessionId: sessionId,
      text: text,
      createdAtMs: (createdAtMs as num?)?.toInt() ?? 0,
    );
  }
}

class OfflineOutbox extends ChangeNotifier {
  OfflineOutbox({File? storageFile}) : _overrideFile = storageFile;

  static final OfflineOutbox instance = OfflineOutbox();

  final File? _overrideFile;
  final _entries = <OutboxEntry>[];
  bool _loaded = false;
  final _flushingHosts = <String>{};

  Future<File?> _resolveFile() async {
    if (_overrideFile != null) return _overrideFile;
    try {
      final dir = await getApplicationSupportDirectory();
      return File('${dir.path}/baya_outbox.json');
    } catch (_) {
      // Pure Dart unit tests without platform bindings operate in-memory.
      return null;
    }
  }

  Future<void> ensureLoaded() async {
    if (_loaded) return;
    _loaded = true;
    final file = await _resolveFile();
    if (file == null || !file.existsSync()) return;
    try {
      final decoded = jsonDecode(await file.readAsString());
      if (decoded is List) {
        _entries
          ..clear()
          ..addAll(decoded.map(OutboxEntry.fromJson).whereType<OutboxEntry>());
        notifyListeners();
      }
    } catch (_) {
      // Ignore corrupt cache files.
    }
  }

  Future<void> _persist() async {
    final file = await _resolveFile();
    if (file == null) return;
    try {
      await file.parent.create(recursive: true);
      final tmp = File('${file.path}.tmp');
      await tmp.writeAsString(
        jsonEncode([for (final e in _entries) e.toJson()]),
      );
      await tmp.rename(file.path);
    } catch (_) {
      // Best-effort persistence.
    }
  }

  List<OutboxEntry> get all => List.unmodifiable(_entries);

  List<OutboxEntry> forHost(String hostKey) =>
      _entries.where((e) => e.hostKey == hostKey).toList(growable: false);

  List<OutboxEntry> forSession(String hostKey, String sessionId) => _entries
      .where((e) => e.hostKey == hostKey && e.sessionId == sessionId)
      .toList(growable: false);

  int countForHost(String hostKey) =>
      _entries.where((e) => e.hostKey == hostKey).length;

  int countForSession(String hostKey, String sessionId) => _entries
      .where((e) => e.hostKey == hostKey && e.sessionId == sessionId)
      .length;

  Future<void> enqueue(OutboxEntry entry) async {
    await ensureLoaded();
    if (_entries.any((e) => e.messageId == entry.messageId)) return;
    _entries.add(entry);
    notifyListeners();
    await _persist();
  }

  Future<void> remove(String messageId) async {
    await ensureLoaded();
    final before = _entries.length;
    _entries.removeWhere((e) => e.messageId == messageId);
    if (_entries.length != before) {
      notifyListeners();
      await _persist();
    }
  }

  Future<void> clearSession(String hostKey, String sessionId) async {
    await ensureLoaded();
    final before = _entries.length;
    _entries.removeWhere(
      (e) => e.hostKey == hostKey && e.sessionId == sessionId,
    );
    if (_entries.length != before) {
      notifyListeners();
      await _persist();
    }
  }

  /// Flushes all queued entries for [hostKey] sequentially in FIFO order.
  /// Stops immediately on disconnect/transient failure so remaining entries stay
  /// ordered for the next reconnect.
  Future<int> flushHost(
    String hostKey,
    Future<void> Function(OutboxEntry entry) deliver,
  ) async {
    await ensureLoaded();
    if (_flushingHosts.contains(hostKey)) return 0;
    _flushingHosts.add(hostKey);
    var delivered = 0;
    try {
      while (true) {
        final pending = forHost(hostKey);
        if (pending.isEmpty) break;
        final next = pending.first;
        try {
          await deliver(next);
          await remove(next.messageId);
          delivered++;
        } catch (_) {
          // Keep remaining items in order until the link is healthy again.
          break;
        }
      }
    } finally {
      _flushingHosts.remove(hostKey);
    }
    return delivered;
  }

  @visibleForTesting
  void resetForTesting() {
    _entries.clear();
    _loaded = false;
    _flushingHosts.clear();
    notifyListeners();
  }
}
