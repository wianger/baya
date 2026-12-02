// One paired computer, kept connected while the app runs.
//
// To the phone the computer is a single ACP agent: `initialize`, then
// `session/list` and live `_baya/session_changed` pushes keep [sessions]
// current; `session/update` and permission questions are routed to whoever
// has the session open.

import 'dart:async';

import 'package:app/acp/acp.dart';
import 'package:app/acp/json_rpc.dart';
import 'package:app/data/device/device_name.dart';
import 'package:app/data/hosts/transcript_cache.dart';
import 'package:app/data/preferences/preferences.dart';
import 'package:app/data/transport/host_socket.dart';
import 'package:app/data/transport/network_monitor.dart';
import 'package:app/data/transport/noise.dart' show DataFrame;
import 'package:app/data/transport/quic_socket.dart';
import 'package:app/data/transport/stun.dart';
import 'package:app/l10n/l10n.dart';
import 'package:app/pairing/storage.dart';
import 'package:cryptography/cryptography.dart';
import 'package:flutter/foundation.dart';

enum HostStatus {
  /// Trying to reach the computer.
  connecting,

  /// Connected and initialized.
  online,

  /// Unreachable; retrying with backoff.
  offline,

  /// The computer no longer knows this phone. Retrying cannot help.
  unpaired,
}

/// A `session/update` for one of this computer's sessions.
class SessionEvent {
  final String sessionId;
  final SessionUpdate update;

  /// Its number among the session's live notifications; null in a replay.
  final int? seq;

  /// Raw JSON payload for optional local transcript disk caching.
  final Json? raw;
  const SessionEvent(this.sessionId, this.update, [this.seq, this.raw]);
}

/// Terminal output for one of this computer's sessions.
class TerminalEvent {
  final String sessionId;
  final TerminalSnapshot snapshot;
  final int? seq;
  const TerminalEvent(this.sessionId, this.snapshot, [this.seq]);
}

typedef IdentityLoader = Future<SimpleKeyPair> Function();

typedef P2pPunchFactory = Future<HostSocket?> Function({
  required Future<String?> Function(PublicUdpEndpoint localPublic) signalPunch,
  required String hostKey,
  required SimpleKeyPair identity,
});

const _retryDelays = [1, 2, 5, 10, 20, 30];
const _callTimeout = Duration(seconds: 30);

class HostConnection extends ChangeNotifier {
  HostConnection({
    required this._host,
    required this._connect,
    required this._identity,
    this._cache,
    this._prefs,
    this.onRevoked,
    P2pPunchFactory? punchConnect,
    this.p2pUpgradeDelay = const Duration(milliseconds: 1500),
  }) : _punchConnect = punchConnect ?? QuicHostSocket.connectWithPunch;

  PeerRecord _host;
  final HostSocketFactory _connect;
  final IdentityLoader _identity;
  final PairingStorage? _cache;
  final Preferences? _prefs;
  final VoidCallback? onRevoked;
  final P2pPunchFactory _punchConnect;
  final Duration p2pUpgradeDelay;

  HostSocket? _socket;
  JsonRpcPeer? _peer;
  Timer? _retry;
  Timer? _p2pTimer;
  StreamSubscription<String>? _networkSub;
  String? _lastNetwork;
  bool _migrating = false;
  bool _p2pUpgrading = false;
  int _attempt = 0;
  bool _stopped = false;
  bool _opening = false;
  bool _disposed = false;
  final Map<String, int> _sessionRefs = {};

  HostStatus _status = HostStatus.connecting;
  String? _error;
  HostIntro? _intro;
  List<SessionSummary> _sessions = const [];
  List<String> _workspaces = const [];

  /// Open questions (PermissionRequest or ElicitationRequest) by request id.

  final _updates = StreamController<SessionEvent>.broadcast();
  final _terminals = StreamController<TerminalEvent>.broadcast();
  final _online = StreamController<void>.broadcast();
  final _data = StreamController<DataFrame>.broadcast();
  final _transfers =
      StreamController<({String method, Json params})>.broadcast();
  final _terminalNews =
      StreamController<({String method, Json params})>.broadcast();
  final _screenEnded = StreamController<Json>.broadcast();

