import 'package:app/data/hosts/session_controller.dart';
import 'package:app/ui/changes/changes_page.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';

import '../../support/acp_harness.dart';

void main() {
  testWidgets('reviews a file, reverts one hunk, then commits', (tester) async {
    var files = <Map<String, dynamic>>[
      {'path': 'src/a.ts', 'status': 'M', 'added': 2, 'removed': 1},
    ];
    var hunks = <Map<String, dynamic>>[
      {
        'header': '@@ -1,2 +1,2 @@',
        'oldStart': 1,
        'newStart': 1,
        'lines': [
          {'kind': '-', 'text': 'const a = 1;'},
          {'kind': '+', 'text': 'const a = 2;'},
        ],
      },
      {
        'header': '@@ -9,1 +9,2 @@',
        'oldStart': 9,
        'newStart': 9,
        'lines': [
          {'kind': ' ', 'text': 'export {};'},
          {'kind': '+', 'text': 'log(a);'},
        ],
      },
    ];
    final host = FakeHost(sessions: [testSession()]);
    host.handlers['_baya/git_status'] = (_) => {
      'branch': 'main',
      'upstream': 'origin/main',
      'ahead': 0,
      'behind': 0,
      'files': files,
    };
    host.handlers['_baya/git_diff'] = (_) => {
      'path': 'src/a.ts',
      'hunks': hunks,
    };
    host.handlers['_baya/git_revert'] = (params) {
      hunks = [hunks[1]];
      return {'path': 'src/a.ts', 'hunks': hunks};
    };
    host.handlers['_baya/git_commit'] = (_) {
      files = [];
      return {'commit': 'abc1234'};
    };
    final hosts = testHosts(MemoryStorage([testPeer()]), host);
    await hosts.start();
    await pumpOnline(tester, hosts);
    final session = SessionController(hosts.all.single, 's1');
    await tester.pumpWidget(
      MaterialApp(
        theme: buildDarkTheme(),
        home: ChangesPage(session: session),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.text('a.ts'), findsOneWidget);

    await tester.tap(find.byKey(const ValueKey('change-src/a.ts')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('hunk-1')), findsOneWidget);
    // Reverting takes two taps.
    await tester.tap(find.byKey(const ValueKey('revert-hunk-0')));
    await tester.pump();
    expect(host.calls.where((c) => c.method == '_baya/git_revert'), isEmpty);
    await tester.tap(find.byKey(const ValueKey('revert-hunk-0')));
    await tester.pumpAndSettle();
    final revert = host.calls.lastWhere((c) => c.method == '_baya/git_revert');
    expect(revert.params, containsPair('hunk', 0));
    expect(find.byKey(const ValueKey('hunk-1')), findsNothing);

    await tester.pageBack();
    await tester.pumpAndSettle();
    await tester.enterText(find.byKey(const Key('commit-message')), 'Fix a');
    await tester.pump();
    await tester.tap(find.byKey(const Key('commit')));
    await tester.pumpAndSettle();
    final commit = host.calls.lastWhere((c) => c.method == '_baya/git_commit');
    expect(commit.params['message'], 'Fix a');
    expect(find.text('No changes'), findsOneWidget);

    await tester.pumpWidget(const SizedBox());
    session.dispose();
    hosts.dispose();
  });

  testWidgets('manages git worktrees and parses intra-line diff spans', (
    tester,
  ) async {
    final parsed = gitHunkLines({
      'oldStart': 1,
      'newStart': 1,
      'lines': [
        {
          'kind': '-',
          'text': 'const a = 1;',
          'spans': [
            [10, 11],
          ],
        },
        {
          'kind': '+',
          'text': 'const a = 2;',
          'spans': [
            [10, 11],
          ],
        },
      ],
    });
    expect(parsed[0].spans, [(10, 11)]);
    expect(parsed[1].spans, [(10, 11)]);

    var worktrees = <Map<String, dynamic>>[
      {
        'path': '/repo',
        'branch': 'main',
        'head': '1234567890',
        'current': true,
        'managed': false,
      },
      {
        'path': '/repo/.baya/worktrees/fix-1',
        'branch': 'baya/fix-1',
        'head': 'abcdef1234',
        'current': false,
        'managed': true,
      },
    ];
    final host = FakeHost(sessions: [testSession()]);
    host.handlers['_baya/git_status'] = (_) => {
      'branch': 'main',
      'upstream': 'origin/main',
      'ahead': 0,
      'behind': 0,
      'files': const <Map<String, dynamic>>[],
    };
    host.handlers['_baya/worktree_list'] = (_) => {'worktrees': worktrees};
    host.handlers['_baya/worktree_create'] = (params) {
      final name = params['name'] as String;
      final created = {
        'path': '/repo/.baya/worktrees/$name',
        'branch': 'baya/$name',
        'head': '9999999',
        'current': false,
        'managed': true,
      };
      worktrees = [...worktrees, created];
      return created;
    };
    host.handlers['_baya/worktree_remove'] = (params) {
      worktrees = worktrees.where((w) => w['path'] != params['path']).toList();
      return {'ok': true};
    };

    final hosts = testHosts(MemoryStorage([testPeer()]), host);
    await hosts.start();
    await pumpOnline(tester, hosts);
    final session = SessionController(hosts.all.single, 's1');
    await tester.pumpWidget(
      MaterialApp(
        theme: buildDarkTheme(),
        home: ChangesPage(session: session),
      ),
    );
    await tester.pumpAndSettle();

    await tester.tap(find.byKey(const Key('changes-worktrees')));
    await tester.pumpAndSettle();
    expect(find.text('baya/fix-1'), findsOneWidget);

    await tester.enterText(find.byKey(const Key('worktree-name')), 'exp-2');
    await tester.pump();
    await tester.tap(find.byKey(const Key('worktree-create')));
    await tester.pumpAndSettle();
    expect(find.text('baya/exp-2'), findsOneWidget);

    await tester.tap(find.byKey(const ValueKey('worktree-remove-1')));
    await tester.pumpAndSettle();
    expect(find.text('baya/fix-1'), findsNothing);

    // One-tap launch new agent session inside a worktree.
    host.handlers['session/new'] = (params) => {
      'sessionId': 'sess-wt-new',
      'cwd': params['cwd'],
    };
    await tester.tap(find.byKey(const ValueKey('worktree-new-session-1')));
    await tester.pumpAndSettle();
    final created = host.calls.lastWhere((c) => c.method == 'session/new');
    expect(created.params['cwd'], '/repo/.baya/worktrees/exp-2');

    await tester.pumpWidget(const SizedBox());
    session.dispose();
    hosts.dispose();
  });

  testWidgets('switches git branches, stashes changes, and views commit log', (
    tester,
  ) async {
    var currentBranch = 'main';
    var stashes = <Map<String, dynamic>>[];
    final host = FakeHost(sessions: [testSession()]);
    host.handlers['_baya/git_status'] = (_) => {
      'branch': currentBranch,
      'upstream': 'origin/$currentBranch',
      'ahead': 0,
      'behind': 0,
      'files': const <Map<String, dynamic>>[],
    };
    host.handlers['_baya/git_branches'] = (_) => {
      'current': currentBranch,
      'branches': [
        {'name': 'main', 'current': currentBranch == 'main'},
        {'name': 'dev', 'current': currentBranch == 'dev'},
      ],
    };
    host.handlers['_baya/git_checkout'] = (params) {
      currentBranch = params['branch'] as String;
      return {'branch': currentBranch};
    };
    host.handlers['_baya/git_stash'] = (params) {
      if (params['action'] == 'push') {
        stashes = [
          {'ref': 'stash@{0}', 'message': 'WIP on main'},
        ];
      } else if (params['action'] == 'pop') {
        stashes = [];
      }
      return {'ok': true, 'stashes': stashes};
    };
    host.handlers['_baya/git_log'] = (_) => {
      'commits': [
        {
          'hash': 'a1b2c3d',
          'subject': 'Add web preview',
          'author': 'Alice',
          'relative': '2 minutes ago',
        },
      ],
    };

    final hosts = testHosts(MemoryStorage([testPeer()]), host);
    await hosts.start();
    await pumpOnline(tester, hosts);
    final session = SessionController(hosts.all.single, 's1');
    await tester.pumpWidget(
      MaterialApp(
        theme: buildDarkTheme(),
        home: ChangesPage(session: session),
      ),
    );
    await tester.pumpAndSettle();

    await tester.tap(find.byKey(const Key('changes-branches')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey('branch-dev')));
    await tester.pumpAndSettle();
    expect(currentBranch, 'dev');

    // Switch to Stash tab and push a stash.
    await tester.tap(find.text('Stash'));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('git-stash-push')));
    await tester.pumpAndSettle();
    expect(find.text('WIP on main'), findsOneWidget);

    // Switch to Log tab and see recent commit.
    await tester.tap(find.text('Log'));
    await tester.pumpAndSettle();
    expect(find.text('Add web preview'), findsOneWidget);

    await tester.pumpWidget(const SizedBox());
    session.dispose();
    hosts.dispose();
  });
}
