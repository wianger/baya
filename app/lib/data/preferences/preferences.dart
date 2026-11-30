import 'dart:async';
import 'dart:convert';

import 'package:app/acp/acp.dart' show SessionSummary, folderName;
import 'package:app/data/storage/local_store.dart';
import 'package:app/data/transport/epk_encoding.dart';
import 'package:app/domain/runs/parallel_run.dart';
import 'package:app/domain/value_objects/font_scale.dart';
import 'package:app/domain/value_objects/workspace.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart' show ThemeMode;
import 'package:flutter_secure_storage/flutter_secure_storage.dart';

/// App-wide UI preferences (persisted across launches).
///
/// Extends [ChangeNotifier] so widgets can `context.watch<Preferences>()`
/// and rebuild on toggle. In production, backed by a plain atomic JSON file
/// ([JsonFileKeyValueStore]) rather than Android Keystore. Call [load] once
/// during bootstrap before the first frame to hydrate the in-memory cache.
class Preferences extends ChangeNotifier {
  final KeyValueStore _store;
  bool _hideToolCalls = false;
  bool _notifyAgents = true;

  /// Per session (`host:session`), the last activity seen on this phone,
  /// in the computer's clock; sessions without one compare to [_seenSince].
  Map<String, int> _seen = {};

  /// Sessions kept at the top of the list, oldest pin first.
  int _seenSince = 0;

  /// Short messages sent, by text: how often, and when last.
  Map<String, String> _sessionWorkspaces = {};
  Map<String, String> _workspaceNames = {};
  String? _selectedWorkspace;
  String? _selectedDeviceEpk;
  Map<String, String> _workspacesByDevice = {};
  Future<void> _navigationWrites = Future.value();
  String? _tailnetDomain;
  bool _onboardingCompleted = false;
  ThemeMode _themeMode = ThemeMode.system;
  AppFontScale _fontScale = AppFontScale.standard;

  Preferences([FlutterSecureStorage? store])
    : _store = SecureKeyValueStore(store ?? const FlutterSecureStorage());

  Preferences.withStore(this._store);

  static const _kSessionWorkspacesKey = 'prefs.session_workspaces';
  static const _kWorkspaceNamesKey = 'prefs.workspace_names';
  static const _kNavigationKey = 'prefs.workspace_navigation';

  static const _kHideToolCallsKey = 'prefs.hide_tool_calls';
  static const _kNotifyAgentsKey = 'prefs.notify_agents';
  static const _kSeenKey = 'prefs.seen_sessions';
  static const _seenKept = 400;
  static const _kTailnetDomainKey = 'prefs.tailnet_domain';
  static const _kOnboardingCompletedKey = 'prefs.onboarding_completed';
  static const _kThemeModeKey = 'prefs.theme_mode';
  static const _kFontScaleKey = 'prefs.font_scale';
  static const _kTerminalFontKey = 'prefs.terminal_font_size';
  static const _kTerminalKeyBarOrderKey = 'prefs.terminal_keybar_order';
  static const _kLanguageKey = 'prefs.language';
  static const _kRunsKey = 'prefs.parallel_runs';

  /// Default ordered keys shown on Page 1 of the Herdr-style floating key bar.
  static const List<String> defaultTerminalKeyBarOrder = [
    'esc',
    'ctrl',
    'alt',
    'tab',
    'shift_tab',
    'dpad',
  ];

  /// Full catalog of customizable key IDs users can arrange onto Page 1.
  static const List<String> allTerminalKeyBarIds = [
    'esc',
    'ctrl',
    'alt',
    'tab',
    'shift_tab',
    'dpad',
    'ctrl_c',
    'ctrl_d',
    'zoom_out',
    'zoom_in',
    'slash',
    'dash',
    'pipe',
    'tilde',
  ];

  /// True → chat hides `ToolEvent` rows (only user/assistant text remain).
  bool get hideToolCalls => _hideToolCalls;

  /// Agents at work show in the status bar, and finishing or asking for an
  /// answer while the app is away posts a notification. On by default.
  bool get notifyAgents => _notifyAgents;