  /// File bytes the computer streams to this phone.
  Stream<DataFrame> get data => _data.stream;

  /// `_baya/stream_end` and `_baya/upload_progress`, for file transfers.
  Stream<({String method, Json params})> get transferEvents =>
      _transfers.stream;

  /// `_baya/terminals_changed` and `_baya/terminal_closed`: news of the
  /// computer's herdr-core terminals.
  Stream<({String method, Json params})> get terminalNews =>
      _terminalNews.stream;

  /// `_baya/screen_ended`: a remote-control session the computer closed.
  Stream<Json> get screenEnded => _screenEnded.stream;

  /// File bytes for the computer; fails when it is not connected.
  Future<void> sendData(int stream, int offset, List<int> bytes) {
    final socket = _socket;
    if (socket == null || _status != HostStatus.online) {
      return Future.error(RpcClosed(_offlineMessage));
    }
    return socket.sendData(stream, offset, bytes);
  }

  PeerRecord get host => _host;
  String get key => _host.remoteEpk;
  HostStatus get status => _status;
  bool get isOnline => _status == HostStatus.online;

  /// True when the active transport negotiated post-quantum hybrid `Noise_IKpq`.
  bool get isPostQuantum => _socket?.postQuantum ?? false;

  /// True when the active transport negotiated per-frame raw deflate compression.
  bool get isCompressed => _socket?.compressed ?? false;

  /// True when the active transport is using multi-stream BayaQUIC UDP.
  bool get isQuic => _socket?.isQuic ?? false;

  /// True when the current connection resumed in 0-RTT.
  bool get isZeroRtt => _socket?.isZeroRtt ?? false;

  /// True when UDP traffic is flowing through a zero-trust stateless relay.
  bool get isRelayed => _socket?.isRelayed ?? false;

  /// Active reachability URL currently carrying traffic, if connected.
  String? get activeEndpoint => _socket?.activeEndpoint ?? _host.endpoint;

  /// Last measured round-trip latency in milliseconds, if probed.
  int? get rttMs => _rttMs;
  int? _rttMs;

  /// Human-readable route class inferred from [activeEndpoint].
  String get routeKind {
    final raw = (activeEndpoint ?? '').toLowerCase();
    final zeroRttSuffix = isZeroRtt ? ' · 0-RTT' : '';
    if (isRelayed || raw.startsWith('baya-relay://')) {
      return 'QUIC · Relay$zeroRttSuffix';
    }
    final quicPrefix = isQuic || raw.startsWith('quic://') ? 'QUIC · ' : '';
    if (raw.contains('.ts.net') || raw.contains('100.')) {
      return '${quicPrefix}Tailnet$zeroRttSuffix';
    }
    if (raw.contains('trycloudflare.com') || raw.contains('ngrok')) {
      return 'Tunnel';
    }
    if (raw.contains('192.168.') ||
        raw.contains('10.') ||
        raw.contains('172.') ||
        raw.contains('127.0.0.1') ||
        raw.contains('localhost')) {
      return '${quicPrefix}LAN$zeroRttSuffix';
    }
    return '${quicPrefix}Direct$zeroRttSuffix';
  }

  /// Measures round-trip latency via `_baya/ping` (Priority 0).
  Future<int?> measureRtt() async {
    if (!isOnline) return null;
    final sw = Stopwatch()..start();
    try {
      await call('_baya/ping', const {}, const Duration(seconds: 5));
      sw.stop();
      _rttMs = sw.elapsedMilliseconds.clamp(1, 60000);
      _notify();
      return _rttMs;
    } catch (_) {
      return _rttMs;
    }
  }

  /// Why the last attempt failed, in words for the user.
  String? get error => _error;
  HostIntro? get intro => _intro;
  List<AgentInfo> get agents => _intro?.agents ?? const [];
  List<SessionSummary> get sessions => _sessions;
  List<String> get workspaces => _workspaces;

  /// [sessions] is the computer's current list: listed since it last
  /// connected, and kept up to date since. Cached or stale otherwise.
  bool get sessionsLive => _sessionsLive;
  bool _sessionsLive = false;

  Stream<SessionEvent> get updates => _updates.stream;
  Stream<TerminalEvent> get terminals => _terminals.stream;

