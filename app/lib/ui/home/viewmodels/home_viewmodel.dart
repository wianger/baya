import 'dart:async';

import 'package:app/data/hosts/host_connection.dart';
import 'package:app/data/hosts/hosts.dart';
import 'package:app/data/preferences/preferences.dart';
import 'package:app/data/transport/epk_encoding.dart';
import 'package:app/domain/value_objects/workspace.dart';
import 'package:app/domain/workspaces/workspace_repository.dart';
import 'package:app/l10n/l10n.dart';
import 'package:app/pairing/storage.dart';
import 'package:app/ui/core/viewmodel/viewmodel.dart';
import 'package:app/ui/home/states/home_state.dart';

/// Home: every paired computer and its sessions, live from [Hosts], plus the
/// phone-side organisation (workspaces, local names) kept in [Preferences].
class HomeViewModel extends ViewModel<HomeState> {
  final Hosts _hosts;
  final PairingStorage _storage;
  final Preferences _prefs;
  bool _disposed = false;

  HomeViewModel(this._hosts, this._storage, this._prefs)
    : super(const HomeLoading()) {
    _hosts.addListener(_load);
    _prefs.addListener(_onPreferencesChanged);
    _load();
  }

  void _onPreferencesChanged() {
    if (!_disposed) notifyListeners();
  }

  List<HomeItem> get allItems => state is HomeList
      ? (state as HomeList).items(normalizeEpk: toStandardB64)
      : const [];

  Map<String, PeerRecord> get devices {
    final current = state;
    if (current is! HomeList) return const {};
    final peers = [...current.peers]
      ..sort((a, b) => a.label.toLowerCase().compareTo(b.label.toLowerCase()));
    return {for (final peer in peers) toStandardB64(peer.remoteEpk): peer};
  }

  String? get selectedDevice {
    final choices = devices;
    final remembered = _prefs.selectedDeviceEpk;
    if (choices.containsKey(remembered)) return remembered;
    return choices.keys.firstOrNull;
  }

  /// The selected computer, connected now.
  HostConnection? get selectedHost {
    final host = _hosts.byKey(selectedDevice);
    return (host?.isOnline ?? false) ? host : null;
  }

  /// The selected computer's screen can be controlled from here.
  bool get canControlScreen => selectedHost?.intro?.screen ?? false;

  String workspaceKeyFor(HomeItem item) =>
      _prefs.workspaceOf(item.peer.remoteEpk, item.session);

  String? workspaceLabel(String? key) {
    if (key == null) return null;
    return _prefs.workspaceName(key) ??
        folderWorkspaceLabel(key) ??
        workspaceId(key);
  }

  Future<String> createWorkspace({
    required String name,
    required String deviceEpk,
  }) async {
    if (name.trim().isEmpty) {
      throw ArgumentError('A workspace needs a name.');
    }
    final device = toStandardB64(deviceEpk);
    final key = workspaceKey(device, newLogicalWorkspaceId());
    await _prefs.setWorkspaceName(key, name);
    await _prefs.setSelectedWorkspace(key);
    return key;
  }

  bool isCustomWorkspace(String key) => _prefs.isCustomWorkspace(key);

  /// Any workspace closes, as any space in herdr does.
  bool canDeleteWorkspace(String key) => true;

  /// Closing a workspace closes its sessions on the computer, as closing a
  /// space in herdr closes its terminals; then the workspace goes.
  Future<void> deleteWorkspace(String key) async {
    // The sidebar moves to another workspace at once, not after its
    // sessions are gone one by one.
    if (selectedWorkspace == key) {
      final next = workspaces.keys.where((k) => k != key).firstOrNull;
      if (next != null) await _prefs.setSelectedWorkspace(next);
    }
    final items = _itemsInWorkspace(key);
    await Future.wait(items.map(deleteSession));
    if (_prefs.isCustomWorkspace(key)) await _prefs.deleteWorkspace(key);
  }

