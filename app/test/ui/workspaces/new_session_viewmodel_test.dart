import 'dart:async';

import 'package:app/acp/acp.dart';

import 'package:app/domain/workspaces/workspace_repository.dart';
import 'package:app/ui/workspaces/states/new_session_state.dart';
import 'package:app/ui/workspaces/viewmodels/new_session_viewmodel.dart';
import 'package:flutter_test/flutter_test.dart';

const claude = WorkspaceAgent(id: 'claude', label: 'Claude Code');
const codex = WorkspaceAgent(id: 'codex', label: 'Codex');
const pi = WorkspaceAgent(id: 'pi', label: 'Pi');
const host = WorkspaceHost(id: 'computer', label: 'Computer', online: true);
const secondHost = WorkspaceHost(
  id: 'second-computer',
  label: 'Second computer',
  online: true,
);
const defaultLaunch = NewSessionLaunch(
  workspaces: [
    WorkspaceGroup(
      workspaceKey: 'computer:workspace:default',
      deviceId: 'computer',
      label: 'Default',
      subtitle: '1 session',
    ),
    WorkspaceGroup(
      workspaceKey: 'computer:workspace:secondary',
      deviceId: 'computer',
      label: 'Secondary',
      subtitle: 'No sessions yet',
    ),
    WorkspaceGroup(
      workspaceKey: 'second-computer:workspace:default',
      deviceId: 'second-computer',
      label: 'Second workspace',
      subtitle: '2 sessions',
    ),
  ],
  selectedWorkspace: 'computer:workspace:default',
);
WorkspaceDirectory directory(
  String path, {
  List<WorkspaceAgent> agents = const [claude, codex],
}) => WorkspaceDirectory(
  path: path,
  home: '/home',
  parent: '/',
  roots: const ['/'],
  folders: const [WorkspaceFolder(name: 'project', path: '/project')],
  agents: agents,
);

class FakeWorkspaces extends IWorkspaceRepository {
  FakeWorkspaces({List<WorkspaceHost>? hosts}) : hosts = hosts ?? const [host];
  final List<WorkspaceHost> hosts;
  @override
  Future<List<WorkspaceHost>> listHosts() async => hosts;
  Future<WorkspaceDirectory> Function(String)? onBrowse;
  Future<WorkspaceDirectory> Function(String, String)? onBrowseHost;
  final requestedHosts = <String>[];
  final opened = <WorkspaceAgent>[];
  final continued = <String?>[];
  final spaces = <String?>[];
  final headlessFlags = <bool>[];
  @override
  Future<WorkspaceDirectory> browse(
    String hostId, {
    String? path,
    bool showHidden = false,
  }) async {
    requestedHosts.add(hostId);
    final resolvedPath = path ?? '/home';
    if (onBrowseHost != null) {
      return onBrowseHost!(hostId, resolvedPath);
    }
    return onBrowse == null
        ? directory(resolvedPath)
        : await onBrowse!(resolvedPath);
  }

  @override
  Future<List<AgentSessionInfo>> agentSessions(
    String hostId,
    String path,
    WorkspaceAgent agent,
  ) async => const [AgentSessionInfo('old-1', 'Earlier work')];

  @override
  Future<ComputerSessions> computerSessions(String hostId) async =>
      const ComputerSessions([]);

  bool git = true;
  final failing = <String>{};
  final openedPaths = <String>[];

  @override
  Future<Worktree?> createWorktree(
    String hostId,
    String path,
    String name,
  ) async {
    if (!git) return null;
    final slug = name.toLowerCase().replaceAll(' ', '-');
    return Worktree(path: '/wt/$slug$path', branch: 'baya/$slug');
  }