  /// Fires each time the connection (re)comes up.
  Stream<void> get onOnline => _online.stream;

  SessionSummary? session(String sessionId) =>
      _sessions.where((s) => s.sessionId == sessionId).firstOrNull;

  /// The peer record changed (renamed); the connection is unaffected.
  void updateHost(PeerRecord host) {
    _host = host;
    _notify();
  }

  /// Tracks an active controller viewing [sessionId] so an exiting route's
  /// `dispose()` (e.g. after a transition animation) does not send
  /// `session/close` while another controller is already subscribed.
  void retainSession(String sessionId) {
    _sessionRefs[sessionId] = (_sessionRefs[sessionId] ?? 0) + 1;
  }

  /// Releases one controller reference for [sessionId], sending
  /// `session/close` only once no controller remains attached.
  void releaseSession(String sessionId) {
    final next = (_sessionRefs[sessionId] ?? 0) - 1;
    if (next > 0) {
      _sessionRefs[sessionId] = next;
      return;
    }
    _sessionRefs.remove(sessionId);
    if (isOnline) {
      unawaited(
        call('session/close', {
          'sessionId': sessionId,
        }).then((_) {}, onError: (_) {}),
      );
    }
  }

  Future<void> start() async {
    _stopped = false;
    final cached = await _cache?.loadSessions(key) ?? const [];
    if (_stopped || _disposed) return;
    if (_sessions.isEmpty && cached.isNotEmpty) {
      // Nothing is live until the computer says so.
      _sessions = [
        for (final s in cached)
          s.copyWith(
            working: false,
            running: false,
            clearQuestion: true,
            clearBlocked: true,
          ),
      ];
      _notify();
    }
    _networkSub ??= NetworkMonitor.changes.listen(_onNetworkChange);
    unawaited(_open());
  }

  void _onNetworkChange(String kind) {
    if (_stopped || _disposed) return;
    final prev = _lastNetwork;
    _lastNetwork = kind;
    if (kind == 'lost') return;
    if (_status == HostStatus.offline) {
      reconnectNow();
      return;
    }
    if (prev != null && prev != kind && _status == HostStatus.online) {
      unawaited(migrateNetwork());
    }
  }

  /// Pre-warms a fresh `Noise_IKpq` socket across all candidate paths on the
  /// new network interface (e.g. Wi-Fi -> 5G) and atomically hot-swaps the
  /// transport without dropping sessions or flashing offline.
  ///
  /// When the active link is BayaQUIC, first attempts true in-place QUIC
  /// connection migration (rebinding UDP while preserving `connId`, cipher keys,
  /// and streams via `PATH_CHALLENGE`/`PATH_RESPONSE`).
  Future<void> migrateNetwork() async {
    if (_stopped ||
        _disposed ||
        _migrating ||
        _opening ||
        _status != HostStatus.online) {
      return;
    }
    _migrating = true;
    HostSocket? nextSocket;
    try {
      final current = _socket;
      if (current != null && await current.migratePath()) {
        if (!_stopped && !_disposed && _socket == current) {
          _notify();
          unawaited(measureRtt());
          return;
        }
      }
      nextSocket = await _connectBest(_host.allEndpoints);
      if (_stopped || _disposed) {
        await nextSocket.close();
        return;
      }
      await _hotSwapSocket(nextSocket, 'Migrated network interface.');
    } catch (_) {
      if (nextSocket != null && _socket != nextSocket) {
        unawaited(nextSocket.close());
      }
    } finally {
      _migrating = false;
    }
  }

