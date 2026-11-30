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

    await tester.tap(find.byKey(const Key('terminal-key-interrupt')));
    // Straight into the terminal: ctrl applies to the next key typed.
    await tester.tap(find.byKey(const Key('terminal-input-mode')));
    await tester.pump();
    await tester.tap(find.byKey(const Key('terminal-key-ctrl')));
    await tester.pump();
    // The keys field holds a marker; what follows it is typed.
    tester.testTextInput.enterText('  d');
    await tester.pump();
    expect(link.typed, ['\x03', '\x04']);

    // Back online: the same terminal again, on a new stream, as resumed.
    link.up.add(null);
    await tester.pumpAndSettle();
    expect(link.attaches, hasLength(2));
    expect(link.attaches.last['resumed'], true);
    expect(link.attaches.last['stream'], isNot(attach['stream']));
    // A fresh screen for the paint that follows.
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
    // Wider than the phone: dragged sideways.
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
    // From a point on screen: the terminal is wider than the phone.
    final on =
        tester.getTopLeft(find.byKey(const Key('terminal-screen'))) +
        const Offset(100, 200);
    await tester.dragFrom(on, const Offset(0, 300));
    await tester.pumpAndSettle();
    // The shell's scrollback, here on the phone.
    expect(screen().scrolledBack, greaterThan(0));
    expect(find.byKey(const Key('terminal-to-bottom')), findsOneWidget);

    // A full-screen program that takes the wheel (pi): drags are wheel turns.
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

  testWidgets('tapping the line field brings the keyboard up', (tester) async {
    final link = _Link();
    await tester.pumpWidget(
      _app(
        TerminalPage(
          repository: TerminalsRepository(link),
          terminal: HerdrTerminal.fromJson({
            ..._t('t1'),
            'cols': 90,
            'rows': 30,
          }),
          fixed: true,
        ),
      ),
    );
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('terminal-compose')));
    await tester.pumpAndSettle();
    expect(tester.testTextInput.isVisible, isTrue);
    expect(
      tester
          .widget<TextField>(find.byKey(const Key('terminal-compose')))
          .focusNode
          ?.hasFocus,
      isTrue,
    );
    // Painting goes on (as it does while typing) without taking it away.
    link.paint('output\r\n');
    await tester.pumpAndSettle();
    expect(tester.testTextInput.isVisible, isTrue);
    // The keyboard put away by hand: the field lets go, and the next tap
    // brings it back.
    tester.view.viewInsets = const FakeViewPadding(bottom: 900);
    await tester.pumpAndSettle();
    tester.view.viewInsets = FakeViewPadding.zero;
    await tester.pumpAndSettle();
    addTearDown(tester.view.resetViewInsets);
    final field = tester.widget<TextField>(
      find.byKey(const Key('terminal-compose')),
    );
    expect(field.focusNode?.hasFocus, isFalse);
    await tester.tap(find.byKey(const Key('terminal-compose')));
    await tester.pumpAndSettle();
    expect(field.focusNode?.hasFocus, isTrue);
  });

  testWidgets('the terminals beside one are tabs to switch between', (
    tester,
  ) async {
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
    expect(find.byKey(const ValueKey('terminal-tab-t1')), findsOneWidget);
    expect(find.byKey(const ValueKey('terminal-tab-t2')), findsOneWidget);
    expect(find.byKey(const ValueKey('terminal-tab-t3')), findsNothing);
    await tester.tap(find.byKey(const ValueKey('terminal-tab-t2')));
    await tester.pumpAndSettle();
    expect(link.attaches.last['terminal'], 't2');
  });

  testWidgets('every terminal keeps the computer\'s size, however reached', (
    tester,
  ) async {
    final link = _Link()
      ..terminals = [
        {..._t('t1'), 'cwd': '/w'},
        {..._t('t2'), 'cwd': '/w', 'created_ms': 2000},
      ];
    for (final t in link.terminals) {
      (t['foreground'] as Map)['cwd'] = t['cwd'];
    }
    await tester.pumpWidget(
      _app(
        TerminalPage(
          repository: TerminalsRepository(link),
          terminal: HerdrTerminal.fromJson(link.terminals[0]),
          fixed: true,
        ),
      ),
    );
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey('terminal-tab-t2')));
    await tester.pumpAndSettle();
    // Watched at the computer's size, as the one it was reached from.
    expect(link.attaches.last['terminal'], 't2');
    expect(link.attaches.last['observe'], isTrue);
  });

  testWidgets(
    'a tab closes its terminal; closing the one shown shows the next',
    (tester) async {
      final link = _Link()
        ..terminals = [
          {..._t('t1'), 'cwd': '/w'},
          {..._t('t2'), 'cwd': '/w', 'created_ms': 2000},
          {..._t('t3'), 'cwd': '/w', 'created_ms': 3000},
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
      // Another one: it goes, this one stays in view.
      await tester.tap(find.byKey(const ValueKey('terminal-tab-close-t3')));
      await tester.pumpAndSettle();
      expect(link.calls.last.$1, '_baya/terminal_close');
      expect(link.calls.last.$2, {'terminal': 't3'});
      expect(find.byKey(const ValueKey('terminal-tab-t3')), findsNothing);
      // The one in view: its neighbour takes its place.
      await tester.tap(find.byKey(const ValueKey('terminal-tab-close-t1')));
      await tester.pumpAndSettle();
      expect(link.calls.where((c) => c.$1 == '_baya/terminal_close').last.$2, {
        'terminal': 't1',
      });
      expect(link.attaches.last['terminal'], 't2');
    },
  );

  testWidgets('a tab\'s name sits in its middle', (tester) async {
    final link = _Link()
      ..terminals = [
        {..._t('t1'), 'cwd': '/w'},
      ];
    (link.terminals[0]['foreground'] as Map)['cwd'] = '/w';
    await tester.pumpWidget(
      _app(
        TerminalPage(
          repository: TerminalsRepository(link),
          terminal: HerdrTerminal.fromJson(link.terminals[0]),
        ),
      ),
    );
    await tester.pumpAndSettle();
    final tab = tester.getRect(find.byKey(const ValueKey('terminal-tab-t1')));
    final name = tester.getRect(
      find.descendant(
        of: find.byKey(const ValueKey('terminal-tab-t1')),
        matching: find.byType(Text),
      ),
    );
    expect((name.center.dy - tab.center.dy).abs(), lessThan(1));
  });

  testWidgets('it opens to read; a line is composed, then sent', (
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
    // No keyboard until asked for.
    expect(tester.testTextInput.isVisible, isFalse);
    // A tap on the terminal asks: the line's field takes it.
    await tester.tapAt(
      tester.getCenter(find.byKey(const Key('terminal-screen'))),
    );
    await tester.pumpAndSettle();
    expect(
      tester
          .widget<TextField>(find.byKey(const Key('terminal-compose')))
          .focusNode
          ?.hasFocus,
      isTrue,
    );
    await tester.enterText(
      find.byKey(const Key('terminal-compose')),
      'git status',
    );
    await tester.tap(find.byKey(const Key('terminal-send')));
    await tester.pump();
    expect(link.typed, ['git status', '\r']);
    expect(find.text('git status'), findsNothing);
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

    // Answered: hc says it works again, and the answers go.
    link.terminals = [_t('t2', status: 'working', program: 'claude')];
    link.events.add((method: '_baya/terminals_changed', params: const {}));
    await tester.pumpAndSettle();
    expect(find.byKey(const Key('terminal-answers')), findsNothing);
  });

  testWidgets('a pinch resizes the text and the terminal with it', (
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
    final cols = link.attaches.single['cols'] as int;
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
    expect(kept, lessThan(13));
    final resize = link.notes.lastWhere((n) => n.$1 == '_baya/terminal_resize');
    expect(resize.$2['cols'] as int, greaterThan(cols));
  });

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

  testWidgets(
    'fixed terminal toggles fit-to-width, finds matches, and sends Shift+Tab',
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

      // Fit-to-width toggle switches from horizontal scroll to FittedBox.
      expect(find.byKey(const Key('terminal-sideways')), findsOneWidget);
      await tester.tap(find.byKey(const Key('terminal-fit-width')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('terminal-fit-box')), findsOneWidget);
      await tester.tap(find.byKey(const Key('terminal-fit-width')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('terminal-sideways')), findsOneWidget);

      // In-terminal search counts visible matches.
      link.paint('alpha beta alpha\r\n');
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('terminal-find-toggle')));
      await tester.pumpAndSettle();
      await tester.enterText(
        find.byKey(const Key('terminal-find-input')),
        'alpha',
      );
      await tester.pumpAndSettle();
      expect(find.text('2'), findsOneWidget);
      await tester.tap(find.byKey(const Key('terminal-find-close')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('terminal-find-bar')), findsNothing);

      // Shift+Tab sends backtab CSI Z via libghostty KeyEncoder.
      await tester.tap(find.byKey(const Key('terminal-key-shift-tab')));
      await tester.pump();
      expect(link.typed.last, '\x1b[Z');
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
  });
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
