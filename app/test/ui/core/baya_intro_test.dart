import 'package:app/ui/core/branding/app_brand.dart';
import 'package:app/ui/core/branding/baya_intro.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  testWidgets('the opening plays over the app, then gives way to it', (
    tester,
  ) async {
    await tester.pumpWidget(
      MaterialApp(
        theme: buildLightTheme(),
        builder: (context, child) => BayaIntro(child: child!),
        home: const Scaffold(body: Center(child: Text('home'))),
      ),
    );
    // Every frame of it builds without an error (a failed build shows
    // Flutter's grey error box in a release).
    for (var i = 0; i < 30; i++) {
      await tester.pump(const Duration(milliseconds: 100));
      expect(tester.takeException(), isNull);
    }
    expect(find.byKey(const Key('baya-intro')), findsNothing);
    expect(find.text('home'), findsOneWidget);
  });

  testWidgets('it starts with the bird alone, where Android left it', (
    tester,
  ) async {
    await tester.pumpWidget(
      MaterialApp(
        theme: buildLightTheme(),
        builder: (context, child) => BayaIntro(child: child!),
        home: const Scaffold(),
      ),
    );
    await tester.pump();
    expect(find.byKey(const Key('baya-intro')), findsOneWidget);
    await tester.pump(const Duration(seconds: 3));
  });

  testWidgets(
    'glides pixel-for-pixel onto the live top-aligned home brand anchor',
    (tester) async {
      await tester.pumpWidget(
        MaterialApp(
          theme: buildLightTheme(),
          builder: (context, child) => BayaIntro(child: child!),
          home: const Scaffold(
            body: SafeArea(
              child: Column(
                children: [
                  SizedBox(height: kHomeHeaderHeight),
                  Expanded(
                    child: Align(
                      alignment: Alignment.topCenter,
                      child: Padding(
                        padding: EdgeInsets.only(top: kHomeSessionsTopPadding),
                        child: BayaHomeBrand(
                          wordmarkSize: kHomeSessionsWordmarkSize,
                        ),
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
      );
      // Pump in 100ms steps past hold (120ms) + enter (520ms) + pause (280ms)
      // + move (620ms) while lift (320ms) is still visible.
      for (var i = 0; i < 18; i++) {
        await tester.pump(const Duration(milliseconds: 100));
      }
      final introMarkRect = tester.getRect(
        find.byKey(const Key('baya-intro-mark')),
      );
      final homeMarkRect = tester.getRect(
        find.descendant(
          of: find.byType(BayaHomeBrand),
          matching: find.byType(AppMark),
        ),
      );
      final introWordRect = tester.getRect(
        find.byKey(const Key('baya-intro-wordmark')),
      );
      final homeWordRect = tester.getRect(
        find.byKey(const Key('overview-wordmark')),
      );

      expect(introMarkRect.center.dx, closeTo(homeMarkRect.center.dx, 0.5));
      expect(introMarkRect.center.dy, closeTo(homeMarkRect.center.dy, 0.5));
      expect(introMarkRect.width, closeTo(homeMarkRect.width, 0.5));
      expect(introWordRect.center.dx, closeTo(homeWordRect.center.dx, 0.5));
      expect(introWordRect.center.dy, closeTo(homeWordRect.center.dy, 0.5));

      // Drain remaining lift animation cleanly.
      await tester.pump(const Duration(seconds: 1));
      expect(find.byKey(const Key('baya-intro')), findsNothing);
    },
  );

  testWidgets('fallback target lands at top-aligned sessions position', (
    tester,
  ) async {
    await tester.pumpWidget(
      MaterialApp(
        theme: buildLightTheme(),
        builder: (context, child) => BayaIntro(child: child!),
        home: const Scaffold(),
      ),
    );
    for (var i = 0; i < 18; i++) {
      await tester.pump(const Duration(milliseconds: 100));
    }
    final introMarkRect = tester.getRect(
      find.byKey(const Key('baya-intro-mark')),
    );
    expect(
      introMarkRect.top,
      closeTo(kHomeHeaderHeight + kHomeSessionsTopPadding, 0.5),
    );
    expect(introMarkRect.width, closeTo(kHomeMarkSize, 0.5));
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets('skips the opening when Reduce Motion is enabled', (
    tester,
  ) async {
    await tester.pumpWidget(
      MediaQuery(
        data: const MediaQueryData(disableAnimations: true),
        child: MaterialApp(
          theme: buildLightTheme(),
          builder: (context, child) => BayaIntro(child: child!),
          home: const Scaffold(body: Center(child: Text('home'))),
        ),
      ),
    );
    await tester.pump();
    expect(find.byKey(const Key('baya-intro')), findsNothing);
    expect(find.text('home'), findsOneWidget);
  });
}
