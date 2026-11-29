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
}
