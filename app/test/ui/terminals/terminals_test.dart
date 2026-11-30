import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:app/acp/json_rpc.dart';
import 'package:app/data/terminals/herdr_terminals.dart';
import 'package:app/data/transport/noise.dart';
import 'package:app/l10n/app_localizations.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/terminals/ghostty_view.dart';
import 'package:app/ui/terminals/terminal_page.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';

Map<String, dynamic> _t(
  String address, {
  String? status,
  String state = 'live',
  String program = 'fish',
}) => {
  'address': address,
  'argv': ['/usr/bin/fish'],
  'cwd': '/home/me/shop',
  'state': state,
  'title': '',
  'created_ms': 1000,
  'foreground': {
    'name': program,
    'cwd': '/home/me/shop',
    'pid': 1,
    'argv': <String>[],
  },
  'status': ?(status == null ? null : {'state': status, 'app': program}),
};

class _Link implements TerminalLink {
  bool online = true;
  bool available = true;
  final calls = <(String, Json)>[];
  final notes = <(String, Json)>[];
  final frames = StreamController<DataFrame>.broadcast();
  // ignore: close_sinks
  final events = StreamController<({String method, Json params})>.broadcast();
  // ignore: close_sinks
  final up = StreamController<void>.broadcast();
  List<Map<String, dynamic>> terminals = [
    _t('t1'),
    _t('t2', status: 'blocked', program: 'claude'),
    _t('t3', state: 'finished'),
  ];

  @override
  bool get isOnline => online;

  @override
  Future<Json> call(String method, Json params) async {
    calls.add((method, params));
    return switch (method) {
      '_baya/terminal_list' => {
        'available': available,
        'terminals': available ? terminals : <Object>[],
      },
      '_baya/terminal_attach' => {
        'terminal': terminals.firstWhere(
          (t) => t['address'] == params['terminal'],
          orElse: () => _t(params['terminal'] as String),
        ),
      },
      '_baya/terminal_run' => _t('t9'),
      '_baya/terminal_session' => {
        'available': available,
        if (available) 'terminal': _t('t5'),
      },
      '_baya/terminal_read' => {
        'text': [for (var i = 1; i <= 3000; i++) 'line $i'].join('\n'),
      },
      _ => <String, dynamic>{},
    };
  }

  @override
  void notify(String method, Json params) => notes.add((method, params));

  @override
  Stream<DataFrame> get data => frames.stream;

  @override
  Stream<({String method, Json params})> get news => events.stream;

  @override
  Stream<void> get onOnline => up.stream;

  List<Json> get attaches => [
    for (final (method, params) in calls)
      if (method == '_baya/terminal_attach') params,
  ];

  void paint(String text, {int offset = 0}) => frames.add(
    DataFrame(
      attaches.last['stream'] as int,
      offset,
      Uint8List.fromList(utf8.encode(text)),
    ),
  );

  List<String> get typed => [
    for (final (method, params) in notes)
      if (method == '_baya/terminal_input') params['data'] as String,
  ];
}

Widget _app(Widget home) => MaterialApp(
  theme: buildLightTheme(),
  localizationsDelegates: AppLocalizations.localizationsDelegates,
  supportedLocales: AppLocalizations.supportedLocales,
  home: home,
);

