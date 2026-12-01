// The slice of ACP v1 (agentclientprotocol.com) the phone reads and writes,
// plus Baya's `_meta.baya` additions. Unknown variants parse to `Unknown…`
// values so a newer agent never breaks the app.

import 'package:app/acp/json_rpc.dart';

part 'acp_session.dart';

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
