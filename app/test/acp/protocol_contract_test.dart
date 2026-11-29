import 'dart:convert';
import 'dart:io';

import 'package:app/acp/acp.dart';
import 'package:app/domain/session_state.dart';
import 'package:app/domain/transcript.dart';
import 'package:flutter_test/flutter_test.dart';

Map<String, dynamic> _loadContract() {
  for (final path in [
    '../.orchestration/contracts/acp_protocol_contract.json',
    '.orchestration/contracts/acp_protocol_contract.json',
  ]) {
    final file = File(path);
    if (file.existsSync()) {
      return jsonDecode(file.readAsStringSync()) as Map<String, dynamic>;
    }
  }
  fail('Could not locate .orchestration/contracts/acp_protocol_contract.json');
}

void main() {
  final contract = _loadContract();

  test('protocolVersion matches the shared Host↔App contract', () {
    expect(protocolVersion, contract['protocolVersion']);
  });

  test('golden sessionInfo parses cleanly into SessionSummary', () {
    final golden = (contract['golden'] as Map).cast<String, dynamic>();
    final info = (golden['sessionInfo'] as Map).cast<String, dynamic>();
    final summary = SessionSummary.fromJson(info);

    expect(summary.sessionId, 'herdr-pane-1');
    expect(summary.cwd, '/home/me/baya');
    expect(summary.title, 'Fix contract drift');
    expect(summary.agent, 'claude');
    expect(summary.agentName, 'Claude Code');
    expect(summary.working, isTrue);
    expect(summary.running, isTrue);
    expect(summary.inPane, isTrue);
    expect(summary.paneStatus, 'working');
    expect(summary.paneWorkspace, 'main');
  });

  test('every golden session/update variant parses without UnknownUpdate', () {
    final golden = (contract['golden'] as Map).cast<String, dynamic>();
    final updates = (golden['updates'] as List).cast<Map<String, dynamic>>();
    final transcript = Transcript();

    for (final raw in updates) {
      final parsed = SessionUpdate.fromJson(raw);
      expect(
        parsed,
        isNot(isA<UnknownUpdate>()),
        reason: 'Unhandled sessionUpdate: ${raw['sessionUpdate']}',
      );
      transcript.apply(parsed);
    }

    expect(
      transcript.messages.whereType<UserMsg>().single.text,
      'Inspect the protocol',
    );
    expect(
      transcript.messages.whereType<ThinkingMsg>().single.text,
      'Checking wire payloads...',
    );
    expect(
      transcript.messages.whereType<ToolEvent>().single.status,
      ToolEventStatus.completed,
    );
    expect(
      transcript.messages.whereType<AssistantMsg>().single.text,
      'Everything matches.',
    );
    expect(
      transcript.messages.whereType<PlanMsg>().single.entries,
      hasLength(2),
    );
  });
}
