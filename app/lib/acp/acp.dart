// The slice of ACP v1 (agentclientprotocol.com) the phone reads and writes,
// plus Baya's `_meta.baya` additions. Unknown variants parse to `Unknown…`
// values so a newer agent never breaks the app.

import 'package:app/acp/json_rpc.dart';

const protocolVersion = 1;

Json _map(Object? value) =>
    value is Map ? value.cast<String, dynamic>() : const <String, dynamic>{};

List<Json> _maps(Object? value) => value is List
    ? [
        for (final item in value)
          if (item is Map) item.cast<String, dynamic>(),
      ]
    : const [];

String? _string(Object? value) => value is String ? value : null;

/// `_meta.baya` of an ACP object.
Json bayaMeta(Json json) => _map(_map(json['_meta'])['baya']);

// ── Content ──────────────────────────────────────────────────────────────

sealed class ContentBlock {
  const ContentBlock();

  factory ContentBlock.fromJson(Json json) => switch (json['type']) {
    'text' => TextContent(_string(json['text']) ?? ''),
    'image' => ImageContent(
      data: _string(json['data']) ?? '',
      mimeType: _string(json['mimeType']) ?? 'image/png',
    ),
    'resource_link' => ResourceLinkContent(
      name: _string(json['name']) ?? '',
      uri: _string(json['uri']) ?? '',
      title: _string(json['title']),
    ),
    'resource' => ResourceContent(
      uri: _string(_map(json['resource'])['uri']) ?? '',
      text: _string(_map(json['resource'])['text']),
    ),
    _ => UnknownContent(json),
  };

  Json toJson();

  /// What a person reads for this block.
  String get displayText;
}

class TextContent extends ContentBlock {
  final String text;
  const TextContent(this.text);

  @override
  Json toJson() => {'type': 'text', 'text': text};

  @override
  String get displayText => text;
}

class ImageContent extends ContentBlock {
  /// Base64 without a data-URI prefix.
  final String data;
  final String mimeType;
  const ImageContent({required this.data, required this.mimeType});

  @override
  Json toJson() => {'type': 'image', 'data': data, 'mimeType': mimeType};

  @override
  String get displayText => '';
}

class ResourceLinkContent extends ContentBlock {
  final String name;
  final String uri;
  final String? title;
  const ResourceLinkContent({
    required this.name,
    required this.uri,
    this.title,
  });

  @override
  Json toJson() => {
    'type': 'resource_link',
    'name': name,
    'uri': uri,
    if (title != null) 'title': title,
  };

  @override
  String get displayText => '[${title ?? name}]($uri)';
}

class ResourceContent extends ContentBlock {
  final String uri;
  final String? text;
  const ResourceContent({required this.uri, this.text});

  @override
  Json toJson() => {
    'type': 'resource',
    'resource': {'uri': uri, if (text != null) 'text': text},
  };

  @override
  String get displayText => text ?? uri;
}

class UnknownContent extends ContentBlock {
  final Json raw;
  const UnknownContent(this.raw);

  @override
  Json toJson() => raw;

  @override
  String get displayText => '';
}

// ── Tool calls ───────────────────────────────────────────────────────────

enum ToolKind {
  read,
  edit,
  delete,
  move,
  search,
  execute,
  think,
  fetch,
  switchMode,
  other;

  static ToolKind? parse(Object? value) => switch (value) {
    'read' => read,
    'edit' => edit,
    'delete' => delete,
    'move' => move,
    'search' => search,
    'execute' => execute,
    'think' => think,
    'fetch' => fetch,
    'switch_mode' => switchMode,
    'other' => other,
    _ => null,
  };
}

enum ToolStatus {
  pending,
  inProgress,
  completed,
  failed;

  static ToolStatus? parse(Object? value) => switch (value) {
    'pending' => pending,
    'in_progress' => inProgress,
    'completed' => completed,
    'failed' => failed,
    _ => null,
  };

  bool get finished => this == completed || this == failed;
}

sealed class ToolCallContent {
  const ToolCallContent();

