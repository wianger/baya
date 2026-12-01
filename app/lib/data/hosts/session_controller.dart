// One open conversation: loads it from the computer (`session/load` replays
// the history), keeps it current from `session/update`, and sends prompts,
// cancels and setting changes.

import 'dart:async';

import 'package:app/acp/acp.dart';
import 'package:app/acp/json_rpc.dart';
import 'package:app/data/hosts/host_connection.dart';
import 'package:app/data/hosts/transcript_cache.dart';
import 'package:app/data/launcher/launcher.dart';
import 'package:app/data/transfer/file_transfer.dart';
import 'package:app/domain/session_state.dart';
import 'package:app/domain/transcript.dart';
import 'package:app/protocol/uuid7.dart';
import 'package:flutter/foundation.dart';

class SessionController extends ChangeNotifier {
  /// `shared` is text shared from another app, for the composer of the
  /// first session opened after it.
  SessionController(this.host, this.sessionId, {this._shared}) {
    host.retainSession(sessionId);
    _updates = host.updates.listen(_onUpdate);
    _terminals = host.terminals.listen((event) {
      if (event.sessionId != sessionId || host.status == HostStatus.unpaired) {
        return;
      }
      if (_held case final held?) return held.add(event);
      if (_duplicate(event.seq)) return;
      _seen(event.seq);
      _transcript.terminal(event.snapshot);
      if (!_loading) _changed();
    });
    _online = host.onOnline.listen((_) {
      unawaited(_load());
      unawaited(refreshAgentTools());
    });
    host.addListener(_onHostChanged);
    _restore();
    unawaited(_hydrateDiskCache());
    unawaited(_load());
    unawaited(refreshAgentTools());
  }

  final HostConnection host;
  final String sessionId;

  late final Transcript _transcript;
  late final StreamSubscription<SessionEvent> _updates;
  late final StreamSubscription<TerminalEvent> _terminals;
  late final StreamSubscription<void> _online;

  bool _loading = false;
  bool _loaded = false;

  /// What arrives while a load is out, applied once its answer says whether
  /// it is a catch-up (on top of what is here) or the whole history.
  List<Object>? _held;

  /// Where this phone is in the session's live notifications, so coming
  /// back (screen on, new network) fetches only what it missed.
  String? _epoch;
  String? _promptEpoch;
  int _seq = 0;
  int _earliestIndex = 0;
  bool _hasOlderHistory = false;
  bool _loadingOlderHistory = false;
  final List<Json> _rawUpdates = <Json>[];
  bool _disposed = false;
  String? _error;
  int _inFlightPrompts = 0;
  bool get _localWorking => _inFlightPrompts > 0;
  SessionSetup _setup = const SessionSetup();
  List<ConfigOption> _config = const [];
  SessionModes? _modes;
  List<AgentCommandInfo> _commands = const [];
  List<AgentCommandInfo> _discoveredCommands = const [];
  List<AgentCommandInfo> _discoveredSkills = const [];
  List<Map<String, dynamic>> _mcpServers = const [];
  Usage? _usage;
  List<ResourceLinkContent> _files = const [];

  // ── state ───────────────────────────────────────────────────────────────

  List<ChatMessage> get messages => _transcript.messages;
  SessionSummary? get summary => host.session(sessionId);
  String get title => summary?.title ?? '';
  String get agentName =>
      _setup.agentName.isNotEmpty ? _setup.agentName : summary?.agentName ?? '';
  bool get online => host.isOnline;

  /// The history arrived from the computer at least once.
  bool get loaded => _loaded;
  bool get loading => _loading;

  /// True when the host holds older history pages before the loaded window.
  bool get hasOlderHistory => _hasOlderHistory;
  bool get loadingOlderHistory => _loadingOlderHistory;

  /// Why the session could not open, when it could not.
  String? get error => _error;

  /// A turn is running: the computer says so, or this phone just sent one.
  bool get working => online && (_localWorking || summary?.working == true);

