import 'dart:async';

import 'package:app/data/screen/remote_screen.dart';
import 'package:app/l10n/l10n.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/screen/remote_screen_page.dart';
import 'package:flutter/material.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';

import '../../support/acp_harness.dart';

class _TestBridge implements MoonlightBridge {
  final calls = <(String, Map<String, Object?>?)>[];
  // ignore: close_sinks
  final feed = StreamController<Map<Object?, Object?>>.broadcast();

  @override
  Future<Object?> invoke(
    String method, [
    Map<String, Object?>? arguments,
  ]) async {
    calls.add((method, arguments));
    return switch (method) {
      'paired' => true,
      'pair' => {'state': 'PAIRED', 'cert': 'Q0VSVA=='},
      'start' => {'texture': 11},
      _ => null,
    };
  }

  @override
  Stream<Map<Object?, Object?>> get events => feed.stream;
}

void main() {
  testWidgets('toggles live stats HUD, collapses toolbar, and switches codec', (
    tester,
  ) async {
    FlutterSecureStorage.setMockInitialValues({});
    final computer = FakeHost();
    computer.handlers['_baya/screen_info'] = (_) => {
      'ready': true,
      'address': 'pc.tail.ts.net',
    };
    computer.handlers['_baya/screen_pair'] = (_) => <String, Object?>{};
    final hosts = testHosts(MemoryStorage([testPeer()]), computer);
    await tester.runAsync(() async {
      await hosts.start();
      await settle(40);
    });

    final bridge = _TestBridge();
    await tester.pumpWidget(
      MaterialApp(
        theme: buildLightTheme(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        locale: const Locale('en'),
        home: RemoteScreenPage(
          label: 'Workstation',
          connect: () => RemoteScreenSession(hosts.all.single, bridge: bridge),
        ),
      ),
    );

    // Wait for async start() handshake before emitting 'started' (a spinner
    // animates while connecting, so avoid pumpAndSettle until live).
    await tester.pump();
    await tester.runAsync(() => settle(60));
    bridge.feed.add({'event': 'started'});
    await tester.pump();
    await tester.pump();

    // Stats HUD is hidden initially; toggling enables perfOverlay and shows telemetry.
    expect(find.byKey(const Key('remote-screen-stats-hud')), findsNothing);
    await tester.tap(find.byKey(const Key('remote-screen-stats-toggle')));
    await tester.pump();
    expect(bridge.calls.where((c) => c.$1 == 'perfOverlay').last.$2, {
      'enabled': true,
    });

    bridge.feed.add({'event': 'stats', 'text': '60 fps · 5.1 ms decode'});
    await tester.pump();
    expect(find.byKey(const Key('remote-screen-stats-hud')), findsOneWidget);
    expect(find.text('60 fps · 5.1 ms decode'), findsOneWidget);

    // Switching codec restarts stream with the chosen codec while preserving perfOverlay.
    await tester.tap(find.byKey(const Key('remote-screen-quality-menu')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Codec: AV1'), warnIfMissed: false);
    await tester.pump();
    await tester.runAsync(() => settle(60));
    bridge.feed.add({'event': 'started'});
    await tester.pump();
    final starts = bridge.calls.where((c) => c.$1 == 'start').toList();
    expect(starts.length, 2);
    expect(starts.last.$2?['codec'], 'av1');
    expect(starts.last.$2?['perfOverlay'], true);

    // Toolbar collapse and expand.
    await tester.tap(find.byKey(const Key('remote-screen-collapse-toolbar')));
    await tester.pump();
    expect(
      find.byKey(const Key('remote-screen-expand-toolbar')),
      findsOneWidget,
    );
    await tester.tap(find.byKey(const Key('remote-screen-expand-toolbar')));
    await tester.pump();
    expect(
      find.byKey(const Key('remote-screen-collapse-toolbar')),
      findsOneWidget,
    );

    // Mute audio toggle forwards setMuted to native Moonlight bridge.
    await tester.tap(find.byKey(const Key('remote-screen-mute')));
    await tester.pump();
    expect(bridge.calls.where((c) => c.$1 == 'setMuted').last.$2, {
      'muted': true,
    });

    // Poor connection shows one-tap 720p fast downgrade banner.
    bridge.feed.add({'event': 'status', 'poor': true});
    await tester.pump();
    expect(
      find.byKey(const Key('remote-screen-fast-downgrade')),
      findsOneWidget,
    );
    await tester.tap(find.byKey(const Key('remote-screen-fast-downgrade')));
    await tester.pump();
    await tester.runAsync(() => settle(60));
    final latestStart = bridge.calls.where((c) => c.$1 == 'start').last.$2!;
    expect(latestStart['width'], 1280);
    expect(latestStart['height'], 720);
    expect(latestStart['muted'], true);

    await tester.pumpWidget(const SizedBox.shrink());
    hosts.dispose();
  });
}
