// Folds ACP `session/update`s into the rows the chat shows. Pure: no I/O.

import 'package:app/acp/acp.dart';
import 'package:app/domain/session_state.dart';

class Transcript {
  final _rows = <ChatMessage>[];

  /// Prompts sent from this phone that the computer has not started yet.
  final _pending = <UserMsg>[];

  /// Terminal output by terminal id, attached to the tool calls showing it.
  final _terminals = <String, TerminalSnapshot>{};
  int _sequence = 0;

  /// Confirmed rows, then this phone's pending prompts.
  /// The same list until the transcript changes, so widgets can tell an
  /// unchanged transcript by identity.
  List<ChatMessage> get messages =>
      _messages ??= List.unmodifiable([..._rows, ..._pending]);
  List<ChatMessage>? _messages;

  bool get isEmpty => _rows.isEmpty && _pending.isEmpty;

  void clear() {
    _messages = null;
    _rows.clear();
    _terminals.clear();
    _confirmedHere.clear();
    _pendingSince.clear();
    _sequence = 0;
  }

  /// Folds an older page of `session/update`s and prepends them before the
  /// currently loaded rows while keeping existing row identities intact.
  void prependUpdates(List<SessionUpdate> olderUpdates) {
    if (olderUpdates.isEmpty) return;
    final prefix = Transcript();
    for (final update in olderUpdates) {
      prefix.apply(update);
    }
    prefix.settle();
    if (prefix._rows.isEmpty) return;
    _messages = null;
    // Give prepended generated ids a unique namespace so keys never collide.
    final tag = 'h${_sequence++}-';
    final shifted = <ChatMessage>[
      for (final row in prefix._rows)
        switch (row) {
          UserMsg() => UserMsg(
            id: '$tag${row.id}',
            text: row.text,
            status: row.status,
            images: row.images,
          ),
          AssistantMsg() => AssistantMsg(
            id: '$tag${row.id}',
            text: row.text,
            startup: row.startup,
          ),
          ThinkingMsg() => ThinkingMsg(
            id: '$tag${row.id}',
            text: row.text,
            complete: row.complete,
          ),
          _ => row,
        },
    ];
    _rows.insertAll(0, shifted);
  }

  /// Shows a prompt right away; its echo from the computer replaces it.
  void addPending(UserMsg message) {
    _messages = null;
    _pending.add(message);
    _pendingSince[message.id] = DateTime.now();
  }

  /// Prompts shown as sent before the computer echoed them: their echo,
  /// when it comes, is not shown a second time.
  final _confirmedHere = <String>{};

  /// When each pending prompt was added here, so a queue list sent before
  /// the computer heard of it doesn't count it as taken.
  final _pendingSince = <String, DateTime>{};

  /// The computer's queue: what waits to be taken, from this phone or typed
  /// at the computer. A prompt that left it was taken: shown as sent.
  void setQueue(List<({String id, String text})> queued) {
    _messages = null;
    final now = DateTime.now();
    for (final sent in _pending.toList()) {
      if (sent.status == UserMsgStatus.failed) continue;
      final waiting = queued.any(
        (q) => q.id == sent.id || _matchesPrompt(q.text, sent.text),
      );
      final since = _pendingSince[sent.id];
      final fresh =
          since != null && now.difference(since) < const Duration(seconds: 3);
      if (!waiting && !fresh) confirmPending(sent.id);
    }
    for (final q in queued) {
      final shown = _pending.any(
        (p) => p.id == q.id || _matchesPrompt(q.text, p.text),
      );
      if (!shown) {
        _pending.add(
          UserMsg(
            id: q.id,
            text: _stripImagePaths(q.text),
            status: UserMsgStatus.pending,
          ),
        );
      }
    }
  }

  /// Prompt [id] never reached the computer: it stays, marked failed, for
  /// the person to send again.
  void failPending(String id) {
    final at = _pending.indexWhere((m) => m.id == id);
    if (at < 0) return;
    _messages = null;
    _pending[at] = _pending[at].copyWith(status: UserMsgStatus.failed);
    _pendingSince.remove(id);
  }

  void dropPending(String id) {
    _messages = null;
    _pending.removeWhere((m) => m.id == id);
    _pendingSince.remove(id);
  }

