import 'package:app/acp/acp.dart';
import 'package:app/acp/json_rpc.dart';
import 'package:app/data/hosts/host_connection.dart';
import 'package:app/l10n/app_localizations.dart';
import 'package:app/ui/chat/widgets/agent_question_card.dart';
import 'package:app/ui/core/code/code_view.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_action_button.dart';
import 'package:cryptography/cryptography.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';

import '../../support/acp_harness.dart';

/// A computer that only takes answers.
class _Host extends HostConnection {
  _Host()
    : super(
        host: testPeer(),
        connect: FakeHost().connect,
        identity: () => Ed25519().newKeyPair(),
      );

  final calls = <(String, Json)>[];

  @override
  Future<Json> call(
    String method, [
    Json params = const {},
    Duration? timeout,
  ]) async {
    calls.add((method, params));
    return {};
  }
}

Future<_Host> _show(
  WidgetTester tester,
  AgentQuestion question, {
  VoidCallback? onOpenTerminal,
}) async {
  final host = _Host();
  await tester.pumpWidget(
    MaterialApp(
      theme: buildLightTheme(),
      localizationsDelegates: AppLocalizations.localizationsDelegates,
      supportedLocales: AppLocalizations.supportedLocales,
      home: Scaffold(
        body: AgentQuestionCard(
          host: host,
          question: question,
          agentName: 'Claude Code',
          onOpenTerminal: onOpenTerminal,
        ),
      ),
    ),
  );
  await tester.pumpAndSettle();
  return host;
}

void main() {
  testWidgets('leave for a tool: what it would do, then once, always or no', (
    tester,
  ) async {
    final host = await _show(
      tester,
      const AgentQuestion(
        id: 'q1',
        event: 'PermissionRequest',
        tool: 'Bash',
        input: {'command': 'rm -rf build', 'description': 'Clean the build'},
        always: true,
      ),
    );
    expect(find.text('rm -rf build'), findsOneWidget);
    expect(find.text('Clean the build'), findsOneWidget);
    expect(find.byKey(const Key('question-always')), findsOneWidget);
    await tester.tap(find.byKey(const Key('question-deny')));
    await tester.pump();
    expect(host.calls.single.$1, '_baya/question_answer');
    expect(host.calls.single.$2, {
      'id': 'q1',
      'answer': {'decision': 'deny'},
    });
  });

  testWidgets('questions: picked as asked, or in the person\'s own words', (
    tester,
  ) async {
    final host = await _show(
      tester,
      const AgentQuestion(
        id: 'q2',
        event: 'PreToolUse',
        tool: 'AskUserQuestion',
        input: {
          'questions': [
            {
              'question': 'Which framework?',
              'header': 'Framework',
              'multiSelect': false,
              'options': [
                {'label': 'React', 'description': 'Components'},
                {'label': 'Vue', 'description': 'Progressive'},
              ],
            },
            {
              'question': 'Which extras?',
              'header': 'Extras',
              'multiSelect': true,
              'options': [
                {'label': 'Tests', 'description': ''},
                {'label': 'Lint', 'description': ''},
              ],
            },
          ],
        },
      ),
    );
    final submit = find.byKey(const Key('question-submit'));
    // Not until every question has an answer.
    expect(tester.widget<BayaActionButton>(submit).onPressed, isNull);
    await tester.tap(find.text('Vue'));
    await tester.tap(find.text('React'));
    await tester.ensureVisible(find.text('Tests'));
    await tester.tap(find.text('Tests'));
    await tester.tap(find.text('Lint'));
    await tester.pump();
    await tester.ensureVisible(submit);
    await tester.tap(submit);
    await tester.pump();
    expect(host.calls.single.$2, {
      'id': 'q2',
      'answer': {
        'answers': {
          'Which framework?': 'React',
          'Which extras?': 'Tests, Lint',
        },
      },
    });
  });

  testWidgets(
    'Edit preview shows DiffView, always scope, queue counter, and defer action',
    (tester) async {
      var openedTerminal = false;
      final host = await _show(
        tester,
        const AgentQuestion(
          id: 'q3',
          event: 'PermissionRequest',
          tool: 'Edit',
          input: {
            'file_path': '/repo/lib/main.dart',
            'old_string': 'const port = 3000;',
            'new_string': 'const port = 8080;',
          },
          always: true,
          alwaysSummary: 'Edit in /repo/lib',
          pendingCount: 3,
        ),
        onOpenTerminal: () => openedTerminal = true,
      );
      expect(find.byType(DiffView), findsOneWidget);
      expect(find.text('1/3'), findsOneWidget);
      expect(find.text('Edit in /repo/lib'), findsOneWidget);
      await tester.tap(find.byKey(const Key('question-defer')));
      await tester.pumpAndSettle();
      expect(openedTerminal, isTrue);
      expect(host.calls.single.$1, '_baya/question_answer');
      expect(host.calls.single.$2, {
        'id': 'q3',
        'answer': {'decision': 'defer'},
      });
    },
  );

  testWidgets('Write preview shows CodeBlock', (tester) async {
    await _show(
      tester,
      const AgentQuestion(
        id: 'q4',
        event: 'PermissionRequest',
        tool: 'Write',
        input: {
          'file_path': '/repo/hello.py',
          'content': 'print("hello world")\n',
        },
      ),
    );
    expect(find.byType(CodeBlock), findsOneWidget);
    expect(find.text('/repo/hello.py'), findsOneWidget);
  });
}