  List<ConfigOption> get configOptions => _config;
  ConfigOption? configFor(String category) =>
      _config.where((option) => option.category == category).firstOrNull;
  SessionModes? get modes => _modes;

  /// Merged slash commands: agent-reported commands + workspace/user commands + skills.
  List<AgentCommandInfo> get commands {
    if (_discoveredCommands.isEmpty && _discoveredSkills.isEmpty) {
      return _commands;
    }
    final seen = <String>{};
    final out = <AgentCommandInfo>[];
    for (final list in [_commands, _discoveredCommands, _discoveredSkills]) {
      for (final cmd in list) {
        if (seen.add(cmd.name)) out.add(cmd);
      }
    }
    return out;
  }

  List<AgentCommandInfo> get discoveredSkills => _discoveredSkills;
  List<Map<String, dynamic>> get mcpServers => _mcpServers;

  Future<void> refreshAgentTools() async {
    if (_disposed || !host.isOnline) return;
    try {
      final result = await host.call('_baya/agent_tools', {
        'sessionId': sessionId,
      }, const Duration(seconds: 10));
      if (_disposed) return;
      List<AgentCommandInfo> parseCmds(Object? raw) => [
        if (raw is List)
          for (final item in raw)
            if (item is Map && item['name'] is String)
              AgentCommandInfo(
                item['name'] as String,
                item['description'] as String? ?? '',
              ),
      ];
      _discoveredCommands = parseCmds(result['commands']);
      _discoveredSkills = parseCmds(result['skills']);
      final rawMcp = result['mcpServers'];
      _mcpServers = [
        if (rawMcp is List)
          for (final item in rawMcp)
            if (item is Map) item.cast<String, dynamic>(),
      ];
      _changed();
    } catch (_) {
      // Older hosts do not implement `_baya/agent_tools`.
    }
  }

  Usage? get usage => _usage;
  bool get acceptsImages => _setup.acceptsImages;

  /// Files from the computer to send with the next prompt.
  List<ResourceLinkContent> get attachedFiles => _files;

  void attachFile(String path, String name) {
    // The computer may run Windows whatever the phone runs.
    final windows = RegExp(r'^[A-Za-z]:[\\/]').hasMatch(path);
    final uri = Uri.file(path, windows: windows).toString();
    if (_files.any((f) => f.uri == uri)) return;
    _files = [..._files, ResourceLinkContent(name: name, uri: uri)];
    _changed();
  }

  void removeFile(ResourceLinkContent file) {
    _files = _files.where((f) => f.uri != file.uri).toList();
    _changed();
  }

  final SharedDraft? _shared;

  final _drafts = StreamController<UserMsg>.broadcast();

  /// Sent messages to put back in the composer, to edit and send again.
  Stream<UserMsg> get drafts => _drafts.stream;

  void editAgain(UserMsg message) {
    if (!_drafts.isClosed) _drafts.add(message);
  }

  /// Words picked out of an answer, quoted at the top of the composer to
  /// ask about (what is typed there stays).
  void askAbout(String words) {
    final quote = words.trim().split('\n').map((line) => '> $line').join('\n');
    if (quote.isNotEmpty && !_drafts.isClosed) {
      _drafts.add(UserMsg(id: askDraftId, text: '$quote\n\n'));
    }
  }

  /// Conversations left most recently, newest last, with where each was in
  /// its live notifications: opening one again shows it at once and only
  /// catches up, instead of replaying it.
  static final _kept = <String, _Kept>{};
  static const _keep = 6;

  /// Clears cached transcripts for [hostKey] (e.g. when the computer is unpaired).
  static void clearCacheForHost(String hostKey) {
    final prefix = '$hostKey/';
    _kept.removeWhere((key, _) => key.startsWith(prefix));
  }

  /// Clears every cached transcript (e.g. after owner identity rotation).
  static Future<void> clearAllCache() {
    _kept.clear();
    return TranscriptCache.clearAll();
  }