  @override
  Future<OpenedWorkspace> open(
    String hostId,
    String path,
    WorkspaceAgent agent, {
    String? agentSessionId,
    String? title,
    String? space,
    bool headlessAcp = false,
  }) async {
    if (failing.contains(agent.id)) {
      throw const WorkspaceFailure('npx failed');
    }
    opened.add(agent);
    openedPaths.add(path);
    continued.add(agentSessionId);
    spaces.add(space);
    headlessFlags.add(headlessAcp);
    return OpenedWorkspace(
      hostId: hostId,
      hostLabel: host.label,
      path: path,
      sessionId: opened.length == 1 ? 'new' : 'new-${agent.id}',
      name: 'project',
      agent: agent,
    );
  }
}

Future<void> tick() => Future<void>.delayed(Duration.zero);

void main() {
  test('with no workspace chosen, a session opens in its folder\'s', () async {
    final repo = FakeWorkspaces();
    final vm = NewSessionViewModel(repo);
    await tick();

    final state = vm.state as NewSessionReady;
    expect(state.workspacesForHost, isEmpty);
    expect(state.selectedWorkspace, isNull);
    final opened = await vm.open();
    expect(opened?.workspaceKey, isNull);
    expect(repo.spaces, [null]);
    vm.dispose();
  });

  test(
    'future agent ids are selected and opened without a mobile whitelist',
    () async {
      const future = WorkspaceAgent(id: 'future-agent', label: 'New Agent');
      const unavailable = WorkspaceAgent(
        id: 'offline-agent',
        label: 'Unavailable',
        available: false,
      );
      final repo = FakeWorkspaces()
        ..onBrowse = (path) async =>
            directory(path, agents: [future, unavailable]);
      final vm = NewSessionViewModel(repo, launch: defaultLaunch);
      await tick();
      expect((vm.state as NewSessionReady).agent.id, 'future-agent');
      vm.setAgent(
        const WorkspaceAgent(
          id: 'offline-agent',
          label: 'Spoofed availability',
        ),
      );
      expect((vm.state as NewSessionReady).agent.id, 'future-agent');
      final opened = await vm.open();
      expect(opened!.agent.id, 'future-agent');
      expect(repo.opened.single.id, 'future-agent');
      vm.dispose();
    },
  );

  test(
    'catalog refresh keeps the selected id and refreshes its label',
    () async {
      final repo = FakeWorkspaces();
      final vm = NewSessionViewModel(repo, launch: defaultLaunch);
      await tick();
      vm.setAgent(codex);
      repo.onBrowse = (path) async => directory(
        path,
        agents: const [WorkspaceAgent(id: 'codex', label: 'Computer Codex')],
      );
      await vm.browse(path: '/project');
      expect((vm.state as NewSessionReady).agent.label, 'Computer Codex');
      vm.dispose();
    },
  );

  test('switching computers refreshes folders and clears loading', () async {
    final repo = FakeWorkspaces(hosts: const [host, secondHost])
      ..onBrowseHost = (hostId, _) async => directory('/$hostId');
    final vm = NewSessionViewModel(repo, launch: defaultLaunch);
    await tick();
    await tick();
    vm.setWorkspace('computer:workspace:secondary');
    expect(
      (vm.state as NewSessionReady).selectedWorkspace,
      'computer:workspace:secondary',
    );

    await vm.selectHost(secondHost.id);
    final state = vm.state as NewSessionReady;
    expect(state.host.id, secondHost.id);
    expect(state.selectedWorkspace, 'second-computer:workspace:default');
    expect(state.directory!.path, '/${secondHost.id}');
    expect(state.loading, isFalse);
    expect(state.error, isNull);
    expect(repo.requestedHosts.last, secondHost.id);

    await vm.selectHost(host.id);
    expect(
      (vm.state as NewSessionReady).selectedWorkspace,
      'computer:workspace:secondary',
    );
    vm.dispose();
  });

  test(
    'a stalled folder request exits loading with a retryable error',
    () async {
      final repo = FakeWorkspaces();
      final stalled = Completer<WorkspaceDirectory>();
      repo.onBrowse = (_) => stalled.future;
      final vm = NewSessionViewModel(
        repo,
        launch: defaultLaunch,
        browseTimeout: const Duration(milliseconds: 20),
      );
      await tick();
      expect((vm.state as NewSessionReady).loading, isTrue);

      await Future<void>.delayed(const Duration(milliseconds: 35));
      final state = vm.state as NewSessionReady;
      expect(state.loading, isFalse);
      expect(state.error, contains('did not connect in time'));
      vm.dispose();
    },
  );

  test('a failed computer switch can retry the selected device', () async {
    final repo = FakeWorkspaces(hosts: const [host, secondHost])
      ..onBrowseHost = (hostId, _) async {
        if (hostId == secondHost.id) {
          throw const WorkspaceFailure('The computer is offline.');
        }
        return directory('/$hostId');
      };
    final vm = NewSessionViewModel(repo, launch: defaultLaunch);
    await tick();
    await tick();

    await vm.selectHost(secondHost.id);
    var state = vm.state as NewSessionReady;
    expect(state.host.id, secondHost.id);
    expect(state.directory, isNull);
    expect(state.loading, isFalse);
    expect(state.error, 'The computer is offline.');

    repo.onBrowseHost = (hostId, _) async => directory('/$hostId');
    await vm.retryBrowse();
    state = vm.state as NewSessionReady;
    expect(state.host.id, secondHost.id);
    expect(state.directory!.path, '/${secondHost.id}');
    expect(state.loading, isFalse);
    expect(state.error, isNull);
    vm.dispose();
  });

  test(
    'loads folders, selects Codex and opens the chosen computer directory',
    () async {
      final repo = FakeWorkspaces();
      final vm = NewSessionViewModel(repo, launch: defaultLaunch);
      await tick();
      expect((vm.state as NewSessionReady).directory!.path, '/home');
      await vm.browse(path: '/project');
      vm.setAgent(codex);
      final result = await vm.open();
      expect(result!.path, '/project');
      expect(result.workspaceKey, 'computer:workspace:default');
      expect(repo.opened, [codex]);
      vm.dispose();
    },
  );

  test('late folder response cannot overwrite a newer navigation', () async {
    final repo = FakeWorkspaces();
    final vm = NewSessionViewModel(repo, launch: defaultLaunch);
    await tick();
    final old = Completer<WorkspaceDirectory>();
    repo.onBrowse = (path) =>
        path == '/old' ? old.future : Future.value(directory(path));
    final pending = vm.browse(path: '/old');
    await vm.browse(path: '/new');
    old.complete(directory('/old'));
    await pending;
    expect((vm.state as NewSessionReady).directory!.path, '/new');
    vm.dispose();
  });

  test('cancel invalidates a pending folder response', () async {
    final repo = FakeWorkspaces();
    final vm = NewSessionViewModel(repo, launch: defaultLaunch);
    await tick();
    final response = Completer<WorkspaceDirectory>();
    repo.onBrowse = (_) => response.future;
    final browse = vm.browse(path: '/pending');
    await vm.cancel();
    await vm.cancel();
    response.complete(directory('/pending'));
    await browse;
    expect((vm.state as NewSessionReady).directory!.path, '/home');
    vm.dispose();
  });

  test('shows startup error and allows retry', () async {
    final repo = FakeWorkspaces();
    final vm = NewSessionViewModel(repo, launch: defaultLaunch);
    await tick();
    repo.onBrowse = (_) async => throw const WorkspaceFailure('offline');
    await vm.browse(path: '/new');
    expect((vm.state as NewSessionReady).error, 'offline');
    expect((vm.state as NewSessionReady).loading, false);
    vm.dispose();
  });

  test('an earlier agent conversation is listed and continued', () async {
    final repo = FakeWorkspaces();
    final vm = NewSessionViewModel(
      repo,
      launch: const NewSessionLaunch(
        workspaces: [
          WorkspaceGroup(
            workspaceKey: 'computer:workspace:web',
            deviceId: 'computer',
            label: 'Web',
            subtitle: '',
          ),
        ],
        selectedWorkspace: 'computer:workspace:web',
      ),
    );
    addTearDown(vm.dispose);
    await tick();
    await tick();
    final earlier = await vm.earlierSessions();
    expect(earlier.single.title, 'Earlier work');
    final opened = await vm.open(agentSessionId: earlier.single.sessionId);
    expect(opened, isNotNull);
    expect(repo.continued, ['old-1']);
    // The computer files it in the workspace's own space.
    expect(repo.spaces, ['Web']);
  });

  group('parallel runs', () {
    Future<NewSessionViewModel> ready(FakeWorkspaces repo) async {
      repo.onBrowse = (path) async =>
          directory(path, agents: const [claude, codex, pi]);
      final vm = NewSessionViewModel(repo, launch: defaultLaunch);
      await tick();
      return vm;
    }

    test('the chosen agent is never also an extra one', () async {
      final vm = await ready(FakeWorkspaces());
      vm.toggleAlsoAgent(claude);
      expect((vm.state as NewSessionReady).alsoAgents, isEmpty);
      vm.toggleAlsoAgent(codex);
      vm.toggleAlsoAgent(pi);
      expect((vm.state as NewSessionReady).runAgents, [claude, codex, pi]);
      vm.setAgent(codex);
      expect((vm.state as NewSessionReady).runAgents, [codex, pi]);
      vm.toggleAlsoAgent(pi);
      expect((vm.state as NewSessionReady).alsoAgents, isEmpty);
      vm.dispose();
    });

    test('each agent starts in its own worktree', () async {
      final repo = FakeWorkspaces();
      final vm = await ready(repo);
      vm.toggleAlsoAgent(codex);
      final run = await vm.openRun(now: DateTime(2026, 11, 4));
      expect(run, isNotNull);
      expect(run!.folder, '/home');
      expect(run.workspaceKey, 'computer:workspace:default');
      expect(run.members.map((m) => m.agentId), ['claude', 'codex']);
      expect(run.members.map((m) => m.branch), [
        'baya/claude-code',
        'baya/codex',
      ]);
      expect(repo.openedPaths, ['/wt/claude-code/home', '/wt/codex/home']);
      expect(run.usesWorktrees, isTrue);
      vm.dispose();
    });

    test('outside git, or when asked, the agents share the folder', () async {
      final repo = FakeWorkspaces()..git = false;
      final vm = await ready(repo);
      vm.toggleAlsoAgent(codex);
      final run = await vm.openRun();
      expect(run!.members.map((m) => m.path), ['/home', '/home']);
      expect(run.usesWorktrees, isFalse);

      final repo2 = FakeWorkspaces();
      final vm2 = await ready(repo2);
      vm2.toggleAlsoAgent(codex);
      vm2.setSeparateWorktrees(false);
      final run2 = await vm2.openRun();
      expect(repo2.openedPaths, ['/home', '/home']);
      expect(run2!.usesWorktrees, isFalse);
      vm.dispose();
      vm2.dispose();
    });

    test('agents that fail are left out; none starting is an error', () async {
      final repo = FakeWorkspaces()..failing.add('codex');
      final vm = await ready(repo);
      vm.toggleAlsoAgent(codex);
      vm.toggleAlsoAgent(pi);
      final run = await vm.openRun();
      expect(run!.members.map((m) => m.agentId), ['claude', 'pi']);
      expect(run.failures.single, contains('Codex'));

      final none = FakeWorkspaces()..failing.addAll(['claude', 'codex']);
      final vm2 = await ready(none);
      vm2.toggleAlsoAgent(codex);
      expect(await vm2.openRun(), isNull);
      final state = vm2.state as NewSessionReady;
      expect(state.opening, isFalse);
      expect(state.error, contains('npx failed'));
      vm.dispose();
      vm2.dispose();
    });
  });
}