  /// Rename a phone-side workspace. The key is stable, so sessions assigned to
  /// it keep their grouping.
  Future<void> renameWorkspace(String key, String name) {
    if (name.trim().isEmpty) return Future.value();
    return _prefs.setWorkspaceName(key, name);
  }

  Future<void> assignSessionIdToWorkspace(
    String deviceEpk,
    String sessionId,
    String workspaceKey,
  ) => _prefs.setSessionWorkspace(deviceEpk, sessionId, workspaceKey);

  /// Name shown in lists and the chat header: the computer's, so every
  /// phone and terminal shows the same.
  String displayNameOf(HomeItem item) => item.displayName;

  /// Names the session on its computer, for every device; nothing renames
  /// it after that.
  Future<void> renameSession(HomeItem item, String name) async {
    final host = _hosts.byKey(item.peer.remoteEpk);
    if (host == null) throw StateError('offline');
    await host.call('_baya/rename', {
      'sessionId': item.sessionId,
      'title': name,
    });
  }

  /// Rename the paired computer from the sidebar device card.
  Future<void> renameDevice(String epk, String name) async {
    final trimmed = name.trim();
    if (trimmed.isEmpty) return;
    final peers = switch (state) {
      HomeList(:final peers) => peers,
      _ => const <PeerRecord>[],
    };
    PeerRecord? target;
    for (final peer in peers) {
      if (toStandardB64(peer.remoteEpk) == toStandardB64(epk)) {
        target = peer;
        break;
      }
    }
    if (target == null) return;
    await _storage.savePeer(target.copyWith(nickname: trimmed));
  }

  /// Forget a paired computer on this phone.
  Future<void> deleteDevice(String epk) async {
    final key = toStandardB64(epk);
    final target = devices[key];
    if (target == null) return;
    if (_prefs.selectedDeviceEpk == key) await _prefs.setSelectedDevice(null);
    await _storage.deleteSessions(target.remoteEpk);
    await _storage.deletePeer(target.remoteEpk);
    if ((await _storage.listPeers()).isEmpty) {
      await _prefs.setOnboardingCompleted(false);
    }
  }

  /// Workspace id → the secondary line shown in the workspace picker.
  Map<String, String> workspacesForDevice(String deviceEpk) {
    final device = toStandardB64(deviceEpk);
    final result = <String, String>{};
    // A phone-created empty workspace stays while it is the one shown.
    final shown = _prefs.workspaceForDevice(device);
    if (shown != null && _prefs.isCustomWorkspace(shown)) result[shown] = '';
    for (final item in allItems.where(
      (item) => toStandardB64(item.peer.remoteEpk) == device,
    )) {
      final key = workspaceKeyFor(item);
      result.putIfAbsent(key, () => item.session.cwd);
    }
    final desktop = switch (state) {
      HomeList(:final workspacesByPeer) => workspacesByPeer[device],
      _ => null,
    };
    for (final name in desktop ?? const <String>[]) {
      result.putIfAbsent(_prefs.workspaceForName(device, name), () => '');
    }
    for (final key in result.keys.toList()) {
      final items = _itemsInWorkspace(key);
      final folders = items.map((item) => item.session.cwd).toSet();
      result[key] = items.isEmpty
          ? appL10n.noSessionsYet
          : '${appL10n.sessionCount(items.length)}'
                '${folders.length > 1 ? appL10n.folderCountSuffix(folders.length) : ''}';
    }
    return result;
  }

  Map<String, String> get workspaces {
    final device = selectedDevice;
    return device == null
        ? const <String, String>{}
        : workspacesForDevice(device);
  }

  /// Workspace choices for every paired computer. New Session shows only the
  /// entries matching its currently selected computer.
  List<WorkspaceGroup> get workspaceGroups {
    final result = <WorkspaceGroup>[];
    for (final device in devices.keys) {
      for (final entry in workspacesForDevice(device).entries) {
        result.add(
          WorkspaceGroup(
            workspaceKey: entry.key,
            deviceId: device,
            label: workspaceLabel(entry.key) ?? entry.key,
            subtitle: entry.value,
          ),
        );
      }
    }
    return result;
  }

