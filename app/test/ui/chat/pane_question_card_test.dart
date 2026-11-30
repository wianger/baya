import 'package:app/ui/chat/widgets/pane_question_card.dart';
import 'package:app/ui/core/widgets/baya_action_button.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('a TUI question reads without its frame, its choices apart', () {
    const screen = '''
╭──────────────────────────────────────────────╮
│ Do you want to run this command?              │
│   rm -rf build                                │
│                                               │
│ ❯ 1. Yes                                      │
│   2. Yes, and don't ask again                 │
│   3. No                                       │
╰──────────────────────────────────────────────╯
''';
    final lines = questionLines(screen);
    expect(lines.first, 'Do you want to run this command?');
    expect(questionChoices(lines), [
      ('1', 'Yes'),
      ('2', "Yes, and don't ask again"),
      ('3', 'No'),
    ]);
    expect(hasYesNoPrompt(lines), isFalse);

    final parsed = parsePanePrompt(screen, blockedKind: 'permission');
    expect(parsed.isApproval, isTrue);
    expect(parsed.kindLabel, 'command');
    expect(parsed.detail, 'rm -rf build');
    expect(parsed.actions.map((a) => (a.label, a.tone, a.text)), [
      ('Yes', BayaActionTone.primary, '1'),
      ("Yes, and don't ask again", BayaActionTone.secondary, '2'),
      ('No', BayaActionTone.danger, '3'),
    ]);
  });

  test('parses unnumbered cursor-selected TUI approval menus into arrow-key actions', () {
    const screen = '''
Approval needed
  pnpm db:migrate

❯ Allow once
  Allow session
  Decline
Use ↑↓ to navigate · Enter to select
''';
    final parsed = parsePanePrompt(screen, blockedKind: 'permission');
    expect(parsed.isApproval, isTrue);
    expect(parsed.kindLabel, 'command');
    expect(parsed.detail, 'pnpm db:migrate');
    expect(parsed.actions.map((a) => (a.label, a.tone, a.keys.join(','))), [
      ('Allow once', BayaActionTone.primary, 'enter'),
      ('Allow session', BayaActionTone.secondary, 'down,enter'),
      ('Decline', BayaActionTone.danger, 'down,down,enter'),
    ]);
  });

  test('detects y/N prompts and strips OSC ST sequences', () {
    const screen =
        '\x1b]8;;https://example.com\x1b\\Proceed with overwrite? (y/N)\x1b]8;;\x1b\\\n';
    final lines = questionLines(screen);
    expect(lines, ['Proceed with overwrite? (y/N)']);
    expect(hasYesNoPrompt(lines), isTrue);
  });
}