  Future<void> _hotSwapSocket(HostSocket nextSocket, String oldReason) async {
    final nextPeer = JsonRpcPeer(
      write: nextSocket.send,
      onRequest: _onRequest,
      onNotification: _onNotification,
    );
    final nextSub = nextSocket.messages.listen(nextPeer.receive);
    final nextFrames = nextSocket.data.listen((frame) {
      if (!_data.isClosed) _data.add(frame);
    });
    final boundSocket = nextSocket;
    unawaited(
      boundSocket.closed.then((closed) async {
        await nextSub.cancel();
        await nextFrames.cancel();
        _closed(boundSocket, closed);
      }),
    );
    final device = knownDeviceName;
    final intro = await nextPeer
        .call('initialize', {
          'protocolVersion': protocolVersion,
          'clientCapabilities': {
            'fs': {'readTextFile': false, 'writeTextFile': false},
            'terminal': false,
          },
          'clientInfo': {'name': 'baya-android', 'title': 'Baya'},
          if (device != null)
            '_meta': {
              'baya': {'device': device},
            },
        })
        .timeout(const Duration(seconds: 12));
    if (_stopped || _disposed) {
      await nextSocket.close();
      return;
    }
    // Atomic hot-swap: detach the old socket before closing it so `_closed`
    // ignores it and never flashes offline.
    final oldSocket = _socket;
    final oldPeer = _peer;
    _socket = nextSocket;
    _peer = nextPeer;
    _intro = HostIntro.fromJson(intro);
    _absorbEndpoints(intro);
    _notify();
    if (!_online.isClosed) _online.add(null);
    unawaited(measureRtt());
    oldPeer?.close(RpcClosed(oldReason));
    if (oldSocket != null) unawaited(oldSocket.close());
  }

  void _scheduleP2pUpgrade(HostSocket baseSocket) {
    _p2pTimer?.cancel();
    _p2pTimer = null;
    if ((_prefs?.connectionMode ?? 'auto') == 'relay') return;
    if (baseSocket.isQuic && !baseSocket.isRelayed) return;
    _p2pTimer = Timer(p2pUpgradeDelay, () {
      unawaited(_attemptP2pUpgrade(baseSocket));
    });
  }

  /// Coordinates STUN reflexive discovery + `_baya/p2p_punch` signaling over
  /// the active Relay/WebSocket/Tunnel path to automatically upgrade to a
  /// zero-relay direct BayaQUIC UDP link.
  Future<bool> _attemptP2pUpgrade(HostSocket baseSocket) async {
    if (_stopped ||
        _disposed ||
        _migrating ||
        _p2pUpgrading ||
        _socket != baseSocket ||
        _status != HostStatus.online) {
      return false;
    }
    if ((_prefs?.connectionMode ?? 'auto') == 'relay') return false;
    _p2pUpgrading = true;
    HostSocket? punched;
    try {
      final identity = await _identity();
      punched = await _punchConnect(
        signalPunch: (localPublic) async {
          if (_socket != baseSocket || _status != HostStatus.online) {
            return null;
          }
          try {
            final reply = await call('_baya/p2p_punch', {
              'address': localPublic.address,
              'port': localPublic.port,
            }, const Duration(seconds: 6));
            final ep = reply['endpoint'];
            return ep is String && ep.isNotEmpty ? ep : null;
          } catch (_) {
            return null;
          }
        },
        hostKey: _host.remoteEpk,
        identity: identity,
      );
      if (punched == null ||
          _stopped ||
          _disposed ||
          _socket != baseSocket ||
          _status != HostStatus.online) {
        if (punched != null) unawaited(punched.close());
        return false;
      }
      await _hotSwapSocket(punched, 'Upgraded to direct P2P QUIC.');
      return true;
    } catch (_) {
      if (punched != null && _socket != punched) {
        unawaited(punched.close());
      }
      return false;
    } finally {
      _p2pUpgrading = false;
    }
  }

  /// Retry right away (app came to the foreground, user pulled to refresh).
  void reconnectNow() {
    if (_stopped ||
        _status == HostStatus.online ||
        _status == HostStatus.unpaired) {
      return;
    }
    _retry?.cancel();
    _attempt = 0;
    unawaited(_open());
  }

  // ── requests ────────────────────────────────────────────────────────────

  /// A request to the computer; fails fast when it is not connected.
  Future<Json> call(
    String method, [
    Json params = const {},
    Duration? timeout,
  ]) {
    final peer = _peer;
    if (peer == null || _status != HostStatus.online) {
      return Future.error(RpcClosed(_offlineMessage));
    }
    return peer.call(
      method,
      params,
      timeout == Duration.zero ? null : (timeout ?? _callTimeout),
    );
  }

  void notify(String method, [Json params = const {}]) =>
      _peer?.notify(method, params);