  /// The owner's Tailscale domain (e.g. `tail1234.ts.net`), learned from the
  /// last pairing; completes the short computer names typed when pairing.
  String? get tailnetDomain => _tailnetDomain;

  /// `true` after the user completed the 3-step onboarding flow at least
  /// once. Drives `/boot` redirect: false → `/onboarding`, true → `/home`.
  bool get onboardingCompleted => _onboardingCompleted;

  /// Preferred app theme. `ThemeMode.system` (default) follows the OS
  /// light/dark setting; `light` / `dark` pin it. Consumed by `MaterialApp`
  /// in `main.dart` and set from the Settings "Display" section.
  ThemeMode get themeMode => _themeMode;

  /// App language code (`en`, `zh`); null follows the device.
  String? get language => _language;
  String? _language;

  /// Preferred text size. Applied as a `TextScaler` above the
  /// router in `main.dart`, so it scales the whole UI — including the per-widget
  /// `copyWith(fontSize: …)` overrides that a typography-only change would miss.
  AppFontScale get fontScale => _fontScale;

  /// The terminal's text size, as the last pinch left it.
  double get terminalFontSize => _terminalFontSize;
  double _terminalFontSize = 13;

  /// Ordered key IDs rendered on Page 1 of the terminal floating key bar.
  List<String> get terminalKeyBarOrder =>
      List.unmodifiable(_terminalKeyBarOrder);
  List<String> _terminalKeyBarOrder = List<String>.of(
    defaultTerminalKeyBarOrder,
  );