  static ToolCallContent? fromJson(Json json) => switch (json['type']) {
    'content' => ToolCallText(ContentBlock.fromJson(_map(json['content']))),
    'diff' => ToolCallDiff(
      path: _string(json['path']) ?? '',
      oldText: _string(json['oldText']),
      newText: _string(json['newText']) ?? '',
      firstLine: switch (bayaMeta(json)['firstLine']) {
        final int line when line > 0 => line,
        _ => 1,
      },
    ),
    'terminal' => ToolCallTerminal(_string(json['terminalId']) ?? ''),
    _ => null,
  };
}

class ToolCallText extends ToolCallContent {
  final ContentBlock content;
  const ToolCallText(this.content);
}

class ToolCallDiff extends ToolCallContent {
  final String path;

  /// Null for a new file.
  final String? oldText;
  final String newText;

  /// The line of the file the texts start at: the computer leaves out long
  /// unchanged runs before and after a change.
  final int firstLine;
  const ToolCallDiff({
    required this.path,
    this.oldText,
    required this.newText,
    this.firstLine = 1,
  });
}

/// A live terminal on the agent's side; Baya does not stream these.
class ToolCallTerminal extends ToolCallContent {
  final String terminalId;
  const ToolCallTerminal(this.terminalId);
}

class ToolLocation {
  final String path;
  final int? line;
  const ToolLocation(this.path, [this.line]);
}

/// `tool_call` and `tool_call_update` alike: every field but the id may be
/// absent, meaning "unchanged".
class ToolCallPatch {
  final String id;
  final String? title;
  final ToolKind? kind;
  final ToolStatus? status;
  final List<ToolCallContent>? content;
  final List<ToolLocation>? locations;
  final Object? rawInput;
  final Object? rawOutput;

  const ToolCallPatch({
    required this.id,
    this.title,
    this.kind,
    this.status,
    this.content,
    this.locations,
    this.rawInput,
    this.rawOutput,
  });

  factory ToolCallPatch.fromJson(Json json) => ToolCallPatch(
    id: _string(json['toolCallId']) ?? '',
    title: _string(json['title']),
    kind: ToolKind.parse(json['kind']),
    status: ToolStatus.parse(json['status']),
    content: json['content'] is List
        ? [
            for (final item in _maps(json['content']))
              ?ToolCallContent.fromJson(item),
          ]
        : null,
    locations: json['locations'] is List
        ? [
            for (final item in _maps(json['locations']))
              ToolLocation(
                _string(item['path']) ?? '',
                (item['line'] as num?)?.toInt(),
              ),
          ]
        : null,
    rawInput: json['rawInput'],
    rawOutput: json['rawOutput'],
  );
}

// ── Plans, commands, config ──────────────────────────────────────────────

enum PlanStatus { pending, inProgress, completed }

class PlanEntry {
  final String content;
  final PlanStatus status;
  const PlanEntry(this.content, this.status);

  factory PlanEntry.fromJson(Json json) =>
      PlanEntry(_string(json['content']) ?? '', switch (json['status']) {
        'in_progress' => PlanStatus.inProgress,
        'completed' => PlanStatus.completed,
        _ => PlanStatus.pending,
      });

  @override
  bool operator ==(Object other) =>
      other is PlanEntry && other.content == content && other.status == status;

  @override
  int get hashCode => Object.hash(content, status);
}

/// A slash command the agent offers; sent as the prompt text `/<name> …`.
class AgentCommandInfo {
  final String name;
  final String description;

  /// Placeholder for the text after the command, when it takes some.
  final String? hint;
  const AgentCommandInfo(this.name, this.description, [this.hint]);

  factory AgentCommandInfo.fromJson(Json json) => AgentCommandInfo(
    _string(json['name']) ?? '',
    _string(json['description']) ?? '',
    _string(_map(json['input'])['hint']),
  );
}

class ConfigChoice {
  final String value;
  final String name;
  final String? description;

  /// Name of the group this choice belongs to, when the agent groups them.
  final String? group;
  const ConfigChoice(this.value, this.name, {this.description, this.group});
}