  Future<List<SessionSummary>> refreshSessions() async {
    final result = await call('session/list');
    if (_status == HostStatus.unpaired) return _sessions;
    final workspacesChanged = _replaceWorkspaces(
      bayaMeta(result)['workspaces'],
    );
    _setSessions([
      for (final item in (result['sessions'] as List? ?? const []))
        if (item is Map) SessionSummary.fromJson(item.cast<String, dynamic>()),
    ]);
    if (workspacesChanged) _notify();
    return _sessions;
  }

  bool _replaceWorkspaces(Object? raw) {
    final next = raw is List
        ? raw.whereType<String>().where((name) => name.isNotEmpty).toList()
        : const <String>[];
    if (listEquals(next, _workspaces)) return false;
    _workspaces = List.unmodifiable(next);
    return true;
  }

  // ── connection ──────────────────────────────────────────────────────────

  String get _offlineMessage => _status == HostStatus.unpaired
      ? appL10n.pairingRevoked
      : appL10n.hostOffline(_host.label);

  /// Tiered Happy-Eyeballs racing across all candidate endpoints:
  ///   Tier 0 (0ms): LAN / Tailnet BayaQUIC UDP direct
  ///   Tier 1 (150ms): Public STUN BayaQUIC UDP / hole-punch
  ///   Tier 2 (350ms): Zero-trust stateless UDP relay (`baya-relay://`)
  ///   Tier 3 (450ms): Tailnet HTTPS / LAN WebSocket / Tunnel fallback
  /// Respects `Preferences.connectionMode` (`auto` | `direct` | `relay`).
  Future<HostSocket> _connectBest(List<String> rawCandidates) async {
    final identity = await _identity();
    final mode = _prefs?.connectionMode ?? 'auto';
    final globalRelay = _normalizeRelay(_prefs?.relayUrl);
    final seen = <String>{};
    final pool = <String>[];
    for (final ep in [...rawCandidates, ?globalRelay]) {
      final clean = ep.trim();
      if (clean.isEmpty) continue;
      if (mode == 'direct' && clean.startsWith('baya-relay://')) continue;
      if (seen.add(clean)) pool.add(clean);
    }
    if (pool.isEmpty) pool.add(_host.endpoint);

    int tierDelayMs(String url) {
      final lower = url.toLowerCase();
      final isRelay = lower.startsWith('baya-relay://');
      if (mode == 'relay') return isRelay ? 0 : 350;
      if (isRelay) return 350;
      if (lower.startsWith('quic://') || lower.startsWith('quic-punch://')) {
        final isLocalOrTailnet =
            lower.contains('192.168.') ||
            lower.contains('10.') ||
            lower.contains('172.') ||
            lower.contains('100.') ||
            lower.contains('127.0.0.1') ||
            lower.contains('localhost');
        return isLocalOrTailnet ? 0 : 150;
      }
      return 450;
    }

    final scheduled = [
      for (final url in pool) (url: url, delayMs: tierDelayMs(url)),
    ]..sort((a, b) => a.delayMs.compareTo(b.delayMs));
    final baseDelay = scheduled.first.delayMs;

    if (scheduled.length == 1) {
      return _connect(
        endpoint: scheduled.first.url,
        hostKey: _host.remoteEpk,
        identity: identity,
      ).timeout(const Duration(seconds: 12));
    }
    final winner = Completer<HostSocket>();
    var remaining = scheduled.length;
    Object? lastError;
    for (var i = 0; i < scheduled.length; i++) {
      final item = scheduled[i];
      final waitMs =
          (item.delayMs - baseDelay).clamp(0, 600) + (i > 0 ? 15 : 0);
      unawaited(
        Future<void>.delayed(Duration(milliseconds: waitMs)).then((_) async {
          if (winner.isCompleted) return;
          try {
            final sock = await _connect(
              endpoint: item.url,
              hostKey: _host.remoteEpk,
              identity: identity,
            ).timeout(const Duration(seconds: 12));
            if (!winner.isCompleted) {
              winner.complete(sock);
            } else {
              unawaited(sock.close());
            }
          } catch (error) {
            lastError = error;
            remaining--;
            if (remaining == 0 && !winner.isCompleted) {
              winner.completeError(lastError!);
            }
          }
        }),
      );
    }
    return winner.future.timeout(const Duration(seconds: 13));
  }