  /// Hydrate from secure storage. Safe to call multiple times.
  Future<void> load() async {
    var changed = false;

    final raw = await _store.read(_kHideToolCallsKey);
    final next = raw == 'true';
    if (next != _hideToolCalls) {
      _hideToolCalls = next;
      changed = true;
    }

    try {
      final seen = jsonDecode(await _store.read(_kSeenKey) ?? 'null');
      if (seen case {
        'since': final int since,
        'seen': final Map<String, dynamic> map,
      }) {
        _seenSince = since;
        _seen = {
          for (final MapEntry(:key, :value) in map.entries)
            if (value is int) key: value,
        };
      }
    } on FormatException {
      /* Start over: nothing is unread. */
    }
    if (_seenSince == 0) {
      // From now on: what happened before this phone kept track isn't new.
      _seenSince = DateTime.now().millisecondsSinceEpoch;
      _saveSeen();
    }

    final notify = await _store.read(_kNotifyAgentsKey) != 'false';
    if (notify != _notifyAgents) {
      _notifyAgents = notify;
      changed = true;
    }

    final tailnet = await _store.read(_kTailnetDomainKey);
    if (tailnet != _tailnetDomain) {
      _tailnetDomain = tailnet;
      changed = true;
    }

    final onboarded = await _store.read(_kOnboardingCompletedKey);
    final onboardedBool = onboarded == 'true';
    if (onboardedBool != _onboardingCompleted) {
      _onboardingCompleted = onboardedBool;
      changed = true;
    }

    final theme = await _store.read(_kThemeModeKey);
    final themeMode = _themeModeFromString(theme);
    if (themeMode != _themeMode) {
      _themeMode = themeMode;
      changed = true;
    }

    final language = await _store.read(_kLanguageKey);
    if (language != _language) {
      _language = language;
      changed = true;
    }

    final terminalFont = double.tryParse(
      await _store.read(_kTerminalFontKey) ?? '',
    );
    if (terminalFont != null && terminalFont >= 6 && terminalFont <= 28) {
      _terminalFontSize = terminalFont;
    }

    final keyBarRaw = await _store.read(_kTerminalKeyBarOrderKey);
    if (keyBarRaw != null) {
      try {
        final decoded = jsonDecode(keyBarRaw);
        if (decoded is List) {
          final parsed = _normalizeKeyBarOrder([
            for (final item in decoded)
              if (item is String) item,
          ]);
          if (!listEquals(parsed, _terminalKeyBarOrder)) {
            _terminalKeyBarOrder = parsed;
            changed = true;
          }
        }
      } on FormatException {
        // Keep default order.
      }
    }

    final scale = AppFontScale.fromName(await _store.read(_kFontScaleKey));
    if (scale != _fontScale) {
      _fontScale = scale;
      changed = true;
    }

    String? device;
    final remembered = <String, String>{};
    final navigationRaw = await _store.read(_kNavigationKey);
    try {
      final navigation = navigationRaw == null
          ? null
          : jsonDecode(navigationRaw);
      if (navigation is Map) {
        device = navigation['device'] is String
            ? toStandardB64(navigation['device'] as String)
            : null;
        remembered.clear();
        final entries = navigation['workspaces'];
        if (entries is Map) {
          for (final entry in entries.entries) {
            if (entry.key is! String || entry.value is! String) continue;
            final epk = toStandardB64(entry.key as String);
            final key = entry.value as String;
            if (isWorkspaceKeyForDevice(key, epk)) remembered[epk] = key;
          }
        }
      }
    } on FormatException {
      // A damaged navigation preference: nothing remembered.
    }
    if (device != _selectedDeviceEpk ||
        !mapEquals(remembered, _workspacesByDevice)) {
      _selectedDeviceEpk = device;
      _workspacesByDevice = remembered;
      changed = true;
    }
    _selectedWorkspace = remembered[device];
    final sessionWorkspacesRaw = await _store.read(_kSessionWorkspacesKey);
    final Map<String, String> sessionWorkspaces = {};
    try {
      final decoded = sessionWorkspacesRaw == null
          ? null
          : jsonDecode(sessionWorkspacesRaw);
      if (decoded is Map) {
        for (final entry in decoded.entries) {
          if (entry.key is String &&
              entry.value is String &&
              (entry.value as String).trim().isNotEmpty) {
            final conversationDevice = toStandardB64(
              (entry.key as String).split(':').first,
            );
            final workspace = (entry.value as String).trim();
            if (isWorkspaceKeyForDevice(workspace, conversationDevice)) {
              sessionWorkspaces[entry.key as String] = workspace;
            }
          }
        }
      }
    } on FormatException {
      /* Invalid preference: sessions are in their folders' workspaces. */
    }
    if (!mapEquals(sessionWorkspaces, _sessionWorkspaces)) {
      _sessionWorkspaces = sessionWorkspaces;
      changed = true;
    }
    final workspaceNamesRaw = await _store.read(_kWorkspaceNamesKey);
    final Map<String, String> workspaceNames = {};
    try {
      final decoded = workspaceNamesRaw == null
          ? null
          : jsonDecode(workspaceNamesRaw);
      if (decoded is Map) {
        for (final entry in decoded.entries) {
          if (entry.key is String &&
              entry.value is String &&
              (entry.value as String).trim().isNotEmpty &&
              isWorkspaceKey(entry.key as String)) {
            workspaceNames[entry.key as String] = (entry.value as String)
                .trim();
          }
        }
      }
    } on FormatException {
      /* Invalid preference. */
    }
    if (!mapEquals(workspaceNames, _workspaceNames)) {
      _workspaceNames = workspaceNames;
      changed = true;
    }
    final runsRaw = await _store.read(_kRunsKey);
    try {
      final decoded = runsRaw == null ? null : jsonDecode(runsRaw);
      if (decoded is List) {
        _runs = [
          for (final run in decoded)
            if (run is Map) ParallelRun.fromJson(run.cast<String, dynamic>()),
        ];
        changed = true;
      }
    } on Object {
      /* Invalid preference. */
    }
    if (changed) notifyListeners();
  }

  /// Parallel runs started from this phone, newest first.
  List<ParallelRun> get runs => List.unmodifiable(_runs);
  List<ParallelRun> _runs = const [];
  static const _runsKept = 20;

  ParallelRun? run(String id) => _runs.where((run) => run.id == id).firstOrNull;

  Future<void> addRun(ParallelRun run) =>
      _writeRuns([run, ..._runs.where((r) => r.id != run.id)]);