  Future<void> _hydrateDiskCache() async {
    if (_loaded || _disposed || host.status == HostStatus.unpaired) return;
    final cached = await TranscriptCache.load(host.key, sessionId);
    if (cached == null ||
        _loaded ||
        _disposed ||
        host.status == HostStatus.unpaired ||
        !_transcript.isEmpty) {
      return;
    }
    for (final raw in cached.updates) {
      _transcript.apply(SessionUpdate.fromJson(raw));
    }
    _transcript.settle();
    _rawUpdates
      ..clear()
      ..addAll(cached.updates);
    _epoch = cached.epoch;
    _seq = cached.seq;
    _earliestIndex = cached.earliestIndex;
    _hasOlderHistory = cached.earliestIndex > 0;
    _changed();
  }

  /// Loads the next older page of messages from the host and prepends them.
  Future<void> loadOlderHistory({int limit = 1200}) async {
    if (_disposed ||
        _loadingOlderHistory ||
        !_hasOlderHistory ||
        !host.isOnline) {
      return;
    }
    _loadingOlderHistory = true;
    _changed();
    try {
      final result = await host.call('_baya/history_page', {
        'sessionId': sessionId,
        'beforeIndex': _earliestIndex,
        'limit': limit,
      });
      if (_disposed || host.status == HostStatus.unpaired) return;
      final rawList = result['updates'];
      final olderRaw = <Json>[
        if (rawList is List)
          for (final item in rawList)
            if (item is Map) item.cast<String, dynamic>(),
      ];
      final older = [for (final item in olderRaw) SessionUpdate.fromJson(item)];
      _transcript.prependUpdates(older);
      if (olderRaw.isNotEmpty) {
        _rawUpdates.insertAll(0, olderRaw);
      }
      _earliestIndex = (result['earliestIndex'] as num?)?.toInt() ?? 0;
      _hasOlderHistory = result['hasMore'] == true && _earliestIndex > 0;
    } catch (_) {
      // Non-fatal: user can retry by scrolling up again.
    } finally {
      _loadingOlderHistory = false;
      _changed();
    }
  }

  void _restore() {
    final kept = _kept.remove('${host.key}/$sessionId');
    if (kept == null || host.status == HostStatus.unpaired) {
      _transcript = Transcript();
      return;
    }
    _transcript = kept.transcript;
    _epoch = kept.epoch;
    _seq = kept.seq;
    _earliestIndex = kept.earliestIndex;
    _hasOlderHistory = kept.hasOlderHistory;
    _rawUpdates
      ..clear()
      ..addAll(kept.rawUpdates);
    _setup = kept.setup;
    _config = kept.config;
    _modes = kept.modes;
    _commands = kept.commands;
    _usage = kept.usage;
    _failedPrompts = kept.failedPrompts;
    _loaded = true;
  }

  void _keepForLater() {
    if (host.status == HostStatus.unpaired || !_loaded || _error != null) {
      return;
    }
    if (_epoch == null && _failedPrompts.isEmpty && !_localWorking) return;
    final key = '${host.key}/$sessionId';
    _kept.remove(key);
    _kept[key] = _Kept(
      transcript: _transcript,
      epoch: _epoch,
      seq: _seq,
      earliestIndex: _earliestIndex,
      hasOlderHistory: _hasOlderHistory,
      rawUpdates: List<Json>.of(_rawUpdates),
      setup: _setup,
      config: _config,
      modes: _modes,
      commands: _commands,
      usage: _usage,
      failedPrompts: _failedPrompts,
    );
    while (_kept.length > _keep) {
      _kept.remove(_kept.keys.first);
    }
  }

  /// Forgets kept conversations (tests start clean).
  @visibleForTesting
  static void forgetKept() => _kept.clear();

  /// Files between the phone and this session's folder.
  FileTransfer get transfer => FileTransfer(HostTransferLink(host, sessionId));