  static String? _normalizeRelay(String? raw) {
    final trimmed = raw?.trim() ?? '';
    if (trimmed.isEmpty) return null;
    if (trimmed.startsWith('baya-relay://')) return trimmed;
    if (trimmed.startsWith('udp://')) {
      return trimmed.replaceFirst('udp://', 'baya-relay://');
    }
    return 'baya-relay://$trimmed';
  }

  void _absorbEndpoints(Json intro) {
    final raw = bayaMeta(intro)['endpoints'];
    if (raw is! List) return;
    final discovered = <String>[
      for (final item in raw)
        if (item is String && item.isNotEmpty) item,
    ];
    if (discovered.isEmpty || listEquals(discovered, _host.endpoints)) return;
    _host = _host.copyWith(endpoints: discovered);
    unawaited(_cache?.savePeer(_host));
  }

  Future<void> _open() async {
    if (_stopped || _disposed || _socket != null || _opening) return;
    _opening = true;
    _setStatus(HostStatus.connecting);
    HostSocket socket;
    try {
      socket = await _connectBest(_host.allEndpoints);
    } catch (error) {
      _opening = false;
      if (_stopped || _disposed) return;
      _error = appL10n.hostUnreachable(_host.label);
      _scheduleRetry();
      return;
    }
    _opening = false;
    if (_stopped || _disposed) {
      await socket.close();
      return;
    }
    _socket = socket;
    final peer = JsonRpcPeer(
      write: socket.send,
      onRequest: _onRequest,
      onNotification: _onNotification,
    );
    _peer = peer;
    final subscription = socket.messages.listen(peer.receive);
    final frames = socket.data.listen((frame) {
      if (!_data.isClosed) _data.add(frame);
    });
    unawaited(
      socket.closed.then((closed) async {
        await subscription.cancel();
        await frames.cancel();
        _closed(socket, closed);
      }),
    );
    try {
      final device = knownDeviceName;
      final intro = await peer
          .call('initialize', {
            'protocolVersion': protocolVersion,
            'clientCapabilities': {
              'fs': {'readTextFile': false, 'writeTextFile': false},
              'terminal': false,
            },
            'clientInfo': {'name': 'baya-android', 'title': 'Baya'},
            if (device != null)
              '_meta': {
                'baya': {'device': device},
              },
          })
          .timeout(_callTimeout);
      if (_stopped || _disposed || _socket != socket) {
        await socket.close();
        return;
      }
      _intro = HostIntro.fromJson(intro);
      _absorbEndpoints(intro);
      _attempt = 0;
      _error = null;
      _setStatus(HostStatus.online);
      await refreshSessions();
      if (_stopped || _disposed || _socket != socket) return;
      _sessionsLive = true;
      _notify();
      if (!_online.isClosed) _online.add(null);
      unawaited(measureRtt());
      _scheduleP2pUpgrade(socket);
    } on RpcError catch (error) {
      if (error.code == RpcError.notPaired) {
        revoke();
      } else {
        _error = error.message;
      }
      await socket.close();
    } catch (_) {
      await socket.close();
    }
  }

  void _closed(HostSocket socket, SocketClosed closed) {
    if (_socket != socket) return;
    _p2pTimer?.cancel();
    _p2pTimer = null;
    _socket = null;
    _sessionsLive = false;
    _peer?.close(RpcClosed(_offlineMessage));
    _peer = null;
    _setSessions([
      for (final s in _sessions)
        s.copyWith(working: false, clearQuestion: true, clearBlocked: true),
    ], save: false);
    if (closed.code == HostClose.unpaired) {
      revoke();
      return;
    }
    if (_status != HostStatus.unpaired) _scheduleRetry();
  }

  /// Clears locally held state when either side forgets this pairing.
  void revoke() {
    if (_status == HostStatus.unpaired) return;
    _retry?.cancel();
    _error = appL10n.pairingRevoked;
    _sessionsLive = false;
    _sessions = const [];
    _workspaces = const [];
    onRevoked?.call();
    unawaited(TranscriptCache.clearHost(key).catchError((Object _) {}));
    unawaited(_cache?.deleteSessions(key).catchError((Object _) {}));
    _setStatus(HostStatus.unpaired);
  }

