// AgentMarkdown renders fenced code with a copy button.

import 'package:app/ui/chat/widgets/agent_markdown.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  Future<void> pump(WidgetTester tester, String md) {
    return tester.pumpWidget(
      MaterialApp(home: Scaffold(body: AgentMarkdown(md))),
    );
  }

  testWidgets('fenced code block shows a copy button', (tester) async {
    await pump(tester, '```dart\nfinal x = 1;\n```');
    await tester.pump();
    expect(find.byKey(const Key('code-copy')), findsOneWidget);
    expect(find.textContaining('final x = 1;'), findsOneWidget);
  });

  testWidgets('tapping copy puts the code on the clipboard', (tester) async {
    final calls = <MethodCall>[];
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      SystemChannels.platform,
      (call) async {
        if (call.method == 'Clipboard.setData') calls.add(call);
        return null;
      },
    );
    addTearDown(
      () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform,
        null,
      ),
    );

    await pump(tester, '```\nhello code\n```');
    await tester.pump();
    await tester.tap(find.byKey(const Key('code-copy')));
    await tester.pump();

    expect(calls, isNotEmpty, reason: 'Clipboard.setData was invoked');
    final text = (calls.first.arguments as Map)['text'] as String;
    expect(text, contains('hello code'));
  });

  testWidgets('plain prose renders without a code block', (tester) async {
    await pump(tester, 'just a normal sentence.');
    await tester.pump();
    expect(find.byKey(const Key('code-copy')), findsNothing);
  });

  testWidgets('rich markdown respects the transcript reading width', (
    tester,
  ) async {
    tester.view.physicalSize = const Size(1000, 800);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);

    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: Center(
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 760),
              child: const AgentMarkdown(
                '# Status\n\n'
                '> The build is ready.\n\n'
                '| Check | Result |\n'
                '| --- | --- |\n'
                '| Tests | Passing |\n\n'
                '1. Keep the transcript readable.',
              ),
            ),
          ),
        ),
      ),
    );
    await tester.pump();

    expect(find.text('Status'), findsOneWidget);
    expect(find.text('Tests'), findsOneWidget);
    expect(tester.getSize(find.byType(Table)).width, lessThanOrEqualTo(760));
    expect(tester.takeException(), isNull);
  });

  test('a bare localhost URL becomes a link, outside code', () {
    expect(
      linkLocalhost('Open http://localhost:5173/login.'),
      'Open <http://localhost:5173/login>.',
    );
    expect(
      linkLocalhost('(at http://localhost:3000)'),
      '(at <http://localhost:3000>)',
    );
    // Already a link, or code: as written.
    const kept = [
      '<http://localhost:5173>',
      '[app](http://localhost:5173)',
      'run `curl http://localhost:8080/health`',
      '```\ncurl http://localhost:8080\n```',
      'see https://example.com',
    ];
    for (final md in kept) {
      expect(linkLocalhost(md), md);
    }
  });

  testWidgets('GitHub alerts render titled, without their marker', (
    tester,
  ) async {
    await pump(tester, '> [!WARNING]\n> Run the tests first.');
    expect(find.textContaining('[!WARNING]'), findsNothing);
    expect(find.textContaining('Run the tests first.'), findsOneWidget);
  });

  testWidgets('a table straight under text is still a table', (tester) async {
    await pump(
      tester,
      'Intro line\n| A | B |\n| --- | --- |\n| 1 | 2 |\nAfter',
    );
    await tester.pump();
    expect(find.byType(Table), findsOneWidget);
    expect(find.textContaining('After'), findsOneWidget);
  });

  test('tables get their blank lines, code blocks are left alone', () {
    expect(
      separateTables('Text\n| A | B |\n| - | - |\n| 1 | 2 |\nMore'),
      'Text\n\n| A | B |\n| - | - |\n| 1 | 2 |\n\nMore',
    );
    const code = '```\nText\n| A |\n| - |\n```';
    expect(separateTables(code), code);
  });

  test(
    'Chinese and Latin get a quarter-em apart, code and URLs stay intact',
    () {
      expect(spaceCjk('用Flutter写3个页面'), '用 Flutter 写 3 个页面');
      expect(spaceCjk('运行 `npm test`和`a中b`'), '运行 `npm test`和`a中b`');
      expect(spaceCjk('```\n中a\n```'), '```\n中a\n```');
      expect(
        spaceCjk('查看 [文档](https://example.com/中文a1) 详情'),
        '查看 [文档](https://example.com/中文a1) 详情',
      );
      expect(spaceCjk('only latin'), 'only latin');
    },
  );

  test('remendStreamingMarkdown closes trailing unclosed tokens cleanly', () {
    expect(remendStreamingMarkdown('Hello **world'), 'Hello **world**');
    expect(remendStreamingMarkdown('Run `git status'), 'Run `git status`');
    expect(remendStreamingMarkdown('Old ~~text'), 'Old ~~text~~');
    expect(
      remendStreamingMarkdown('See [docs](https://ex.io/a'),
      'See [docs](https://ex.io/a)',
    );
    expect(
      remendStreamingMarkdown('```dart\nfinal x = 1;'),
      '```dart\nfinal x = 1;\n```',
    );
    // Bullet lists and already-balanced text are left untouched.
    expect(
      remendStreamingMarkdown('* item one\n* item two'),
      '* item one\n* item two',
    );
    expect(remendStreamingMarkdown('**done** and `ok`'), '**done** and `ok`');
  });

  test(
    'splitMarkdownBlocks isolates paragraphs, fences, and tables safely',
    () {
      expect(
        splitMarkdownBlocks(
          'Intro paragraph.\n\n```dart\nfinal a = 1;\n\nfinal b = 2;\n```\n\nClosing **tail',
        ),
        [
          'Intro paragraph.',
          '```dart\nfinal a = 1;\n\nfinal b = 2;\n```',
          'Closing **tail',
        ],
      );

      // Unclosed trailing fence stays in a single trailing block.
      expect(
        splitMarkdownBlocks('Header\n\n```python\ndef f():\n\n    return 1'),
        ['Header', '```python\ndef f():\n\n    return 1'],
      );

      // Reference-style links keep the whole document together.
      const withRef = 'See [docs][1].\n\n[1]: https://example.com';
      expect(splitMarkdownBlocks(withRef), [withRef]);
    },
  );

  testWidgets(
    'streaming AgentMarkdown freezes completed prefix blocks and updates only the tail',
    (tester) async {
      await tester.pumpWidget(
        const MaterialApp(
          home: Scaffold(
            body: AgentMarkdown(
              'First completed paragraph.\n\n```dart\nfinal x = 1;\n```\n\nTyping **now',
              streaming: true,
            ),
          ),
        ),
      );
      await tester.pump();
      expect(find.byKey(const Key('agent-markdown-blocks')), findsOneWidget);
      final frozenBefore = tester.element(
        find.byKey(const ValueKey('md-block-0')),
      );
      expect(find.textContaining('Typing now'), findsOneWidget);

      // Append more tokens to the active tail: block 0 element is reused untouched.
      await tester.pumpWidget(
        const MaterialApp(
          home: Scaffold(
            body: AgentMarkdown(
              'First completed paragraph.\n\n```dart\nfinal x = 1;\n```\n\nTyping **now** and more',
              streaming: true,
            ),
          ),
        ),
      );
      await tester.pump();
      final frozenAfter = tester.element(
        find.byKey(const ValueKey('md-block-0')),
      );
      expect(identical(frozenBefore, frozenAfter), isTrue);
      expect(find.textContaining('Typing now and more'), findsOneWidget);
    },
  );
}
