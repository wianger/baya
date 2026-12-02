import 'dart:io';

import 'package:app/acp/acp.dart';
import 'package:app/data/preferences/preferences.dart';
import 'package:app/data/storage/local_store.dart';
import 'package:app/domain/value_objects/font_scale.dart';
import 'package:app/pairing/storage.dart';
import 'package:flutter/material.dart' show ThemeMode;
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  group('JsonFileKeyValueStore', () {
    late Directory tempDir;

    setUp(() async {
      tempDir = await Directory.systemTemp.createTemp('baya-local-store-');
    });

    tearDown(() async {
      if (tempDir.existsSync()) {
        await tempDir.delete(recursive: true);
      }
    });

    test('persists, reloads, and deletes keys atomically', () async {
      final store1 = JsonFileKeyValueStore(
        'prefs.json',
        directoryProvider: () async => tempDir,
      );
      await store1.write('a', '1');
      await store1.write('prefix:one', 'x');
      await store1.write('prefix:two', 'y');
      expect(await store1.read('a'), '1');

      // No leftover .tmp file after atomic rename.
      final tmp = File(
        '${tempDir.path}${Platform.pathSeparator}prefs.json.tmp',
      );
      expect(tmp.existsSync(), isFalse);

      // Fresh instance hydrates from disk.
      final store2 = JsonFileKeyValueStore(
        'prefs.json',
        directoryProvider: () async => tempDir,
      );
      expect(await store2.read('a'), '1');
      expect(await store2.readAll(), {
        'a': '1',
        'prefix:one': 'x',
        'prefix:two': 'y',
      });

      await store2.deleteByPrefix('prefix:');
      expect(await store2.readAll(), {'a': '1'});

      await store2.delete('a');
      expect(await store2.read('a'), isNull);
    });

    test('recovers cleanly from corrupt JSON on disk', () async {
      final file = File('${tempDir.path}${Platform.pathSeparator}broken.json');
      await file.writeAsString('{not valid json');

      final store = JsonFileKeyValueStore(
        'broken.json',
        directoryProvider: () async => tempDir,
      );
      expect(await store.read('anything'), isNull);
      await store.write('ok', 'yes');
      expect(await store.read('ok'), 'yes');
    });

    test(
      'Preferences and PairingStorage session cache stay off Keystore',
      () async {
        FlutterSecureStorage.setMockInitialValues({});
        final prefsStore = JsonFileKeyValueStore(
          'baya_preferences.json',
          directoryProvider: () async => tempDir,
        );
        final sessionsStore = JsonFileKeyValueStore(
          'baya_sessions.json',
          directoryProvider: () async => tempDir,
        );

        final prefs = Preferences.withStore(prefsStore);
        await prefs.load();
        await prefs.setThemeMode(ThemeMode.dark);
        await prefs.setFontScale(AppFontScale.large);

        final reloadedPrefs = Preferences.withStore(
          JsonFileKeyValueStore(
            'baya_preferences.json',
            directoryProvider: () async => tempDir,
          ),
        );
        await reloadedPrefs.load();
        expect(reloadedPrefs.themeMode, ThemeMode.dark);
        expect(reloadedPrefs.fontScale, AppFontScale.large);

        final storage = PairingStorage(null, sessionsStore);
        await storage.saveSessions('epk-1', [
          const SessionSummary(
            sessionId: 's1',
            cwd: '/home/me/app',
            title: 'Hello',
            agent: 'claude',
            agentName: 'Claude',
          ),
        ]);
        final loaded = await storage.loadSessions('epk-1');
        expect(loaded.map((s) => s.sessionId), ['s1']);
        await storage.wipeAll();
        expect(await storage.loadSessions('epk-1'), isEmpty);
      },
    );
  });

  group('SqliteKeyValueStore', () {
    late Directory tempDir;

    setUp(() async {
      tempDir = await Directory.systemTemp.createTemp('baya-sqlite-kv-');
    });

    tearDown(() async {
      if (tempDir.existsSync()) {
        await tempDir.delete(recursive: true);
      }
    });

    test('persists preferences and sessions in isolated SQLite namespaces across reopen', () async {
      FlutterSecureStorage.setMockInitialValues({});
      final prefsStore1 = SqliteKeyValueStore(
        'preferences',
        directoryProvider: () async => tempDir,
      );
      final sessionsStore1 = SqliteKeyValueStore(
        'sessions',
        directoryProvider: () async => tempDir,
      );

      final prefs = Preferences.withStore(prefsStore1);
      await prefs.load();
      await prefs.setThemeMode(ThemeMode.dark);
      await prefs.setConnectionMode('direct');
      await prefs.setRelayUrl('relay.example.com:7482');

      final storage = PairingStorage(null, sessionsStore1);
      await storage.saveSessions('epk-1', [
        const SessionSummary(
          sessionId: 's1',
          cwd: '/home/me/app',
          title: 'SQLite Session',
          agent: 'claude',
          agentName: 'Claude',
        ),
      ]);
      await sessionsStore1.write('extra:one', '1');
      await sessionsStore1.write('extra:two', '2');
      await sessionsStore1.deleteByPrefix('extra:');

      prefsStore1.close();
      sessionsStore1.close();

      // Reopen fresh stores against the same baya_cache.db file.
      final prefsStore2 = SqliteKeyValueStore(
        'preferences',
        directoryProvider: () async => tempDir,
      );
      final sessionsStore2 = SqliteKeyValueStore(
        'sessions',
        directoryProvider: () async => tempDir,
      );
      addTearDown(() {
        prefsStore2.close();
        sessionsStore2.close();
      });

      final reloadedPrefs = Preferences.withStore(prefsStore2);
      await reloadedPrefs.load();
      expect(reloadedPrefs.themeMode, ThemeMode.dark);
      expect(reloadedPrefs.connectionMode, 'direct');
      expect(reloadedPrefs.relayUrl, 'relay.example.com:7482');

      final reloadedStorage = PairingStorage(null, sessionsStore2);
      final loaded = await reloadedStorage.loadSessions('epk-1');
      expect(loaded.map((s) => s.title), ['SQLite Session']);
      expect(await sessionsStore2.read('extra:one'), isNull);
      // Namespace isolation: preferences keys do not leak into sessions.
      expect(await sessionsStore2.read('theme_mode'), isNull);
    });
  });
}