  /// Lists a folder of the session's computer (for attaching files).
  Future<Map<String, dynamic>> browseFiles([String? path]) =>
      host.call('_baya/files', {'sessionId': sessionId, 'path': ?path});

  // ── commands ────────────────────────────────────────────────────────────

  /// Sends a prompt; the agent queues it behind a running turn. [files]
  /// are links to files on the computer the agent can open.
  Future<void> prompt(
    String text, {
    List<MessageImage> images = const [],
    List<ResourceLinkContent> files = const [],
  }) {
    if (files.isEmpty && _files.isNotEmpty) {
      files = _files;
      _files = const [];
    }
    return _sendPrompt(
      UserMsg(id: uuid7(), text: text, images: List.unmodifiable(images)),
      List.unmodifiable(files),
      _promptEpoch,
    );
  }

  Future<void> _sendPrompt(
    UserMsg message,
    List<ResourceLinkContent> files,
    String? promptEpoch,
  ) async {
    if (host.status == HostStatus.unpaired) return;
    final id = message.id;
    final attempted = host.isOnline;
    _transcript.addPending(message.copyWith(status: UserMsgStatus.pending));
    _inFlightPrompts++;
    _changed();
    try {
      final result = await host.call('session/prompt', {
        'sessionId': sessionId,
        'prompt': [
          if (message.text.isNotEmpty) TextContent(message.text).toJson(),
          for (final image in message.images)
            ImageContent(data: image.data, mimeType: image.mime).toJson(),
          for (final file in files) file.toJson(),
        ],
        '_meta': {
          'baya': {'messageId': id, 'promptEpoch': ?promptEpoch},
        },
      }, Duration.zero);
      if (host.status == HostStatus.unpaired) return;
      // Taken: shown as sent even when its echo reads differently.
      _transcript.confirmPending(id);
      if (result['stopReason'] == 'refusal') {
        _transcript.apply(const NoticeUpdate('warning', 'The agent refused.'));
      }
    } catch (error) {
      if (host.status == HostStatus.unpaired) return;
      final epochChanged =
          error is RpcError && error.reason == 'prompt_epoch_changed';
      if (error is RpcError &&
          error.code != RpcError.invalidParams &&
          !epochChanged) {
        // Its turn failed on the computer, which left a notice there.
        _transcript.dropPending(id);
      } else {
        final unconfirmed = attempted && (error is! RpcError || epochChanged);
        if (_transcript.failPending(id, unconfirmed: unconfirmed)) {
          _failedPrompts[id] = (
            files: files,
            epoch: epochChanged ? null : promptEpoch,
          );
        }
        if (error is RpcError && !epochChanged) {
          _transcript.apply(NoticeUpdate('error', _describe(error)));
        }
      }
    } finally {
      _inFlightPrompts = (_inFlightPrompts - 1).clamp(0, 1 << 20);
      if (!_localWorking) _transcript.settle();
      _changed();
    }
  }

  var _failedPrompts = <String, _FailedPrompt>{};

  bool canSendAgain(UserMsg message) {
    if (!host.isOnline || _loading) return false;
    final failed = _failedPrompts[message.id];
    if (failed == null) return false;
    return message.status == UserMsgStatus.failed ||
        (message.status == UserMsgStatus.unconfirmed &&
            failed.epoch != null &&
            failed.epoch == _promptEpoch);
  }

  /// Sends failed prompt [message] again, as it was.
  Future<void> sendAgain(UserMsg message) {
    if (!canSendAgain(message)) return Future.value();
    final failed = _failedPrompts.remove(message.id)!;
    _transcript.dropPending(message.id);
    return _sendPrompt(
      message,
      failed.files,
      message.status == UserMsgStatus.unconfirmed ? failed.epoch : _promptEpoch,
    );
  }

  void cancel() {
    host.notify('session/cancel', {'sessionId': sessionId});
  }

