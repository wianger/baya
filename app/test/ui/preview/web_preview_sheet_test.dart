import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/preview/web_preview_sheet.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';

import '../../support/acp_harness.dart';

void main() {
  test('localPreviewPort recognizes localhost and loopback URLs only', () {
    expect(localPreviewPort('http://localhost:5173/app'), 5173);
    expect(localPreviewPort('http://127.0.0.1:3000'), 3000);
    expect(localPreviewPort('http://0.0.0.0:8080/api'), 8080);
    expect(localPreviewPort('https://example.com:8443'), isNull);
    expect(localPreviewPort('not a url'), isNull);
  });

  testWidgets('WebPreviewSheet lists active proxies and closes them', (
    tester,
  ) async {
    var previews = <Map<String, dynamic>>[
      {'targetPort': 5173, 'proxyPort': 41234},
    ];
    final host = FakeHost(sessions: [testSession()]);
    host.handlers['_baya/preview_list'] = (_) => {'previews': previews};
    host.handlers['_baya/preview_open'] = (params) => {
      'targetPort': params['port'],
      'proxyPort': 41234,
      'authPath': '/__baya_auth?token=tok',
      'url':
          'https://pc.tail.ts.net/baya-pair/wsl/preview/${params['port']}/__baya_auth?token=tok',
    };
    host.handlers['_baya/preview_close'] = (params) {
      previews = previews
          .where((p) => p['targetPort'] != params['port'])
          .toList();
      return {'closed': true};
    };

    final hosts = testHosts(MemoryStorage([testPeer()]), host);
    await hosts.start();
    await pumpOnline(tester, hosts);

    final uri = await openWebPreview(
      hosts.all.single,
      5173,
      initialPath: '/hi',
    );
    expect(
      uri.toString(),
      'https://pc.tail.ts.net/baya-pair/wsl/preview/5173/__baya_auth?token=tok',
    );

    await tester.pumpWidget(
      MaterialApp(
        theme: buildDarkTheme(),
        home: Scaffold(
          body: Builder(
            builder: (context) => ElevatedButton(
              onPressed: () => showWebPreviewSheet(context, hosts.all.single),
              child: const Text('Open'),
            ),
          ),
        ),
      ),
    );
    await tester.tap(find.text('Open'));
    await tester.pumpAndSettle();

    expect(find.byKey(const ValueKey('preview-active-5173')), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey('preview-close-5173')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('preview-active-5173')), findsNothing);

    await tester.pumpWidget(const SizedBox());
    hosts.dispose();
  });
}
