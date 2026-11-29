import 'package:app/acp/acp.dart';
import 'package:app/domain/session_state.dart';
import 'package:app/l10n/app_localizations.dart';
import 'package:app/ui/chat/widgets/tool_activity_details.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  testWidgets('a command and what it printed are shown apart', (tester) async {
    await tester.pumpWidget(
      MaterialApp(
        theme: buildLightTheme(),
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        home: const Scaffold(
          body: SingleChildScrollView(
            child: ToolActivityDetails(
              tool: ToolEvent(
                id: 't1',
                toolCallId: 't1',
                title: 'ls',
                kind: ToolKind.execute,
                status: ToolEventStatus.completed,
                rawInput: {'command': 'ls -la'},
                rawOutput: 'a.txt\nb.txt',
              ),
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    final command = find.byKey(const Key('tool-command'));
    final result = find.byKey(const Key('tool-result'));
    expect(command, findsOneWidget);
    expect(result, findsOneWidget);
    // Its own block, below the command's, not inside it.
    expect(
      find.descendant(of: command, matching: find.textContaining('a.txt')),
      findsNothing,
    );
    expect(
      tester.getRect(result).top,
      greaterThan(tester.getRect(command).bottom),
    );
  });
}