  /// The computer took prompt [id]: no longer queued. Its echo may already
  /// be shown (then it just goes), or still to come in other words.
  void confirmPending(String id) {
    final sent = _pending.where((m) => m.id == id).firstOrNull;
    if (sent == null) return;
    _messages = null;
    _pending.remove(sent);
    _pendingSince.remove(id);
    final echoed = _rows.reversed
        .take(40)
        .whereType<UserMsg>()
        .any((m) => _matchesPrompt(m.text, sent.text));
    if (!echoed) {
      _rows.add(sent.copyWith(status: UserMsgStatus.confirmed));
      _confirmedHere.add(sent.id);
    }
  }

  /// Strips standalone Baya local image paths that the host appends when typing
  /// image attachments into a TUI so text matching works before/after echo.
  static final _bayaImagePathLine = RegExp(
    r'^\s*(?:[A-Za-z]:)?[^\s]*?(?:\.baya[\\/](?:tmp[\\/]images|uploads)[\\/][^\s]+\.(?:png|jpe?g|webp|gif|heic))\s*$',
    caseSensitive: false,
  );

  static String _stripImagePaths(String value) {
    final lines = value.split(RegExp(r'\r?\n'));
    final kept = [
      for (final line in lines)
        if (!_bayaImagePathLine.hasMatch(line)) line,
    ];
    return kept.join('\n').trim();
  }

  /// The same non-empty words, whatever the spacing and line breaks.
  /// Empty strings (e.g. image-only prompts) never match each other by text.
  static bool _same(String a, String b) {
    final left = a.replaceAll(RegExp(r'\s+'), ' ').trim();
    final right = b.replaceAll(RegExp(r'\s+'), ' ').trim();
    return left.isNotEmpty && left == right;
  }

  /// True when [haystack] contains [needle] after whitespace normalization
  /// (handles agents merging multiple queued prompts into a single user turn).
  static bool _contains(String haystack, String needle) {
    final h = haystack.replaceAll(RegExp(r'\s+'), ' ').trim();
    final n = needle.replaceAll(RegExp(r'\s+'), ' ').trim();
    return n.isNotEmpty && h.contains(n);
  }

  /// True when echoed/queued text [haystack] represents the same prompt as
  /// [needle] (exact, merged into a combined turn, or differing only by local
  /// Baya temp/upload image paths).
  static bool _matchesPrompt(String haystack, String needle) {
    if (_same(haystack, needle) || _contains(haystack, needle)) return true;
    final cleanH = _stripImagePaths(haystack);
    final cleanN = _stripImagePaths(needle);
    return _same(cleanH, cleanN) || _contains(cleanH, cleanN);
  }

  /// Ends a turn: nothing is still being written.
  void settle() {
    _messages = null;
    for (var i = 0; i < _rows.length; i++) {
      final row = _rows[i];
      if (row is ThinkingMsg && !row.complete) {
        _rows[i] = ThinkingMsg(id: row.id, text: row.text);
      }
    }
  }

  /// A terminal's latest output, shown on the tool call that runs it.
  void terminal(TerminalSnapshot snapshot) {
    _messages = null;
    _terminals[snapshot.terminalId] = snapshot;
    for (var i = 0; i < _rows.length; i++) {
      final row = _rows[i];
      if (row is ToolEvent && row.terminalIds.contains(snapshot.terminalId)) {
        _rows[i] = row.withTerminal(snapshot);
      }
    }
  }

  ToolEvent _withKnownTerminal(ToolEvent tool) {
    for (final id in tool.terminalIds) {
      final snapshot = _terminals[id];
      if (snapshot != null) return tool.withTerminal(snapshot);
    }
    return tool;
  }

