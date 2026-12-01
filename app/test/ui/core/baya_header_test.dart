import 'package:app/l10n/l10n.dart';
import 'package:app/ui/core/widgets/baya_header.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  for (final language in ['en', 'zh']) {
    testWidgets('two-line toolbar can grow at 2× ($language)', (tester) async {
      tester.view.physicalSize = const Size(360, 800);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      for (final inAppBar in [false, true]) {
        await tester.pumpWidget(
          MaterialApp(
            locale: Locale(language),
            localizationsDelegates: AppLocalizations.localizationsDelegates,
            supportedLocales: AppLocalizations.supportedLocales,
            builder: (context, child) => MediaQuery(
              data: MediaQuery.of(context)
                  .copyWith(textScaler: const TextScaler.linear(2)),
              child: child!,
            ),
            home: Builder(
              builder: (context) {
                final header = BayaHeader(
                  title: context.l10n.runTitle(3, 'Inkflow'),
                  subtitle: context.l10n.ownWorktrees,
                );
                return inAppBar
                    ? Scaffold(appBar: header.asAppBar(context))
                    : Scaffold(body: Column(children: [header]));
              },
            ),
          ),
        );
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);
        expect(tester.getSize(find.byType(BayaHeader)).height, greaterThan(72));
      }
    });
  }
}