/// A session setting: model, reasoning effort, mode or anything else the
/// agent exposes (`session/set_config_option`).
class ConfigOption {
  final String id;
  final String name;
  final String? description;

  /// `model`, `thought_level`, `mode`, … or null.
  final String? category;

  /// Select options carry [value] and [choices]; boolean ones [enabled].
  final String? value;
  final bool? enabled;
  final List<ConfigChoice> choices;

  const ConfigOption({
    required this.id,
    required this.name,
    this.description,
    this.category,
    this.value,
    this.enabled,
    this.choices = const [],
  });

  bool get isBoolean => enabled != null;

  ConfigChoice? get current {
    for (final choice in choices) {
      if (choice.value == value) return choice;
    }
    return null;
  }

  factory ConfigOption.fromJson(Json json) {
    final choices = <ConfigChoice>[];
    for (final item in _maps(json['options'])) {
      if (item['options'] is List) {
        final group = _string(item['name']);
        for (final option in _maps(item['options'])) {
          choices.add(
            ConfigChoice(
              _string(option['value']) ?? '',
              _string(option['name']) ?? '',
              description: _string(option['description']),
              group: group,
            ),
          );
        }
      } else {
        choices.add(
          ConfigChoice(
            _string(item['value']) ?? '',
            _string(item['name']) ?? '',
            description: _string(item['description']),
          ),
        );
      }
    }
    final current = json['currentValue'];
    return ConfigOption(
      id: _string(json['id']) ?? '',
      name: _string(json['name']) ?? '',
      description: _string(json['description']),
      category: _string(json['category']),
      value: current is String ? current : null,
      enabled: json['type'] == 'boolean' ? current == true : null,
      choices: choices,
    );
  }

  static List<ConfigOption> listFrom(Object? value) => [
    for (final item in _maps(value)) ConfigOption.fromJson(item),
  ];
}

class SessionMode {
  final String id;
  final String name;
  final String? description;
  const SessionMode(this.id, this.name, [this.description]);
}

class SessionModes {
  final String currentModeId;
  final List<SessionMode> available;
  const SessionModes(this.currentModeId, this.available);

  static SessionModes? fromJson(Object? value) {
    if (value is! Map) return null;
    final json = value.cast<String, dynamic>();
    return SessionModes(_string(json['currentModeId']) ?? '', [
      for (final mode in _maps(json['availableModes']))
        SessionMode(
          _string(mode['id']) ?? '',
          _string(mode['name']) ?? '',
          _string(mode['description']),
        ),
    ]);
  }

  SessionModes withCurrent(String id) => SessionModes(id, available);
}

/// How full the agent's context window is.
class Usage {
  final int used;
  final int size;
  final double? cost;
  final String? currency;
  const Usage(this.used, this.size, {this.cost, this.currency});

  double get fraction => size <= 0 ? 0 : (used / size).clamp(0, 1).toDouble();
}

// ── session/update ───────────────────────────────────────────────────────

enum ChunkRole { user, agent, thought }

sealed class SessionUpdate {
  const SessionUpdate();