  void apply(SessionUpdate update) {
    _messages = null;
    if (update is! MessageChunk || update.role != ChunkRole.thought) {
      _completeThinking();
    }
    switch (update) {
      case MessageChunk(
        :final role,
        :final content,
        :final messageId,
        :final startup,
      ):
        switch (role) {
          case ChunkRole.user:
            _userChunk(content, messageId);
          case ChunkRole.agent:
            if (content is ImageContent) {
              _rows.add(
                AgentImageMsg(
                  id: _nextId('image'),
                  image: MessageImage(
                    data: content.data,
                    mime: content.mimeType,
                  ),
                ),
              );
            } else {
              _agentChunk(content.displayText, messageId, startup: startup);
            }
          case ChunkRole.thought:
            _thoughtChunk(content.displayText, messageId);
        }
      case ToolCallUpdate(:final patch):
        final index = _rows.lastIndexWhere(
          (row) => row is ToolEvent && row.toolCallId == patch.id,
        );
        if (index >= 0) {
          _rows[index] = _withKnownTerminal(
            (_rows[index] as ToolEvent).apply(patch),
          );
        } else {
          _rows.add(
            _withKnownTerminal(
              ToolEvent(
                id: 'tool-${patch.id}',
                toolCallId: patch.id,
              ).apply(patch),
            ),
          );
        }
      case PlanUpdate(:final entries):
        final index = _indexInTurn((row) => row is PlanMsg);
        final plan = PlanMsg(
          id: index >= 0 ? _rows[index].id : _nextId('plan'),
          entries: entries,
        );
        if (index >= 0) {
          _rows[index] = plan;
        } else {
          _rows.add(plan);
        }
      case NoticeUpdate(:final severity, :final title):
        _rows.add(
          NoticeMsg(id: _nextId('notice'), severity: severity, text: title),
        );
      case CompactionUpdate(:final id, :final status, :final summary):
        final index = _compaction(id);
        final previous = index >= 0 ? _rows[index] as CompactionMsg : null;
        final row = CompactionMsg(
          id: 'compaction-$id',
          summary: summary ?? previous?.summary ?? '',
          done: status != 'in_progress',
        );
        if (index >= 0) {
          _rows[index] = row;
        } else {
          _rows.add(row);
        }
      case CompactionSummaryChunk(:final id, :final text):
        final index = _compaction(id);
        if (index >= 0) {
          final previous = _rows[index] as CompactionMsg;
          _rows[index] = CompactionMsg(
            id: previous.id,
            summary: previous.summary + text,
            done: previous.done,
          );
        } else {
          _rows.add(CompactionMsg(id: 'compaction-$id', summary: text));
        }
      case CommandsUpdate() ||
          ModeUpdate() ||
          ConfigUpdate() ||
          SessionInfoChanged() ||
          UsageUpdate() ||
          QueueUpdate() ||
          UnknownUpdate():
        break;
    }
  }

  void _userChunk(ContentBlock content, String? messageId) {
    final image = content is ImageContent
        ? MessageImage(data: content.data, mime: content.mimeType)
        : null;
    final text = content.displayText;
    if (messageId != null) {
      final existingIdx = _rows.lastIndexWhere(
        (r) => r is UserMsg && r.id == messageId,
      );
      if (existingIdx >= 0) {
        final existing = _rows[existingIdx] as UserMsg;
        final nextText = text.isEmpty || text == existing.text
            ? existing.text
            : text.startsWith(existing.text)
            ? text
            : existing.text + text;
        _rows[existingIdx] = existing.copyWith(
          text: nextText,
          images: image == null || existing.images.contains(image)
              ? null
              : [...existing.images, image],
        );
        return;
      }
    }
    // An agent's own record names no phone id: its echo of a queued
    // prompt is known by its words (including merged turns or image paths).
    final matchedPending = <UserMsg>[
      for (final m in _pending)
        if ((messageId != null && m.id == messageId) ||
            (text.isNotEmpty && _matchesPrompt(text, m.text)) ||
            (image != null && m.images.contains(image)))
          m,
    ];
    final byText = matchedPending.firstOrNull;
    if (byText == null) {
      final windowStart = (_rows.length - 40).clamp(0, _rows.length);
      final matchedEarlyIdx = <int>[];
      for (var i = windowStart; i < _rows.length; i++) {
        final row = _rows[i];
        if (row is UserMsg &&
            _confirmedHere.contains(row.id) &&
            ((text.isNotEmpty && _matchesPrompt(text, row.text)) ||
                (image != null && row.images.contains(image)))) {
          matchedEarlyIdx.add(i);
        }
      }
      if (matchedEarlyIdx.isNotEmpty) {
        final keepIdx = matchedEarlyIdx.first;
        final kept = _rows[keepIdx] as UserMsg;
        final mergedImages = <MessageImage>[...kept.images];
        for (final idx in matchedEarlyIdx.skip(1)) {
          final extra = _rows[idx] as UserMsg;
          for (final img in extra.images) {
            if (!mergedImages.contains(img)) mergedImages.add(img);
          }
        }
        if (image != null && !mergedImages.contains(image)) {
          mergedImages.add(image);
        }
        final nextId = messageId ?? kept.id;
        final nextText = text.isNotEmpty ? _stripImagePaths(text) : kept.text;
        _rows[keepIdx] = UserMsg(
          id: nextId,
          text: nextText.isNotEmpty ? nextText : kept.text,
          images: mergedImages,
        );
        for (final idx in matchedEarlyIdx.reversed) {
          final row = _rows[idx] as UserMsg;
          _confirmedHere.remove(row.id);
          if (idx != keepIdx) _rows.removeAt(idx);
        }
        return;
      }
    }
    final id = messageId ?? byText?.id ?? _nextId('user');
    final carriedImages = <MessageImage>[];
    for (final m in matchedPending) {
      for (final img in m.images) {
        if (!carriedImages.contains(img)) carriedImages.add(img);
      }
    }
    if (image != null && !carriedImages.contains(image)) {
      carriedImages.add(image);
    }
    // Clear matched pending prompts (id, text, merged text, or image match).
    final matchedIds = {for (final m in matchedPending) m.id};
    _pending.removeWhere(
      (m) =>
          m.id == id ||
          matchedIds.contains(m.id) ||
          (text.isNotEmpty && _matchesPrompt(text, m.text)),
    );
    for (final removedId in matchedIds) {
      _pendingSince.remove(removedId);
    }
    _pendingSince.remove(id);
    _rows.add(
      UserMsg(
        id: id,
        text: text,
        // Its photos as sent here, when the echo leaves them out (a pane
        // agent's record names their files) or brings them after the words.
        images: carriedImages,
      ),
    );
  }