  Future<void> removeRun(String id) =>
      _writeRuns(_runs.where((run) => run.id != id).toList());

  Future<void> _writeRuns(List<ParallelRun> runs) async {
    final kept = runs.take(_runsKept).toList(growable: false);
    await _store.write(
      _kRunsKey,
      jsonEncode([for (final run in kept) run.toJson()]),
    );
    _runs = kept;
    notifyListeners();
  }

  static String _conversationKey(String epk, String sessionId) =>
      '${toStandardB64(epk)}:$sessionId';

  String? get selectedWorkspace => _selectedWorkspace;
  String? get selectedDeviceEpk => _selectedDeviceEpk;
  String? workspaceForDevice(String epk) {
    final device = toStandardB64(epk);
    final workspace = _workspacesByDevice[device];
    return workspace != null && isWorkspaceKeyForDevice(workspace, device)
        ? workspace
        : null;
  }

  /// Display name for a logical workspace the user named or renamed.
  String? workspaceName(String key) =>
      isWorkspaceKey(key) ? _workspaceNames[key] : null;

  bool isCustomWorkspace(String key) =>
      isWorkspaceKey(key) && _workspaceNames.containsKey(key);

  Iterable<String> customWorkspaceKeysForDevice(String epk) {
    final device = toStandardB64(epk);
    return _workspaceNames.keys.where(
      (key) => isWorkspaceKeyForDevice(key, device),
    );
  }

  /// The workspace [session] is in: the one it was filed in, else its
  /// folder's (a workspace someone named so, or the folder's own).
  String workspaceOf(String epk, SessionSummary session) {
    final device = toStandardB64(epk);
    // In herdr, its space on the computer is where it is, as herdr shows.
    final pane = session.paneWorkspace;
    final filed = pane == null
        ? workspaceForSession(device, session.sessionId)
        : null;
    if (filed != null) return filed;
    final label = pane ?? folderName(session.cwd);
    for (final key in customWorkspaceKeysForDevice(device)) {
      if (_workspaceNames[key] == label) return key;
    }
    return folderWorkspaceKey(device, label);
  }

  String? workspaceForSession(String epk, String sessionId) {
    final device = toStandardB64(epk);
    final workspace = _sessionWorkspaces[_conversationKey(device, sessionId)];
    return workspace != null && isWorkspaceKeyForDevice(workspace, device)
        ? workspace
        : null;
  }

  Future<void> setSessionWorkspace(
    String epk,
    String sessionId,
    String? workspaceKey,
  ) async {
    final key = _conversationKey(epk, sessionId);
    final next = workspaceKey?.trim();
    final device = toStandardB64(epk);
    if (next != null &&
        next.isNotEmpty &&
        !isWorkspaceKeyForDevice(next, device)) {
      throw ArgumentError.value(
        workspaceKey,
        'workspaceKey',
        'Workspace must use a logical key for the same device',
      );
    }
    final before = _sessionWorkspaces[key];
    if ((next == null || next.isEmpty) && before == null) return;
    if (next == before) return;
    if (next == null || next.isEmpty) {
      _sessionWorkspaces.remove(key);
    } else {
      _sessionWorkspaces[key] = next;
    }
    try {
      await _store.write(
        _kSessionWorkspacesKey,
        jsonEncode(_sessionWorkspaces),
      );
    } catch (_) {
      if (before == null) {
        _sessionWorkspaces.remove(key);
      } else {
        _sessionWorkspaces[key] = before;
      }
      rethrow;
    }
    notifyListeners();
  }

  Future<void> setWorkspaceName(String key, String name) async {
    if (!isWorkspaceKey(key)) {
      throw ArgumentError.value(key, 'key', 'Invalid logical workspace key');
    }
    final trimmed = name.trim();
    if (trimmed.isEmpty) return;
    final before = _workspaceNames[key];
    if (before == trimmed) return;
    _workspaceNames[key] = trimmed;
    try {
      await _store.write(_kWorkspaceNamesKey, jsonEncode(_workspaceNames));
    } catch (_) {
      if (before == null) {
        _workspaceNames.remove(key);
      } else {
        _workspaceNames[key] = before;
      }
      rethrow;
    }
    notifyListeners();
  }