  factory SessionUpdate.fromJson(Json json) {
    switch (json['sessionUpdate']) {
      case 'user_message_chunk':
      case 'agent_message_chunk':
      case 'agent_thought_chunk':
        return MessageChunk(
          switch (json['sessionUpdate']) {
            'user_message_chunk' => ChunkRole.user,
            'agent_thought_chunk' => ChunkRole.thought,
            _ => ChunkRole.agent,
          },
          ContentBlock.fromJson(_map(json['content'])),
          _string(json['messageId']),
          startup: bayaMeta(json)['startup'] == true,
        );
      case 'tool_call':
        return ToolCallUpdate(ToolCallPatch.fromJson(json), isNew: true);
      case 'tool_call_update':
        return ToolCallUpdate(ToolCallPatch.fromJson(json), isNew: false);
      case 'plan':
        return PlanUpdate([
          for (final entry in _maps(json['entries'])) PlanEntry.fromJson(entry),
        ]);
      case 'available_commands_update':
        return CommandsUpdate([
          for (final command in _maps(json['availableCommands']))
            AgentCommandInfo.fromJson(command),
        ]);
      case 'current_mode_update':
        return ModeUpdate(_string(json['currentModeId']) ?? '');
      case 'config_option_update':
        return ConfigUpdate(ConfigOption.listFrom(json['configOptions']));
      case 'queue_update':
        return QueueUpdate([
          for (final item in _maps(json['queued']))
            if (_string(item['id']) case final id?)
              (id: id, text: _string(item['text']) ?? ''),
        ]);
      case 'session_info_update':
        return SessionInfoChanged(_string(json['title']));
      case 'usage_update':
        final cost = _map(json['cost']);
        return UsageUpdate(
          Usage(
            (json['used'] as num?)?.toInt() ?? 0,
            (json['size'] as num?)?.toInt() ?? 0,
            cost: (cost['amount'] as num?)?.toDouble(),
            currency: _string(cost['currency']),
          ),
        );
      case 'notice':
        return NoticeUpdate(
          _string(json['severity']) ?? 'info',
          _string(json['title']) ?? '',
        );
      case 'compaction_update':
        final summary = _maps(json['summary'])
            .map(ContentBlock.fromJson)
            .map((block) => block.displayText)
            .join();
        return CompactionUpdate(
          _string(json['compactionId']) ?? '',
          _string(json['status']) ?? 'in_progress',
          summary.isEmpty ? null : summary,
        );
      case 'compaction_summary_chunk':
        return CompactionSummaryChunk(
          _string(json['compactionId']) ?? '',
          ContentBlock.fromJson(_map(json['content'])).displayText,
        );
      default:
        return const UnknownUpdate();
    }
  }
}

class MessageChunk extends SessionUpdate {
  final ChunkRole role;
  final ContentBlock content;
  final String? messageId;

  /// The agent said it on its own before the first prompt (Baya marks it).
  final bool startup;
  const MessageChunk(
    this.role,
    this.content,
    this.messageId, {
    this.startup = false,
  });
}

class ToolCallUpdate extends SessionUpdate {
  final ToolCallPatch patch;
  final bool isNew;
  const ToolCallUpdate(this.patch, {required this.isNew});
}

class PlanUpdate extends SessionUpdate {
  final List<PlanEntry> entries;
  const PlanUpdate(this.entries);
}

class CommandsUpdate extends SessionUpdate {
  final List<AgentCommandInfo> commands;
  const CommandsUpdate(this.commands);
}

class ModeUpdate extends SessionUpdate {
  final String modeId;
  const ModeUpdate(this.modeId);
}

class ConfigUpdate extends SessionUpdate {
  final List<ConfigOption> options;
  const ConfigUpdate(this.options);
}

class SessionInfoChanged extends SessionUpdate {
  final String? title;
  const SessionInfoChanged(this.title);
}

/// What waits to be taken by the agent, as the computer knows it: prompts
/// sent from phones and the agent's own queue.
class QueueUpdate extends SessionUpdate {
  final List<({String id, String text})> queued;
  const QueueUpdate(this.queued);
}

class UsageUpdate extends SessionUpdate {
  final Usage usage;
  const UsageUpdate(this.usage);
}

class NoticeUpdate extends SessionUpdate {
  final String severity;
  final String title;
  const NoticeUpdate(this.severity, this.title);
}

class CompactionUpdate extends SessionUpdate {
  final String id;
  final String status;
  final String? summary;
  const CompactionUpdate(this.id, this.status, this.summary);
}

class CompactionSummaryChunk extends SessionUpdate {
  final String id;
  final String text;
  const CompactionSummaryChunk(this.id, this.text);
}

class UnknownUpdate extends SessionUpdate {
  const UnknownUpdate();
}

// ── Permissions ──────────────────────────────────────────────────────────

/// An agent set up on a computer (`baya agents`).
class AgentInfo {
  final String id;
  final String name;
  final bool available;
  const AgentInfo(this.id, this.name, {this.available = true});