  void _agentChunk(String text, String? messageId, {bool startup = false}) {
    if (messageId != null) {
      final existingIdx = _rows.lastIndexWhere(
        (r) => r is AssistantMsg && r.id == messageId && r.startup == startup,
      );
      if (existingIdx >= 0) {
        if (text.isEmpty) return;
        final existing = _rows[existingIdx] as AssistantMsg;
        if (text == existing.text ||
            (text.length >= 24 && existing.text.endsWith(text))) {
          return;
        }
        final nextText = text.startsWith(existing.text)
            ? text
            : existing.text + text;
        _rows[existingIdx] = AssistantMsg(
          id: existing.id,
          text: nextText,
          startup: startup,
        );
        return;
      }
    } else {
      final last = _rows.lastOrNull;
      if (last is AssistantMsg && last.startup == startup) {
        _rows[_rows.length - 1] = AssistantMsg(
          id: last.id,
          text: last.text + text,
          startup: startup,
        );
        return;
      }
    }
    if (text.isEmpty) return;
    _rows.add(
      AssistantMsg(
        id: messageId ?? _nextId('agent'),
        text: text,
        startup: startup,
      ),
    );
  }

  void _thoughtChunk(String text, String? messageId) {
    if (messageId != null) {
      final existingIdx = _rows.lastIndexWhere(
        (r) => r is ThinkingMsg && r.id == messageId,
      );
      if (existingIdx >= 0) {
        if (text.isEmpty) return;
        final existing = _rows[existingIdx] as ThinkingMsg;
        if (text == existing.text ||
            (text.length >= 24 && existing.text.endsWith(text))) {
          return;
        }
        final nextText = text.startsWith(existing.text)
            ? text
            : existing.text + text;
        _rows[existingIdx] = ThinkingMsg(
          id: existing.id,
          text: nextText,
          complete: existing.complete,
        );
        return;
      }
    } else {
      final last = _rows.lastOrNull;
      if (last is ThinkingMsg) {
        _rows[_rows.length - 1] = ThinkingMsg(
          id: last.id,
          text: last.text + text,
          complete: false,
        );
        return;
      }
    }
    if (text.isEmpty) return;
    _rows.add(
      ThinkingMsg(
        id: messageId ?? _nextId('thought'),
        text: text,
        complete: false,
      ),
    );
  }

  void _completeThinking() {
    final last = _rows.lastOrNull;
    if (last is ThinkingMsg && !last.complete) {
      _rows[_rows.length - 1] = ThinkingMsg(id: last.id, text: last.text);
    }
  }

  /// Index of the last row matching [test] since the latest user message.
  int _indexInTurn(bool Function(ChatMessage row) test) {
    for (var i = _rows.length - 1; i >= 0; i--) {
      final row = _rows[i];
      if (row is UserMsg) return -1;
      if (test(row)) return i;
    }
    return -1;
  }

  int _compaction(String id) => _rows.lastIndexWhere(
    (row) => row is CompactionMsg && row.id == 'compaction-$id',
  );

  String _nextId(String kind) => '$kind-${_sequence++}';
}