  Future<void> setConfig(String configId, Object value) async {
    final result = await host.call('session/set_config_option', {
      'sessionId': sessionId,
      'configId': configId,
      if (value is bool) 'type': 'boolean',
      'value': value,
    });
    _config = ConfigOption.listFrom(result['configOptions']);
    _changed();
  }

  Future<void> setMode(String modeId) async {
    await host.call('session/set_mode', {
      'sessionId': sessionId,
      'modeId': modeId,
    });
    _modes = _modes?.withCurrent(modeId);
    _changed();
  }

  // Reviewing the agent's work in the session's git repository.

  Future<Map<String, dynamic>> gitStatus() =>
      host.call('_baya/git_status', {'sessionId': sessionId});

  Future<Map<String, dynamic>> gitDiff(String path) =>
      host.call('_baya/git_diff', {'sessionId': sessionId, 'path': path});

  /// Undoes one hunk of [path], or the whole file when [hunk] is null.
  Future<Map<String, dynamic>> gitRevert(String path, {int? hunk}) => host.call(
    '_baya/git_revert',
    {'sessionId': sessionId, 'path': path, 'hunk': ?hunk},
  );

  Future<Map<String, dynamic>> gitCommit(String message) => host.call(
    '_baya/git_commit',
    {'sessionId': sessionId, 'message': message},
    const Duration(minutes: 1),
  );

  Future<Map<String, dynamic>> gitPush() => host.call('_baya/git_push', {
    'sessionId': sessionId,
  }, const Duration(minutes: 2));

  Future<Map<String, dynamic>> openPullRequest(String title, String body) =>
      host.call('_baya/pr_create', {
        'sessionId': sessionId,
        'title': title,
        'body': body,
      }, const Duration(minutes: 2));

  Future<Map<String, dynamic>> gitWorktrees() =>
      host.call('_baya/worktree_list', {'sessionId': sessionId});

  Future<Map<String, dynamic>> createWorktree(String name) => host.call(
    '_baya/worktree_create',
    {'sessionId': sessionId, 'name': name},
    const Duration(minutes: 1),
  );

  Future<Map<String, dynamic>> removeWorktree(String path) => host.call(
    '_baya/worktree_remove',
    {'sessionId': sessionId, 'path': path},
    const Duration(minutes: 1),
  );

  Future<Map<String, dynamic>> gitBranches() =>
      host.call('_baya/git_branches', {'sessionId': sessionId});

  Future<Map<String, dynamic>> gitCheckout(
    String branch, {
    bool create = false,
  }) => host.call('_baya/git_checkout', {
    'sessionId': sessionId,
    'branch': branch,
    if (create) 'create': true,
  });

  Future<Map<String, dynamic>> gitStash(String action, {String? message}) =>
      host.call('_baya/git_stash', {
        'sessionId': sessionId,
        'action': action,
        if (message != null && message.isNotEmpty) 'message': message,
      });

  Future<Map<String, dynamic>> gitLog({int limit = 20}) =>
      host.call('_baya/git_log', {'sessionId': sessionId, 'limit': limit});

  Future<Map<String, dynamic>> gitFetch() =>
      host.call('_baya/git_fetch', {'sessionId': sessionId});

  Future<Map<String, dynamic>> gitPull() =>
      host.call('_baya/git_pull', {'sessionId': sessionId});

  Future<Map<String, dynamic>> gitStage([List<String>? paths]) =>
      host.call('_baya/git_stage', {
        'sessionId': sessionId,
        if (paths != null && paths.isNotEmpty) 'paths': paths,
      });

  Future<Map<String, dynamic>> gitUnstage([List<String>? paths]) =>
      host.call('_baya/git_unstage', {
        'sessionId': sessionId,
        if (paths != null && paths.isNotEmpty) 'paths': paths,
      });

  Future<Map<String, dynamic>> gitCommitDiff(String hash) => host.call(
    '_baya/git_commit_diff',
    {'sessionId': sessionId, 'hash': hash},
  );