  /// A folder's own workspace comes back while it has sessions: only
  /// workspaces someone made or named go.
  bool canDeleteWorkspace(String key) => isCustomWorkspace(key);

  /// Delete a logical workspace without deleting its sessions or computer
  /// history. Its sessions go back to their folders' workspaces.
  Future<void> deleteWorkspace(String key) async {
    if (!canDeleteWorkspace(key)) {
      throw ArgumentError.value(key, 'key', 'Not a workspace anyone made');
    }
    final device = workspaceDevice(key);
    final beforeNames = Map<String, String>.of(_workspaceNames);
    final beforeSessionWorkspaces = Map<String, String>.of(_sessionWorkspaces);
    final beforeByDevice = Map<String, String>.of(_workspacesByDevice);
    final beforeSelectedDevice = _selectedDeviceEpk;
    final beforeSelectedWorkspace = _selectedWorkspace;

    _workspaceNames.remove(key);
    _sessionWorkspaces.removeWhere((_, workspace) => workspace == key);
    final remembered = Map<String, String>.of(_workspacesByDevice);
    if (device != null) {
      remembered.removeWhere(
        (selectedDevice, workspace) =>
            selectedDevice == device && workspace == key,
      );
    }
    _workspacesByDevice = remembered;
    if (_selectedDeviceEpk == device) {
      _selectedWorkspace = remembered[device];
    }

    try {
      await _store.write(_kWorkspaceNamesKey, jsonEncode(_workspaceNames));
      await _store.write(
        _kSessionWorkspacesKey,
        jsonEncode(_sessionWorkspaces),
      );
      if (remembered.length != beforeByDevice.length ||
          !mapEquals(remembered, beforeByDevice)) {
        await _store.write(
          _kNavigationKey,
          jsonEncode({'device': _selectedDeviceEpk, 'workspaces': remembered}),
        );
      }
    } catch (_) {
      _workspaceNames
        ..clear()
        ..addAll(beforeNames);
      _sessionWorkspaces
        ..clear()
        ..addAll(beforeSessionWorkspaces);
      _workspacesByDevice
        ..clear()
        ..addAll(beforeByDevice);
      _selectedDeviceEpk = beforeSelectedDevice;
      _selectedWorkspace = beforeSelectedWorkspace;
      rethrow;
    }
    notifyListeners();
  }

  Future<void> setSelectedDevice(String? epk) =>
      _updateNavigation(epk == null ? null : toStandardB64(epk));

  Future<void> setSelectedWorkspace(String value) {
    final device = workspaceDevice(value);
    if (device == null) {
      throw ArgumentError.value(value, 'value', 'Invalid workspace');
    }
    final epk = toStandardB64(device);
    final normalized = workspaceKey(epk, workspaceId(value)!);
    return _updateNavigation(epk, workspace: normalized);
  }

  Future<void> _updateNavigation(String? epk, {String? workspace}) {
    final pending = _navigationWrites.then((_) async {
      final remembered = Map<String, String>.of(_workspacesByDevice);
      if (epk != null &&
          workspace != null &&
          isWorkspaceKeyForDevice(workspace, epk)) {
        remembered[epk] = workspace;
      }
      if (_selectedDeviceEpk == epk &&
          mapEquals(remembered, _workspacesByDevice)) {
        return;
      }
      // One write commits device and per-device workspaces together. Publish
      // only after persistence succeeds, and serialize rapid selector changes.
      await _store.write(
        _kNavigationKey,
        jsonEncode({'device': epk, 'workspaces': remembered}),
      );
      _selectedDeviceEpk = epk;
      _workspacesByDevice = remembered;
      _selectedWorkspace = epk == null ? null : remembered[epk];
      notifyListeners();
    });
    _navigationWrites = pending.catchError((Object _) {});
    return pending;
  }

  Future<void> setHideToolCalls(bool value) async {
    if (_hideToolCalls == value) return;
    _hideToolCalls = value;
    await _store.write(_kHideToolCallsKey, value.toString());
    notifyListeners();
  }

