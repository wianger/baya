part of 'acp.dart';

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