void main() {
  testWidgets('the screen streams; keys, ctrl and reconnects reach it', (
    tester,
  ) async {
    final link = _Link();
    await tester.pumpWidget(
      _app(
        TerminalPage(
          repository: TerminalsRepository(link),
          terminal: HerdrTerminal.fromJson(_t('t1')),
        ),
      ),
    );
    await tester.pumpAndSettle();
    final attach = link.attaches.single;
    expect(attach['terminal'], 't1');
    expect(attach['resumed'], false);
    expect(attach['cols'] as int, greaterThan(10));

    link.paint('hello from herdr\r\n');
    await tester.pumpAndSettle();
    GhosttyController screen() => tester
        .widget<GhosttyView>(find.byKey(const Key('terminal-screen')))
        .controller;
    expect(screen().text.split('\n')[0], contains('hello from herdr'));
    // A frame out of order (a stale stream's) is not painted.
    link.paint('stale', offset: 999);
    await tester.pumpAndSettle();
    expect(screen().text.split('\n')[1].trim(), isEmpty);

    // Floating right pill Enter sends \r; Ctrl one-shot applies to next key.
    await tester.tap(find.byKey(const Key('terminal-send-enter')));
    await tester.pump();
    await tester.tap(find.byKey(const Key('terminal-key-ctrl')));
    await tester.pump();
    tester.testTextInput.enterText('  d');
    await tester.pump();
    expect(link.typed, ['\r', '\x04']);

    // Back online: the same terminal again, on a new stream, as resumed.
    link.up.add(null);
    await tester.pumpAndSettle();
    expect(link.attaches, hasLength(2));
    expect(link.attaches.last['resumed'], true);
    expect(link.attaches.last['stream'], isNot(attach['stream']));
    expect(screen().text.split('\n')[0].trim(), isEmpty);
    link.paint('repainted');
    await tester.pumpAndSettle();
    expect(screen().text.split('\n')[0], contains('repainted'));

    link.events.add((
      method: '_baya/terminal_closed',
      params: {'stream': link.attaches.last['stream'], 'reason': 'exited'},
    ));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('terminal-notice')), findsOneWidget);
    expect(find.byKey(const Key('terminal-keys')), findsNothing);
  });

  testWidgets('a pane shown on the computer keeps its size, seen sideways', (
    tester,
  ) async {
    final link = _Link();
    await tester.pumpWidget(
      _app(
        TerminalPage(
          repository: TerminalsRepository(link),
          terminal: HerdrTerminal.fromJson({
            ..._t('t1'),
            'cols': 142,
            'rows': 39,
          }),
          fixed: true,
        ),
      ),
    );
    await tester.pumpAndSettle();
    final attach = link.attaches.single;
    expect(attach['observe'], true);
    expect((attach['cols'], attach['rows']), (142, 39));
    GhosttyController screen() => tester
        .widget<GhosttyView>(find.byKey(const Key('terminal-screen')))
        .controller;
    expect((screen().cols, screen().rows), (142, 39));
    expect(find.byKey(const Key('terminal-sideways')), findsOneWidget);

    // The computer resized it: so does the phone, and never the other way.
    link.events.add((
      method: '_baya/terminal_size',
      params: {'stream': attach['stream'], 'cols': 160, 'rows': 40},
    ));
    await tester.pumpAndSettle();
    expect((screen().cols, screen().rows), (160, 40));
    expect(link.notes.where((n) => n.$1 == '_baya/terminal_resize'), isEmpty);
  });

  testWidgets('a fixed terminal still scrolls up and down', (tester) async {
    final link = _Link();
    await tester.pumpWidget(
      _app(
        TerminalPage(
          repository: TerminalsRepository(link),
          terminal: HerdrTerminal.fromJson({
            ..._t('t1'),
            'cols': 142,
            'rows': 20,
          }),
          fixed: true,
        ),
      ),
    );
    await tester.pumpAndSettle();
    final lines = [for (var i = 0; i < 200; i++) 'line $i'].join('\r\n');
    link.paint(lines);
    await tester.pumpAndSettle();
    GhosttyController screen() => tester
        .widget<GhosttyView>(find.byKey(const Key('terminal-screen')))
        .controller;
    final on =
        tester.getTopLeft(find.byKey(const Key('terminal-screen'))) +
        const Offset(100, 200);
    await tester.dragFrom(on, const Offset(0, 300));
    await tester.pumpAndSettle();
    expect(screen().scrolledBack, greaterThan(0));
    expect(find.byKey(const Key('terminal-to-bottom')), findsOneWidget);

    // A full-screen program that takes the wheel: drags are wheel turns.
    link.paint(
      '\x1b[?1049h\x1b[?1000h\x1b[?1006h',
      offset: utf8.encode(lines).length,
    );
    await tester.pumpAndSettle();
    await tester.dragFrom(on, const Offset(0, 300));
    await tester.pumpAndSettle();
    expect(link.typed.join(), contains('\x1b[<64;'));
  });

  testWidgets('a first paint that comes before the attach answers is shown', (
    tester,
  ) async {
    final link = _EarlyLink();
    await tester.pumpWidget(
      _app(
        TerminalPage(
          repository: TerminalsRepository(link),
          terminal: HerdrTerminal.fromJson(_t('t1')),
        ),
      ),
    );
    await tester.pumpAndSettle();
    GhosttyController screen() => tester
        .widget<GhosttyView>(find.byKey(const Key('terminal-screen')))
        .controller;
    expect(screen().text.split('\n')[0], contains('painted early'));
  });

  testWidgets(
    'Herdr Space Overview switches between sibling terminals and closes them',
    (tester) async {
      final link = _Link()
        ..terminals = [
          {..._t('t1', status: 'idle', program: 'claude'), 'cwd': '/w'},
          {..._t('t2'), 'cwd': '/w', 'created_ms': 2000},
          {..._t('t3'), 'cwd': '/elsewhere'},
        ];
      for (final t in link.terminals) {
        (t['foreground'] as Map)['cwd'] = t['cwd'];
      }
      await tester.pumpWidget(
        _app(
          TerminalPage(
            repository: TerminalsRepository(link),
            terminal: HerdrTerminal.fromJson(link.terminals[0]),
          ),
        ),
      );
      await tester.pumpAndSettle();

      // Top-right blue pill shows sibling count (2) and opens Space Overview.
      expect(find.byKey(const Key('terminal-spaces-pill')), findsOneWidget);
      expect(
        find.descendant(
          of: find.byKey(const Key('terminal-spaces-pill')),
          matching: find.text('2'),
        ),
        findsOneWidget,
      );
      await tester.tap(find.byKey(const Key('terminal-spaces-pill')));
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('terminal-space-page')), findsOneWidget);
      expect(find.byKey(const ValueKey('terminal-tab-t1')), findsOneWidget);
      expect(find.byKey(const ValueKey('terminal-tab-t2')), findsOneWidget);
      expect(find.byKey(const ValueKey('terminal-tab-t3')), findsNothing);
      expect(find.byKey(const Key('space-new-terminal')), findsOneWidget);

      // Select tab 2 to preview, then tap card to open it.
      await tester.tap(find.byKey(const ValueKey('terminal-tab-t2')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey('terminal-card-open-t2')));
      await tester.pumpAndSettle();
      expect(link.attaches.last['terminal'], 't2');
      expect(link.attaches.last['observe'], isNot(true));

      // Re-open Space Overview and close t1 from its card menu.
      await tester.tap(find.byKey(const Key('terminal-spaces-pill')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey('terminal-tab-t1')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey('terminal-tab-menu-t1')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey('terminal-tab-close-t1')));
      await tester.pumpAndSettle();
      expect(link.calls.last.$1, '_baya/terminal_close');
      expect(link.calls.last.$2, {'terminal': 't1'});
    },
  );

  testWidgets('Compose sheet sends composed text and Enter', (tester) async {
    final link = _Link();
    await tester.pumpWidget(
      _app(
        TerminalPage(
          repository: TerminalsRepository(link),
          terminal: HerdrTerminal.fromJson(_t('t1')),
        ),
      ),
    );
    await tester.pumpAndSettle();
    // Opens to read: no keyboard until asked.
    expect(tester.testTextInput.isVisible, isFalse);

    // Open Herdr inline Compose card right above the floating pills.
    await tester.tap(find.byKey(const Key('terminal-compose-open')));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('terminal-inline-composer')), findsOneWidget);
    expect(find.byKey(const Key('terminal-send-enter')), findsNothing);
    await tester.enterText(
      find.byKey(const Key('terminal-compose')),
      'git status',
    );
    await tester.tap(find.byKey(const Key('terminal-send')));
    await tester.pumpAndSettle();
    expect(link.typed, ['git status', '\r']);
    expect(find.byKey(const Key('terminal-inline-composer')), findsNothing);
    expect(find.byKey(const Key('terminal-send-enter')), findsOneWidget);

    // Tapping ✥ opens the floating inverted-T directional pad popover.
    await tester.tap(find.byKey(const Key('terminal-dpad')));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('terminal-dpad-popover')), findsOneWidget);
    await tester.tap(find.byKey(const Key('terminal-dpad-up')));
    await tester.tap(find.byKey(const Key('terminal-dpad-right')));
    await tester.pumpAndSettle();
    expect(link.typed.sublist(link.typed.length - 2), ['\x1b[A', '\x1b[C']);
  });

  testWidgets('a waiting agent is answered with a tap', (tester) async {
    final link = _Link();
    await tester.pumpWidget(
      _app(
        TerminalPage(
          repository: TerminalsRepository(link),
          terminal: HerdrTerminal.fromJson(
            _t('t2', status: 'blocked', program: 'claude'),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('terminal-answers')), findsOneWidget);
    await tester.tap(find.byKey(const Key('terminal-answer-1')));
    await tester.pump();
    expect(link.typed, ['1']);

    link.terminals = [_t('t2', status: 'working', program: 'claude')];
    link.events.add((method: '_baya/terminals_changed', params: const {}));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('terminal-answers')), findsNothing);
  });

  testWidgets('manual zoom and pinch resize text and reflow terminal columns', (
    tester,
  ) async {
    final link = _Link();
    double? kept;
    await tester.pumpWidget(
      _app(
        TerminalPage(
          repository: TerminalsRepository(link),
          terminal: HerdrTerminal.fromJson(_t('t1')),
          onFontSize: (size) => kept = size,
        ),
      ),
    );
    await tester.pumpAndSettle();
    final initialCols = link.attaches.single['cols'] as int;

    // Manual zoom-out via overflow menu increases terminal columns on phone.
    await tester.tap(find.byKey(const Key('terminal-more')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('terminal-zoom-out')));
    await tester.pumpAndSettle();
    expect(kept, 12.0);
    final zoomResize = link.notes.lastWhere(
      (n) => n.$1 == '_baya/terminal_resize',
    );
    expect(zoomResize.$2['cols'] as int, greaterThan(initialCols));
    Navigator.of(tester.element(find.byKey(const Key('terminal-zoom-out'))))
        .pop();
    await tester.pumpAndSettle();

    // Two-finger pinch zooms further and reflows again.
    final center = tester.getCenter(find.byKey(const Key('terminal-screen')));
    final a = await tester.startGesture(center - const Offset(40, 0));
    final b = await tester.startGesture(center + const Offset(40, 0));
    await a.moveTo(center - const Offset(20, 0));
    await b.moveTo(center + const Offset(20, 0));
    await tester.pump();
    expect(find.byKey(const Key('terminal-grid')), findsOneWidget);
    await a.up();
    await b.up();
    await tester.pumpAndSettle();
    expect(kept, lessThan(12.0));
  });

  testWidgets(
    'menu toggles phone-adapt mode, fit-to-width, find bar, and Shift+Tab',
    (tester) async {
      final link = _Link();
      await tester.pumpWidget(
        _app(
          TerminalPage(
            repository: TerminalsRepository(link),
            terminal: HerdrTerminal.fromJson({
              ..._t('t1'),
              'cols': 120,
              'rows': 30,
            }),
            fixed: true,
          ),
        ),
      );
      await tester.pumpAndSettle();

      // Fit-to-width toggle from overflow menu when fixed.
      expect(find.byKey(const Key('terminal-sideways')), findsOneWidget);
      await tester.tap(find.byKey(const Key('terminal-more')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('terminal-fit-width')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('terminal-fit-box')), findsOneWidget);

      // Switch live from fixed computer size to adapt-to-phone mode.
      await tester.tap(find.byKey(const Key('terminal-more')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('terminal-toggle-adapt')));
      await tester.pumpAndSettle();
      expect(link.attaches.last['observe'], isNot(true));
      expect(find.byKey(const Key('terminal-sideways')), findsNothing);

      // In-terminal search counts visible matches.
      link.paint('alpha beta alpha\r\n');
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('terminal-more')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('terminal-find-toggle')));
      await tester.pumpAndSettle();
      await tester.enterText(
        find.byKey(const Key('terminal-find-input')),
        'alpha',
      );
      await tester.pumpAndSettle();
      expect(
        tester.widget<Text>(find.byKey(const Key('terminal-find-count'))).data,
        '2',
      );
      await tester.tap(find.byKey(const Key('terminal-find-close')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('terminal-find-bar')), findsNothing);

      // Shift+Tab on floating dock Page 1 sends backtab CSI Z.
      await tester.tap(find.byKey(const Key('terminal-key-shift-tab')));
      await tester.pump();
      expect(link.typed.last, '\x1b[Z');
    },
  );

  testWidgets(
    'earlier output is read from the computer, newest first in view',
    (tester) async {
      final link = _Link();
      final repository = TerminalsRepository(link);
      await tester.pumpWidget(
        MaterialApp(
          theme: buildLightTheme(),
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: TerminalHistoryPage(
            title: 'claude',
            load: () => repository.read('t1'),
          ),
        ),
      );
      await tester.pumpAndSettle();
      final read = link.calls.single;
      expect(read.$1, '_baya/terminal_read');
      expect(read.$2, {'terminal': 't1', 'lines': 10000});
      expect(find.text('line 3000'), findsOneWidget);
      expect(find.text('line 1'), findsNothing);
    },
  );

  test('GhosttyController supports OSC 52 copy, word selection, hyperlinks, and search', () {
    String? copied;
    final ctrl = GhosttyController(
      onOutput: (_) {},
      onClipboardCopy: (text) => copied = text,
    );
    addTearDown(ctrl.dispose);
    ctrl.applyTheme(
      foreground: const Color(0xFFE6EDF3),
      background: const Color(0xFF0D1117),
      cursor: const Color(0xFF58A6FF),
      dark: true,
    );
    ctrl.write(
      Uint8List.fromList(
        utf8.encode(
          'hello world https://example.com/docs\r\n'
          '\x1b]8;;https://ghostty.org\x07Ghostty\x1b]8;;\x07\r\n'
          '\x1b]52;c;${base64Encode(utf8.encode('from-remote'))}\x07',
        ),
      ),
    );

    expect(copied, 'from-remote');
    expect(ctrl.selectWordAt(1, 0), isTrue);
    expect(ctrl.hasSelection, isTrue);
    expect(ctrl.selectedText, 'hello');
    ctrl.clearSelection();
    expect(ctrl.hasSelection, isFalse);

    expect(ctrl.hyperlinkAt(15, 0), 'https://example.com/docs');
    expect(ctrl.hyperlinkAt(2, 1), 'https://ghostty.org');

    ctrl.searchQuery = 'ghostty';
    expect(ctrl.countVisibleMatches(), 1);

    final parsedTheme = TerminalThemeOverride.fromJson({
      'foreground': '#CDD6F4',
      'background': '#1E1E2E',
      'cursor': '#F5E0DC',
      'palette': {'1': '#F38BA8'},
    });
    expect(parsedTheme, isNotNull);
    expect(parsedTheme!.background, const Color(0xFF1E1E2E));
    expect(parsedTheme.palette[1], const Color(0xFFF38BA8));
    ctrl.setThemeOverride(parsedTheme);
    ctrl.applyTheme(
      foreground: const Color(0xFFE6EDF3),
      background: const Color(0xFF0D1117),
      cursor: const Color(0xFF58A6FF),
      dark: true,
    );
    expect(ctrl.themeOverride, parsedTheme);
  });

  testWidgets(
    'Space Overview filters terminals by search query and customizes key bar',
    (tester) async {
      final link = _Link()
        ..terminals = [
          {..._t('t1', status: 'idle', program: 'claude'), 'cwd': '/w'},
          {..._t('t2', status: 'idle', program: 'nvim'), 'cwd': '/w'},
        ];
      for (final t in link.terminals) {
        (t['foreground'] as Map)['cwd'] = t['cwd'];
      }
      await tester.pumpWidget(
        _app(
          TerminalPage(
            repository: TerminalsRepository(link),
            terminal: HerdrTerminal.fromJson(link.terminals[0]),
          ),
        ),
      );
      await tester.pumpAndSettle();

      // Open Space Overview and search for "nvim" -> only t2 stays visible.
      await tester.tap(find.byKey(const Key('terminal-spaces-pill')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('space-search-toggle')));
      await tester.pumpAndSettle();
      await tester.enterText(find.byKey(const Key('space-search')), 'nvim');
      await tester.pumpAndSettle();
      expect(find.byKey(const ValueKey('terminal-tab-t2')), findsOneWidget);
      expect(find.byKey(const ValueKey('terminal-tab-t1')), findsNothing);
      await tester.tap(find.byKey(const Key('space-back')));
      await tester.pumpAndSettle();

      // Open Customize key bar sheet from overflow menu and save.
      await tester.tap(find.byKey(const Key('terminal-more')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('terminal-customize-keys')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('terminal-keybar-sheet')), findsOneWidget);
      await tester.tap(find.byKey(const Key('terminal-keybar-save')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('terminal-keybar-sheet')), findsNothing);
    },
  );
}

/// A computer whose first paint arrives before its answer to the attach.
class _EarlyLink extends _Link {
  @override
  Future<Json> call(String method, Json params) async {
    if (method == '_baya/terminal_attach') {
      calls.add((method, params));
      frames.add(
        DataFrame(
          params['stream'] as int,
          0,
          Uint8List.fromList(utf8.encode('painted early\r\n')),
        ),
      );
      await Future<void>.delayed(Duration.zero);
      return {'terminal': _t(params['terminal'] as String)};
    }
    return super.call(method, params);
  }
}