  @override
  bool operator ==(Object other) =>
      other is AgentInfo &&
      other.id == id &&
      other.name == name &&
      other.available == available;

  @override
  int get hashCode => Object.hash(id, name, available);
}

/// What `initialize` tells the phone about the computer.
class HostIntro {
  final String hostname;
  final String version;
  final List<AgentInfo> agents;

  /// Its screen can be controlled from the phone (a Windows host with ffmpeg).
  final bool screen;
  const HostIntro({
    required this.hostname,
    required this.version,
    required this.agents,
    this.screen = false,
  });

  factory HostIntro.fromJson(Json json) {
    final baya = bayaMeta(json);
    return HostIntro(
      hostname: _string(baya['hostname']) ?? '',
      version: _string(_map(json['agentInfo'])['version']) ?? '',
      agents: [
        for (final agent in _maps(baya['agents']))
          AgentInfo(
            _string(agent['id']) ?? '',
            _string(agent['name']) ?? '',
            available: agent['available'] != false,
          ),
      ],
      screen: baya['screen'] == true,
    );
  }
}

/// What a session's agent asks through its hook (Claude Code's), answered
/// on the phone: leave for a tool, or its AskUserQuestion questions.
class AgentQuestion {
  const AgentQuestion({
    required this.id,
    required this.event,
    required this.tool,
    required this.input,
    this.always = false,
    this.alwaysSummary,
    this.expiresAt,
    this.pendingCount = 1,
  });

  final String id;

  /// `PermissionRequest`, or `PreToolUse` for AskUserQuestion.
  final String event;
  final String tool;
  final Json input;

  /// It can be allowed for good, as its TUI offers.
  final bool always;

  /// Human-readable summary of the persistent rule(s) granted by "always".
  final String? alwaysSummary;

  /// Epoch milliseconds when the host hook will time out and fall back to TUI.
  final int? expiresAt;

  /// Total queued questions waiting on this session (including this one).
  final int pendingCount;

  bool get isPermission => event == 'PermissionRequest';

  /// AskUserQuestion's questions: each its text, header, options and
  /// whether several may be picked.
  List<AskedQuestion> get questions => [
    for (final q in _maps(input['questions']))
      AskedQuestion(
        question: _string(q['question']) ?? '',
        header: _string(q['header']) ?? '',
        multiSelect: q['multiSelect'] == true,
        options: [
          for (final o in _maps(q['options']))
            (
              label: _string(o['label']) ?? '',
              description: _string(o['description']) ?? '',
            ),
        ],
      ),
  ];

  static AgentQuestion? fromJson(Object? raw) {
    if (raw is! Map) return null;
    final json = raw.cast<String, dynamic>();
    final id = _string(json['id']);
    if (id == null) return null;
    return AgentQuestion(
      id: id,
      event: _string(json['event']) ?? '',
      tool: _string(json['tool']) ?? '',
      input: _map(json['input']),
      always: json['always'] == true,
      alwaysSummary: _string(json['alwaysSummary']),
      expiresAt: json['expiresAt'] is int ? json['expiresAt'] as int : null,
      pendingCount: json['pendingCount'] is int
          ? (json['pendingCount'] as int).clamp(1, 999)
          : 1,
    );
  }

  Json toJson() => {
    'id': id,
    'event': event,
    'tool': tool,
    'input': input,
    'always': always,
    if (alwaysSummary != null) 'alwaysSummary': alwaysSummary,
    if (expiresAt != null) 'expiresAt': expiresAt,
    if (pendingCount > 1) 'pendingCount': pendingCount,
  };
}

class AskedQuestion {
  const AskedQuestion({
    required this.question,
    required this.header,
    required this.multiSelect,
    required this.options,
  });

  final String question;
  final String header;
  final bool multiSelect;
  final List<({String label, String description})> options;
}

/// One session on a computer (ACP `SessionInfo` with Baya's meta).
class SessionSummary {
  final String sessionId;
  final String cwd;
  final String title;
  final DateTime? updatedAt;
  final String agent;
  final String agentName;