  /// Starts a new agent session rooted in [cwd] (for example a freshly created
  /// git worktree) and returns the new `sessionId`.
  Future<String?> startSessionInFolder(String cwd, {String? title}) async {
    final agent = summary?.agent;
    final res = await host.call('session/new', {
      'cwd': cwd,
      'mcpServers': const <Object>[],
      '_meta': {
        'baya': {
          if (agent != null && agent.isNotEmpty) 'agent': agent,
          if (title != null && title.isNotEmpty) 'title': title,
        },
      },
    }, const Duration(minutes: 1));
    final id = res['sessionId'];
    return id is String && id.isNotEmpty ? id : null;
  }

  /// Reload after an error.
  Future<void> retry() => _load();

  // ── loading ─────────────────────────────────────────────────────────────

  Future<void> _load() async {
    if (_disposed || _loading || !host.isOnline) {
      _changed();
      return;
    }
    final resume = _loaded && _epoch != null
        ? {'epoch': _epoch, 'seq': _seq}
        : null;
    _loading = true;
    _error = null;
    _changed();
    // Hold incoming replay events until `session/load` settles so any instant
    // disk-cache preview is atomically replaced (never duplicated on top of
    // itself), while a failed load preserves what is already on screen.
    final held = <Object>[];
    _held = held;
    var replaced = false;
    int? cursorSeq;
    try {
      final result = await host.call('session/load', {
        'sessionId': sessionId,
        'cwd': summary?.cwd ?? '',
        'mcpServers': const <Object>[],
        if (resume != null)
          '_meta': {
            'baya': {'resume': resume},
          },
      }, const Duration(minutes: 3));
      if (host.status == HostStatus.unpaired) return;
      final meta = bayaMeta(result);
      _promptEpoch = meta['promptEpoch'] is String
          ? meta['promptEpoch'] as String
          : null;
      replaced = resume == null || meta['resumed'] != true;
      final cursor = meta['cursor'];
      if (cursor is Map && cursor['epoch'] is String && cursor['seq'] is int) {
        _epoch = cursor['epoch'] as String;
        cursorSeq = cursor['seq'] as int;
      } else {
        _epoch = null;
      }
      final historyCursor = meta['historyCursor'];
      if (historyCursor is Map &&
          historyCursor['earliestIndex'] is num &&
          historyCursor['hasMore'] == true) {
        _earliestIndex = (historyCursor['earliestIndex'] as num).toInt();
        _hasOlderHistory = _earliestIndex > 0;
      } else if (resume == null || replaced) {
        _earliestIndex = 0;
        _hasOlderHistory = false;
      }
      _setup = SessionSetup.fromJson(result);
      _config = _setup.configOptions;
      _modes = _setup.modes;
      _loaded = true;
      final shared = _shared?.take();
      if (shared != null) {
        scheduleMicrotask(() => editAgain(UserMsg(id: 'shared', text: shared)));
      }
    } catch (error) {
      _error = _describe(error);
      // A failed catch-up keeps what is shown.
      held.clear();
    } finally {
      _held = null;
      if (replaced) {
        _transcript.clear();
        _rawUpdates.clear();
        _seq = 0;
      }
      for (final event in held) {
        switch (event) {
          case SessionEvent():
            if (!_duplicate(event.seq)) _apply(event);
          case TerminalEvent(:final snapshot, :final seq):
            if (!_duplicate(seq)) {
              _seen(seq);
              _transcript.terminal(snapshot);
            }
        }
      }
      _seen(cursorSeq);
      _loading = false;
      if (summary?.working != true && !_localWorking) _transcript.settle();
      _changed();
    }
  }

  bool _duplicate(int? seq) => seq != null && seq <= _seq;

  void _seen(int? seq) {
    if (seq != null && seq > _seq) _seq = seq;
  }