  void _scheduleRetry() {
    if (_stopped) return;
    _setStatus(HostStatus.offline);
    _retry?.cancel();
    final seconds = _retryDelays[_attempt.clamp(0, _retryDelays.length - 1)];
    _attempt++;
    _retry = Timer(Duration(seconds: seconds), () => unawaited(_open()));
  }

  void _notify() {
    if (!_disposed) notifyListeners();
  }

  void _setStatus(HostStatus status) {
    if (_status == status) return;
    _status = status;
    _notify();
  }

  void _setSessions(List<SessionSummary> sessions, {bool save = true}) {
    sessions.sort(
      (a, b) =>
          (b.updatedAt ?? DateTime(0)).compareTo(a.updatedAt ?? DateTime(0)),
    );
    if (listEquals(sessions, _sessions)) return;
    _sessions = List.unmodifiable(sessions);
    _notify();
    if (save) unawaited(_cache?.saveSessions(key, _sessions));
  }

  // ── from the computer ───────────────────────────────────────────────────

  /// The computer asks the phone nothing: an agent's questions are asked
  /// in its pane, and answered there.
  Future<Object?> _onRequest(String method, Json params, Object id) =>
      Future.error(
        RpcError(RpcError.methodNotFound, 'Method not found: $method'),
      );

  void _onNotification(String method, Json params) {
    if (_status == HostStatus.unpaired) return;
    switch (method) {
      case '_baya/stream_end' || '_baya/upload_progress':
        if (!_transfers.isClosed) {
          _transfers.add((method: method, params: params));
        }
      case '_baya/screen_ended':
        if (!_screenEnded.isClosed) _screenEnded.add(params);
      case '_baya/terminals_changed' || '_baya/terminal_closed':
        if (!_terminalNews.isClosed) {
          _terminalNews.add((method: method, params: params));
        }
      case 'session/update':
        final sessionId = params['sessionId'];
        final update = params['update'];
        if (sessionId is String && update is Map && !_updates.isClosed) {
          final map = update.cast<String, dynamic>();
          _updates.add(
            SessionEvent(
              sessionId,
              SessionUpdate.fromJson(map),
              _seq(params),
              map,
            ),
          );
        }
      case '_baya/session_changed':
        final raw = params['session'];
        if (raw is! Map) return;
        final changed = SessionSummary.fromJson(raw.cast<String, dynamic>());
        _setSessions([
          for (final s in _sessions)
            if (s.sessionId != changed.sessionId) s,
          changed,
        ]);
      case '_baya/session_removed':
        final id = params['sessionId'];
        _setSessions([
          for (final s in _sessions)
            if (s.sessionId != id) s,
        ]);
      case '_baya/workspaces_changed':
        if (_replaceWorkspaces(params['workspaces'])) _notify();
      case '_baya/terminal':
        final sessionId = params['sessionId'];
        if (sessionId is String && !_terminals.isClosed) {
          _terminals.add(
            TerminalEvent(
              sessionId,
              TerminalSnapshot.fromJson(params),
              _seq(params),
            ),
          );
        }
    }
  }

  static int? _seq(Json params) => switch (bayaMeta(params)['seq']) {
    final int seq => seq,
    _ => null,
  };

  /// Stops for good (the computer was unpaired on this phone).
  Future<void> stop() async {
    _stopped = true;
    _retry?.cancel();
    _p2pTimer?.cancel();
    _p2pTimer = null;
    await _networkSub?.cancel();
    _networkSub = null;
    final socket = _socket;
    _socket = null;
    _peer?.close(const RpcClosed('Disconnected.'));
    _peer = null;
    await socket?.close();
  }

  @override
  void dispose() {
    _disposed = true;
    _sessionRefs.clear();
    unawaited(stop());
    unawaited(_updates.close());
    unawaited(_terminals.close());
    unawaited(_online.close());
    unawaited(_data.close());
    unawaited(_transfers.close());
    unawaited(_terminalNews.close());
    unawaited(_screenEnded.close());
    super.dispose();
  }
}