  /// A turn is running right now.
  final bool working;

  /// The agent process is up.
  final bool running;

  /// Why the agent could not start, when it could not.
  final String? error;

  /// Its herdr pane's agent status (idle, working, blocked, done), when the
  /// agent runs in a herdr pane on the computer.
  final String? paneStatus;

  /// The herdr workspace its pane sits in, by name.
  final String? paneWorkspace;

  /// Structured blocked reason from herdr-core (e.g. permission/question/auth).
  final String? blockedKind;
  final String? blockedMessage;

  /// The agent runs in a herdr pane: one process, its own TUI.
  bool get inPane => paneStatus != null;

  /// What its agent asks the phone through its hook, while it waits.
  final AgentQuestion? question;

  /// Sync fidelity tier reported by Host (`live`, `mirror`, or `terminal`).
  final String? syncLevel;

  /// The agent waits for an answer: in its TUI, or here through its hook.
  bool get waitingForAnswer => paneStatus == 'blocked' || question != null;

  const SessionSummary({
    required this.sessionId,
    required this.cwd,
    required this.title,
    required this.agent,
    required this.agentName,
    this.updatedAt,
    this.working = false,
    this.running = false,
    this.error,
    this.paneStatus,
    this.paneWorkspace,
    this.blockedKind,
    this.blockedMessage,
    this.question,
    this.syncLevel,
  });

  factory SessionSummary.fromJson(Json json) {
    final baya = bayaMeta(json);
    final cwd = _string(json['cwd']) ?? '';
    final agent = _string(baya['agent']) ?? '';
    final herdr = baya['herdr'];
    return SessionSummary(
      sessionId: _string(json['sessionId']) ?? '',
      cwd: cwd,
      title: _string(json['title']) ?? folderName(cwd),
      updatedAt: DateTime.tryParse(_string(json['updatedAt']) ?? ''),
      agent: agent,
      agentName: _string(baya['agentName']) ?? agent,
      working: baya['working'] == true,
      running: baya['running'] == true,
      error: _string(baya['error']),
      paneStatus: switch (herdr) {
        {'status': final String status} => status,
        _ => null,
      },
      paneWorkspace: switch (herdr) {
        {'workspace': final String workspace} when workspace.isNotEmpty =>
          workspace,
        _ => null,
      },
      blockedKind: switch (herdr) {
        {'kind': final String kind} when kind.isNotEmpty => kind,
        _ => null,
      },
      blockedMessage: switch (herdr) {
        {'message': final String message} when message.isNotEmpty => message,
        _ => null,
      },
      question: AgentQuestion.fromJson(baya['question']),
      syncLevel: _string(baya['syncLevel']),
    );
  }

  Json toJson() => {
    'sessionId': sessionId,
    'cwd': cwd,
    'title': title,
    if (updatedAt != null) 'updatedAt': updatedAt!.toIso8601String(),
    '_meta': {
      'baya': {
        'agent': agent,
        'agentName': agentName,
        'working': working,
        'running': running,
        if (error != null) 'error': error,
        if (syncLevel != null) 'syncLevel': syncLevel,
        if (paneStatus != null)
          'herdr': {
            'status': paneStatus,
            'workspace': ?paneWorkspace,
            'kind': ?blockedKind,
            'message': ?blockedMessage,
          },
      },
    },
  };

  SessionSummary copyWith({
    String? title,
    bool? working,
    bool? running,
    bool clearQuestion = false,
    bool clearBlocked = false,
  }) => SessionSummary(
    sessionId: sessionId,
    cwd: cwd,
    title: title ?? this.title,
    updatedAt: updatedAt,
    agent: agent,
    agentName: agentName,
    working: working ?? this.working,
    running: running ?? this.running,
    error: error,
    paneStatus: clearBlocked && paneStatus == 'blocked' ? 'idle' : paneStatus,
    paneWorkspace: paneWorkspace,
    blockedKind: clearBlocked ? null : blockedKind,
    blockedMessage: clearBlocked ? null : blockedMessage,
    question: clearQuestion ? null : question,
    syncLevel: syncLevel,
  );