  void _onUpdate(SessionEvent event) {
    if (event.sessionId != sessionId || host.status == HostStatus.unpaired) {
      return;
    }
    if (_held case final held?) return held.add(event);
    if (_duplicate(event.seq)) return;
    _apply(event);
    // A replay is drawn once, when it is done.
    if (!_loading) _changed();
  }

  void _apply(SessionEvent event) {
    _seen(event.seq);
    if (event.raw != null) {
      _rawUpdates.add(event.raw!);
      if (_rawUpdates.length > 1200) {
        _rawUpdates.removeRange(0, _rawUpdates.length - 1000);
      }
    }
    final update = event.update;
    switch (update) {
      case ConfigUpdate(:final options):
        _config = options;
      case ModeUpdate(:final modeId):
        _modes = _modes?.withCurrent(modeId);
      case CommandsUpdate(:final commands):
        _commands = commands;
      case UsageUpdate(:final usage):
        _usage = usage;
      case QueueUpdate(:final queued):
        _transcript.setQueue(queued);
      default:
        _transcript.apply(update);
    }
  }

  void _onHostChanged() {
    if (host.status == HostStatus.unpaired) {
      clearCacheForHost(host.key);
      _transcript.clear(keepPending: false);
      _rawUpdates.clear();
      _held?.clear();
      _failedPrompts.clear();
      _files = const [];
    }
    // Offline, nothing is known to have finished: a catch-up may continue it.
    if (host.isOnline && summary?.working == false && !_localWorking) {
      _transcript.settle();
    }
    _changed();
  }

  /// At most one rebuild per frame: the first change shows at once, and
  /// what streams in during the next 16 ms follows in one more.
  void _changed() {
    if (_disposed) return;
    if (_throttle != null) {
      _changedSince = true;
      return;
    }
    notifyListeners();
    _throttle = Timer(const Duration(milliseconds: 16), () {
      _throttle = null;
      if (_changedSince) {
        _changedSince = false;
        _changed();
      }
    });
  }

  Timer? _throttle;
  bool _changedSince = false;

  static String _describe(Object error) => switch (error) {
    RpcError(:final message) => message,
    RpcClosed(:final reason) => reason,
    TimeoutException() => 'The computer did not answer in time.',
    _ => '$error',
  };

  @override
  void dispose() {
    _keepForLater();
    if (host.status != HostStatus.unpaired &&
        _loaded &&
        _error == null &&
        _rawUpdates.isNotEmpty) {
      unawaited(
        TranscriptCache.save(
          host.key,
          sessionId,
          CachedTranscript(
            epoch: _epoch,
            seq: _seq,
            earliestIndex: _earliestIndex,
            updates: List<Json>.of(_rawUpdates),
          ),
        ),
      );
    }
    _disposed = true;
    _throttle?.cancel();
    unawaited(_drafts.close());
    unawaited(_updates.cancel());
    unawaited(_terminals.cancel());
    unawaited(_online.cancel());
    host.removeListener(_onHostChanged);
    // Stop receiving this session's updates only once no other controller
    // (e.g. a newly pushed route during an exit transition) still holds it.
    host.releaseSession(sessionId);
    super.dispose();
  }
}

typedef _FailedPrompt = ({List<ResourceLinkContent> files, String? epoch});

class _Kept {
  _Kept({
    required this.transcript,
    required this.epoch,
    required this.seq,
    required this.earliestIndex,
    required this.hasOlderHistory,
    required this.rawUpdates,
    required this.setup,
    required this.config,
    required this.modes,
    required this.commands,
    required this.usage,
    required this.failedPrompts,
  });

  final Transcript transcript;
  final String? epoch;
  final int seq;
  final int earliestIndex;
  final bool hasOlderHistory;
  final List<Json> rawUpdates;
  final SessionSetup setup;
  final List<ConfigOption> config;
  final SessionModes? modes;
  final List<AgentCommandInfo> commands;
  final Usage? usage;
  final Map<String, _FailedPrompt> failedPrompts;
}
