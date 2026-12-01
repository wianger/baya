// A conversation as the chat renders it, folded from ACP `session/update`s.
// Lives in domain/ → no Flutter, no network, no storage.

import 'package:app/acp/acp.dart';

sealed class ChatMessage {
  final String id;
  const ChatMessage({required this.id});
}

/// `pending` = sent, not yet started by the agent (it may be queued behind a
/// running turn); `confirmed` = the computer recorded it.
enum UserMsgStatus {
  pending,
  confirmed,

  /// It never reached the computer: the person may send it again.
  failed,

  /// The connection closed before this phone could confirm delivery.
  unconfirmed,
}

/// An image attached to a user message, base64 without a data-URI prefix.
class MessageImage {
  final String data;
  final String mime;

  const MessageImage({required this.data, required this.mime});

  @override
  bool operator ==(Object other) =>
      other is MessageImage && other.data == data && other.mime == mime;

  @override
  int get hashCode => Object.hash(data, mime);
}

/// A draft that quotes words to ask about: added to the composer, not
/// put in place of what is there.
const askDraftId = 'ask';

bool _sameImages(List<MessageImage> a, List<MessageImage> b) {
  if (a.length != b.length) return false;
  for (var i = 0; i < a.length; i++) {
    if (a[i] != b[i]) return false;
  }
  return true;
}

class UserMsg extends ChatMessage {
  final String text;
  final UserMsgStatus status;

  /// The photos sent with it, in order.
  final List<MessageImage> images;

  const UserMsg({
    required super.id,
    required this.text,
    this.status = UserMsgStatus.confirmed,
    this.images = const [],
  });

  UserMsg copyWith({
    String? text,
    UserMsgStatus? status,
    List<MessageImage>? images,
  }) => UserMsg(
    id: id,
    text: text ?? this.text,
    status: status ?? this.status,
    images: images ?? this.images,
  );

  @override
  bool operator ==(Object other) =>
      other is UserMsg &&
      other.id == id &&
      other.text == text &&
      other.status == status &&
      _sameImages(other.images, images);

  @override
  int get hashCode => Object.hash(id, text, status, Object.hashAll(images));
}

class AssistantMsg extends ChatMessage {
  final String text;

  /// Startup chatter (version, loaded skills), not a reply.
  final bool startup;
  const AssistantMsg({
    required super.id,
    required this.text,
    this.startup = false,
  });

  @override
  bool operator ==(Object other) =>
      other is AssistantMsg &&
      other.id == id &&
      other.text == text &&
      other.startup == startup;

  @override
  int get hashCode => Object.hash(id, text, startup);
}

/// The agent's visible reasoning, separate from its reply.
class ThinkingMsg extends ChatMessage {
  final String text;
  final bool complete;
  const ThinkingMsg({required super.id, this.text = '', this.complete = true});

  @override
  bool operator ==(Object other) =>
      other is ThinkingMsg &&
      other.id == id &&
      other.text == text &&
      other.complete == complete;

  @override
  int get hashCode => Object.hash(id, text, complete);
}

enum ToolEventStatus { pending, running, completed, failed }

/// One tool call, in its latest state.
class ToolEvent extends ChatMessage {
  final String toolCallId;
  final String title;
  final ToolKind kind;
  final ToolEventStatus status;
  final List<ToolCallContent> content;
  final List<ToolLocation> locations;
  final Object? rawInput;
  final Object? rawOutput;

  /// The live terminal this call runs, when it runs one.
  final TerminalSnapshot? terminal;

  const ToolEvent({
    required super.id,
    required this.toolCallId,
    this.title = '',
    this.kind = ToolKind.other,
    this.status = ToolEventStatus.pending,
    this.content = const [],
    this.locations = const [],
    this.rawInput,
    this.rawOutput,
    this.terminal,
  });

  /// Terminal ids this call shows.
  Iterable<String> get terminalIds =>
      content.whereType<ToolCallTerminal>().map((item) => item.terminalId);

  /// Applies an ACP patch: absent fields keep their value.
  ToolEvent apply(ToolCallPatch patch) => ToolEvent(
    id: id,
    toolCallId: toolCallId,
    title: patch.title ?? title,
    kind: patch.kind ?? kind,
    status: patch.status == null ? status : statusOf(patch.status!),
    content: patch.content ?? content,
    locations: patch.locations ?? locations,
    rawInput: patch.rawInput ?? rawInput,
    rawOutput: patch.rawOutput ?? rawOutput,
    terminal: terminal,
  );

  ToolEvent withTerminal(TerminalSnapshot snapshot) => ToolEvent(
    id: id,
    toolCallId: toolCallId,
    title: title,
    kind: kind,
    status: status,
    content: content,
    locations: locations,
    rawInput: rawInput,
    rawOutput: rawOutput,
    terminal: snapshot,
  );

  static ToolEventStatus statusOf(ToolStatus status) => switch (status) {
    ToolStatus.pending => ToolEventStatus.pending,
    ToolStatus.inProgress => ToolEventStatus.running,
    ToolStatus.completed => ToolEventStatus.completed,
    ToolStatus.failed => ToolEventStatus.failed,
  };

  // Tool events are replaced, never mutated: identity is enough to tell
  // whether a row changed.
}

/// The agent's current to-do list for this turn.
class PlanMsg extends ChatMessage {
  final List<PlanEntry> entries;
  const PlanMsg({required super.id, required this.entries});
}

/// Something the agent or Baya wants the user to know (`notice`).
class NoticeMsg extends ChatMessage {
  /// `info`, `warning` or `error`.
  final String severity;
  final String text;
  const NoticeMsg({
    required super.id,
    required this.severity,
    required this.text,
  });
}

/// An image the agent showed.
class AgentImageMsg extends ChatMessage {
  final MessageImage image;
  const AgentImageMsg({required super.id, required this.image});
}

/// A context compaction, with the agent's summary once it has one.
class CompactionMsg extends ChatMessage {
  final String summary;
  final bool done;
  const CompactionMsg({
    required super.id,
    this.summary = '',
    this.done = false,
  });
}