  String? get selectedWorkspace {
    final choices = workspaces;
    final device = selectedDevice;
    final remembered = device == null
        ? null
        : _prefs.workspaceForDevice(device);
    if (choices.containsKey(remembered)) return remembered;
    return choices.keys.firstOrNull;
  }

  List<HomeItem> _itemsInWorkspace(String workspaceKey) {
    final separator = workspaceKey.indexOf(':');
    if (separator < 1) return const [];
    final epk = workspaceKey.substring(0, separator);
    return allItems
        .where(
          (item) =>
              toStandardB64(item.peer.remoteEpk) == epk &&
              workspaceKeyFor(item) == workspaceKey,
        )
        .toList();
  }

  List<HomeItem> get workspaceItems {
    final selected = selectedWorkspace;
    if (selected == null) return const [];
    return _itemsInWorkspace(selected);
  }

  Future<void> selectDevice(String epk) async {
    final key = toStandardB64(epk);
    if (devices.containsKey(key)) await _prefs.setSelectedDevice(key);
  }

  Future<void> selectWorkspace(String key) async {
    if (workspaces.containsKey(key)) await _prefs.setSelectedWorkspace(key);
  }

  /// Deletes the session and its history on the computer.
  Future<void> deleteSession(HomeItem item) async {
    final host = _hosts.byKey(item.peer.remoteEpk);
    if (host == null) return;
    await host.call('session/delete', {'sessionId': item.sessionId});
  }

  /// Every computer's sessions that want a look: waiting for an answer,
  /// working, or finished and not yet seen (in that order).
  List<HomeItem> activeItems(Preferences? prefs) {
    int rank(HomeItem item) => item.session.waitingForAnswer
        ? 0
        : isRoomWorking(item.peer.remoteEpk, item.sessionId)
        ? 1
        : prefs?.isUnread(item.peer.remoteEpk, item.session) ?? false
        ? 2
        : 3;
    return [
      for (final item in allItems)
        if (rank(item) < 3) item,
    ]..sort((a, b) => rank(a).compareTo(rank(b)));
  }

  /// The selected computer's workspaces with a session at work or waiting
  /// for an answer.
  Set<String> get workingWorkspaces => {
    for (final item in allItems)
      if (toStandardB64(item.peer.remoteEpk) == selectedDevice &&
          (isRoomWorking(item.peer.remoteEpk, item.sessionId) ||
              item.session.waitingForAnswer))
        workspaceKeyFor(item),
  };

  /// `true` when the session's agent is mid-turn: the blue dot.
  bool isRoomWorking(String epk, String sessionId) =>
      _hosts.find(epk, sessionId)?.session.working ?? false;

  void _load() {
    if (_disposed) return;
    if (!_hosts.loaded) return;
    final hosts = _hosts.all;
    if (hosts.isEmpty) {
      emit(const HomeNoPeer());
      return;
    }
    emit(
      HomeList(
        peers: [for (final host in hosts) host.host],
        onlineByEpk: {
          for (final host in hosts) toStandardB64(host.key): host.isOnline,
        },
        sessionsByPeer: {
          for (final host in hosts) toStandardB64(host.key): host.sessions,
        },
        workspacesByPeer: {
          for (final host in hosts) toStandardB64(host.key): host.workspaces,
        },
      ),
    );
  }

  /// Remember the workspace of the session the user opened.
  Future<void> openSession(String epk, String sessionId) async {
    final session = _hosts.find(epk, sessionId)?.session;
    if (session == null) return;
    await _prefs.setSelectedWorkspace(_prefs.workspaceOf(epk, session));
  }

  /// `true` when the session's computer is connected.
  bool isRoomLive(String epk, String sessionId) =>
      _hosts.byKey(epk)?.isOnline ?? false;

  @override
  void dispose() {
    _disposed = true;
    _hosts.removeListener(_load);
    _prefs.removeListener(_onPreferencesChanged);
    super.dispose();
  }
}