  static String _seenKey(String hostEpk, String sessionId) =>
      '${toStandardB64(hostEpk)}:$sessionId';

  /// The agent did something in [session] since it was last open here.
  bool isUnread(String hostEpk, SessionSummary session) {
    final at = session.updatedAt?.millisecondsSinceEpoch;
    if (session.working || at == null) return false;
    return at > (_seen[_seenKey(hostEpk, session.sessionId)] ?? _seenSince);
  }

  /// [session] is on screen: all it has done so far is seen.
  void markSeen(String hostEpk, SessionSummary session) {
    final at = session.updatedAt?.millisecondsSinceEpoch;
    final key = _seenKey(hostEpk, session.sessionId);
    if (at == null || (_seen[key] ?? 0) >= at) return;
    _seen
      ..remove(key)
      ..[key] = at;
    while (_seen.length > _seenKept) {
      _seen.remove(_seen.keys.first);
    }
    notifyListeners();
    _saveSeen();
  }

  void _saveSeen() => unawaited(
    _store
        .write(_kSeenKey, jsonEncode({'since': _seenSince, 'seen': _seen}))
        .catchError((Object _) {}),
  );

  Future<void> setNotifyAgents(bool value) async {
    if (_notifyAgents == value) return;
    _notifyAgents = value;
    await _store.write(_kNotifyAgentsKey, value.toString());
    notifyListeners();
  }

  Future<void> setTailnetDomain(String value) async {
    if (value == _tailnetDomain) return;
    _tailnetDomain = value;
    await _store.write(_kTailnetDomainKey, value);
    notifyListeners();
  }

  Future<void> setOnboardingCompleted(bool value) async {
    if (_onboardingCompleted == value) return;
    _onboardingCompleted = value;
    await _store.write(_kOnboardingCompletedKey, value.toString());
    notifyListeners();
  }

  /// Persist the preferred [ThemeMode]. Stored as a stable string key so the
  /// value survives enum reordering.
  Future<void> setThemeMode(ThemeMode value) async {
    if (_themeMode == value) return;
    _themeMode = value;
    await _store.write(_kThemeModeKey, value.name);
    notifyListeners();
  }

  /// Persist the app language; null follows the device.
  Future<void> setLanguage(String? value) async {
    if (_language == value) return;
    _language = value;
    if (value == null) {
      await _store.delete(_kLanguageKey);
    } else {
      await _store.write(_kLanguageKey, value);
    }
    notifyListeners();
  }

  /// Persist the preferred [AppFontScale]. Stored by `name` so the value
  /// survives enum reordering.
  Future<void> setFontScale(AppFontScale value) async {
    if (_fontScale == value) return;
    _fontScale = value;
    await _store.write(_kFontScaleKey, value.name);
    notifyListeners();
  }

  Future<void> setTerminalFontSize(double value) async {
    if (value == _terminalFontSize) return;
    _terminalFontSize = value;
    await _store.write(_kTerminalFontKey, value.toStringAsFixed(1));
  }

  Future<void> setTerminalKeyBarOrder(List<String> order) async {
    final normalized = _normalizeKeyBarOrder(order);
    if (listEquals(normalized, _terminalKeyBarOrder)) return;
    _terminalKeyBarOrder = normalized;
    await _store.write(_kTerminalKeyBarOrderKey, jsonEncode(normalized));
    notifyListeners();
  }

  static List<String> _normalizeKeyBarOrder(List<String> raw) {
    final valid = allTerminalKeyBarIds.toSet();
    final out = <String>[];
    for (final id in raw) {
      if (valid.contains(id) && !out.contains(id)) {
        out.add(id);
      }
    }
    return out.isEmpty ? List<String>.of(defaultTerminalKeyBarOrder) : out;
  }

  static ThemeMode _themeModeFromString(String? raw) {
    switch (raw) {
      case 'light':
        return ThemeMode.light;
      case 'dark':
        return ThemeMode.dark;
      default:
        return ThemeMode.system;
    }
  }
}