  @override
  bool operator ==(Object other) =>
      other is SessionSummary &&
      other.sessionId == sessionId &&
      other.cwd == cwd &&
      other.title == title &&
      other.updatedAt == updatedAt &&
      other.agent == agent &&
      other.agentName == agentName &&
      other.paneStatus == paneStatus &&
      other.paneWorkspace == paneWorkspace &&
      other.blockedKind == blockedKind &&
      other.blockedMessage == blockedMessage &&
      other.question?.id == question?.id &&
      other.question?.pendingCount == question?.pendingCount &&
      other.syncLevel == syncLevel &&
      other.working == working &&
      other.running == running &&
      other.error == error;

  @override
  int get hashCode => Object.hash(
    sessionId,
    cwd,
    title,
    updatedAt,
    agent,
    agentName,
    paneStatus,
    paneWorkspace,
    blockedKind,
    blockedMessage,
    question?.id,
    question?.pendingCount,
    working,
    running,
    error,
  );
}

/// The last path segment of a folder, for either separator.
String folderName(String path) {
  final parts = path.split(RegExp(r'[\\/]')).where((p) => p.isNotEmpty);
  return parts.isEmpty ? path : parts.last;
}

/// What `session/new`, `session/load` and `session/resume` return.
class SessionSetup {
  final List<ConfigOption> configOptions;
  final SessionModes? modes;
  final String agentName;
  final bool acceptsImages;
  final bool working;

  const SessionSetup({
    this.configOptions = const [],
    this.modes,
    this.agentName = '',
    this.acceptsImages = false,
    this.working = false,
  });

  factory SessionSetup.fromJson(Json json) {
    final baya = bayaMeta(json);
    return SessionSetup(
      configOptions: ConfigOption.listFrom(json['configOptions']),
      modes: SessionModes.fromJson(json['modes']),
      agentName: _string(baya['agentName']) ?? '',
      acceptsImages: _map(baya['promptCapabilities'])['image'] == true,
      working: baya['working'] == true,
    );
  }
}

// ── Terminals, elicitation, sign-in ──────────────────────────────────────

/// A terminal an agent runs on the computer (`_baya/terminal`).
class TerminalSnapshot {
  final String terminalId;
  final String output;
  final bool truncated;

  /// Null while it runs.
  final int? exitCode;
  final String? signal;
  final bool exited;

  const TerminalSnapshot({
    required this.terminalId,
    required this.output,
    this.truncated = false,
    this.exitCode,
    this.signal,
    this.exited = false,
  });

  factory TerminalSnapshot.fromJson(Json json) {
    final exit = json['exitStatus'];
    final status = exit is Map ? exit.cast<String, dynamic>() : null;
    return TerminalSnapshot(
      terminalId: _string(json['terminalId']) ?? '',
      output: _string(json['output']) ?? '',
      truncated: json['truncated'] == true,
      exitCode: (status?['exitCode'] as num?)?.toInt(),
      signal: _string(status?['signal']),
      exited: status != null,
    );
  }
}

/// One of an agent's own conversations, not yet in Baya.
class AgentSessionInfo {
  final String sessionId;
  final String title;
  final DateTime? updatedAt;

  /// Where it ran, and which agent it belongs to: given when the computer
  /// lists every agent's conversations at once.
  final String cwd;
  final String agent;
  final String agentName;

  const AgentSessionInfo(
    this.sessionId,
    this.title, [
    this.updatedAt,
    this.cwd = '',
    this.agent = '',
    this.agentName = '',
  ]);

  factory AgentSessionInfo.fromJson(Json json) => AgentSessionInfo(
    _string(json['sessionId']) ?? '',
    _string(json['title']) ?? '',
    DateTime.tryParse(_string(json['updatedAt']) ?? ''),
    _string(json['cwd']) ?? '',
    _string(json['agent']) ?? '',
    _string(json['agentName']) ?? '',
  );
}
