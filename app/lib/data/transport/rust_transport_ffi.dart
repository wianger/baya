// Optional dart:ffi bindings for the shared Rust transport kernel
// (`core/baya-transport`, built as `libbaya_transport.{so,dylib,dll}`).
//
// When the native library is bundled (e.g. via `cargo ndk -t arm64-v8a build
// --release` into `android/app/src/main/jniLibs/arm64-v8a/libbaya_transport.so`),
// Baya can offload ChaCha20-Poly1305 packet AEAD, RFC 6479 replay protection,
// BBR congestion control, and PLPMTUD directly to native Rust. When absent,
// callers fall back transparently to the pure-Dart implementation.

import 'dart:ffi' as ffi;
import 'dart:io';
import 'dart:typed_data';

typedef _AbiVersionNative = ffi.Uint32 Function();
typedef _AbiVersionDart = int Function();

typedef _BufAllocNative = ffi.Pointer<ffi.Uint8> Function(ffi.Size);
typedef _BufAllocDart = ffi.Pointer<ffi.Uint8> Function(int);
typedef _BufFreeNative = ffi.Void Function(ffi.Pointer<ffi.Uint8>, ffi.Size);
typedef _BufFreeDart = void Function(ffi.Pointer<ffi.Uint8>, int);

typedef _ReplayNewNative = ffi.Pointer<ffi.Void> Function();
typedef _ReplayNewDart = ffi.Pointer<ffi.Void> Function();
typedef _ReplayAcceptNative = ffi.Int32 Function(
  ffi.Pointer<ffi.Void>,
  ffi.Uint32,
);
typedef _ReplayAcceptDart = int Function(ffi.Pointer<ffi.Void>, int);
typedef _ReplayFreeNative = ffi.Void Function(ffi.Pointer<ffi.Void>);
typedef _ReplayFreeDart = void Function(ffi.Pointer<ffi.Void>);

typedef _BbrNewNative = ffi.Pointer<ffi.Void> Function();
typedef _BbrNewDart = ffi.Pointer<ffi.Void> Function();
typedef _BbrOnAckNative = ffi.Void Function(
  ffi.Pointer<ffi.Void>,
  ffi.Uint32,
  ffi.Uint32,
  ffi.Uint64,
);
typedef _BbrOnAckDart = void Function(ffi.Pointer<ffi.Void>, int, int, int);
typedef _BbrOnLossNative = ffi.Void Function(ffi.Pointer<ffi.Void>);
typedef _BbrOnLossDart = void Function(ffi.Pointer<ffi.Void>);
typedef _BbrCwndNative = ffi.Uint32 Function(ffi.Pointer<ffi.Void>);
typedef _BbrCwndDart = int Function(ffi.Pointer<ffi.Void>);
typedef _BbrPacingNative = ffi.Uint32 Function(ffi.Pointer<ffi.Void>);
typedef _BbrPacingDart = int Function(ffi.Pointer<ffi.Void>);
typedef _BbrFreeNative = ffi.Void Function(ffi.Pointer<ffi.Void>);
typedef _BbrFreeDart = void Function(ffi.Pointer<ffi.Void>);

typedef _MtuNewNative = ffi.Pointer<ffi.Void> Function();
typedef _MtuNewDart = ffi.Pointer<ffi.Void> Function();
typedef _MtuCurrentNative = ffi.Uint16 Function(ffi.Pointer<ffi.Void>);
typedef _MtuCurrentDart = int Function(ffi.Pointer<ffi.Void>);
typedef _MtuNextProbeNative = ffi.Uint16 Function(ffi.Pointer<ffi.Void>);
typedef _MtuNextProbeDart = int Function(ffi.Pointer<ffi.Void>);
typedef _MtuVoidNative = ffi.Void Function(ffi.Pointer<ffi.Void>);
typedef _MtuVoidDart = void Function(ffi.Pointer<ffi.Void>);

typedef _PacketSealNative = ffi.Int32 Function(
  ffi.Pointer<ffi.Uint8>,
  ffi.Pointer<ffi.Uint8>,
  ffi.Pointer<ffi.Uint8>,
  ffi.Size,
  ffi.Pointer<ffi.Uint8>,
  ffi.Size,
);
typedef _PacketSealDart = int Function(
  ffi.Pointer<ffi.Uint8>,
  ffi.Pointer<ffi.Uint8>,
  ffi.Pointer<ffi.Uint8>,
  int,
  ffi.Pointer<ffi.Uint8>,
  int,
);

typedef _PacketOpenNative = ffi.Int32 Function(
  ffi.Pointer<ffi.Uint8>,
  ffi.Pointer<ffi.Uint8>,
  ffi.Size,
  ffi.Pointer<ffi.Uint8>,
  ffi.Pointer<ffi.Uint8>,
  ffi.Size,
);
typedef _PacketOpenDart = int Function(
  ffi.Pointer<ffi.Uint8>,
  ffi.Pointer<ffi.Uint8>,
  int,
  ffi.Pointer<ffi.Uint8>,
  ffi.Pointer<ffi.Uint8>,
  int,
);

typedef _DeriveRoomNative = ffi.Int32 Function(
  ffi.Pointer<ffi.Uint8>,
  ffi.Size,
  ffi.Pointer<ffi.Uint8>,
);
typedef _DeriveRoomDart = int Function(
  ffi.Pointer<ffi.Uint8>,
  int,
  ffi.Pointer<ffi.Uint8>,
);

/// Native C-ABI bindings for `libbaya_transport`.
class RustTransportFfi {
  RustTransportFfi._(ffi.DynamicLibrary lib)
    : _abiVersion = lib.lookupFunction<_AbiVersionNative, _AbiVersionDart>(
        'baya_transport_abi_version',
      ),
      _bufAlloc = lib.lookupFunction<_BufAllocNative, _BufAllocDart>(
        'baya_buf_alloc',
      ),
      _bufFree = lib.lookupFunction<_BufFreeNative, _BufFreeDart>(
        'baya_buf_free',
      ),
      _replayNew = lib.lookupFunction<_ReplayNewNative, _ReplayNewDart>(
        'baya_replay_new',
      ),
      _replayAccept = lib
          .lookupFunction<_ReplayAcceptNative, _ReplayAcceptDart>(
            'baya_replay_accept',
          ),
      _replayFree = lib.lookupFunction<_ReplayFreeNative, _ReplayFreeDart>(
        'baya_replay_free',
      ),
      _bbrNew = lib.lookupFunction<_BbrNewNative, _BbrNewDart>('baya_bbr_new'),
      _bbrOnAck = lib.lookupFunction<_BbrOnAckNative, _BbrOnAckDart>(
        'baya_bbr_on_ack',
      ),
      _bbrOnLoss = lib.lookupFunction<_BbrOnLossNative, _BbrOnLossDart>(
        'baya_bbr_on_loss',
      ),
      _bbrCwnd = lib.lookupFunction<_BbrCwndNative, _BbrCwndDart>(
        'baya_bbr_cwnd',
      ),
      _bbrPacingRate = lib.lookupFunction<_BbrPacingNative, _BbrPacingDart>(
        'baya_bbr_pacing_rate',
      ),
      _bbrFree = lib.lookupFunction<_BbrFreeNative, _BbrFreeDart>(
        'baya_bbr_free',
      ),
      _mtuNew = lib.lookupFunction<_MtuNewNative, _MtuNewDart>('baya_mtu_new'),
      _mtuCurrent = lib.lookupFunction<_MtuCurrentNative, _MtuCurrentDart>(
        'baya_mtu_current',
      ),
      _mtuNextProbe = lib
          .lookupFunction<_MtuNextProbeNative, _MtuNextProbeDart>(
            'baya_mtu_next_probe',
          ),
      _mtuOnAcked = lib.lookupFunction<_MtuVoidNative, _MtuVoidDart>(
        'baya_mtu_on_acked',
      ),
      _mtuOnLoss = lib.lookupFunction<_MtuVoidNative, _MtuVoidDart>(
        'baya_mtu_on_loss',
      ),
      _mtuReset = lib.lookupFunction<_MtuVoidNative, _MtuVoidDart>(
        'baya_mtu_reset',
      ),
      _mtuFree = lib.lookupFunction<_MtuVoidNative, _MtuVoidDart>(
        'baya_mtu_free',
      ),
      _packetSeal = lib.lookupFunction<_PacketSealNative, _PacketSealDart>(
        'baya_packet_seal',
      ),
      _packetOpen = lib.lookupFunction<_PacketOpenNative, _PacketOpenDart>(
        'baya_packet_open',
      ),
      _deriveRoom = lib.lookupFunction<_DeriveRoomNative, _DeriveRoomDart>(
        'baya_derive_relay_room_id',
      );

  static const int expectedAbiVersion = 2;

  static RustTransportFfi? _cached;
  static bool _attempted = false;

  final _AbiVersionDart _abiVersion;
  final _BufAllocDart _bufAlloc;
  final _BufFreeDart _bufFree;
  final _ReplayNewDart _replayNew;
  final _ReplayAcceptDart _replayAccept;
  final _ReplayFreeDart _replayFree;
  final _BbrNewDart _bbrNew;
  final _BbrOnAckDart _bbrOnAck;
  final _BbrOnLossDart _bbrOnLoss;
  final _BbrCwndDart _bbrCwnd;
  final _BbrPacingDart _bbrPacingRate;
  final _BbrFreeDart _bbrFree;
  final _MtuNewDart _mtuNew;
  final _MtuCurrentDart _mtuCurrent;
  final _MtuNextProbeDart _mtuNextProbe;
  final _MtuVoidDart _mtuOnAcked;
  final _MtuVoidDart _mtuOnLoss;
  final _MtuVoidDart _mtuReset;
  final _MtuVoidDart _mtuFree;
  final _PacketSealDart _packetSeal;
  final _PacketOpenDart _packetOpen;
  final _DeriveRoomDart _deriveRoom;

  int abiVersion() => _abiVersion();
  ffi.Pointer<ffi.Void> replayNew() => _replayNew();
  bool replayAccept(ffi.Pointer<ffi.Void> ptr, int packetNum) =>
      _replayAccept(ptr, packetNum) != 0;
  void replayFree(ffi.Pointer<ffi.Void> ptr) => _replayFree(ptr);

  ffi.Pointer<ffi.Void> bbrNew() => _bbrNew();
  void bbrOnAck(
    ffi.Pointer<ffi.Void> ptr,
    int ackedBytes,
    int rttMs,
    int nowMs,
  ) => _bbrOnAck(ptr, ackedBytes, rttMs, nowMs);
  void bbrOnLoss(ffi.Pointer<ffi.Void> ptr) => _bbrOnLoss(ptr);
  int bbrCwnd(ffi.Pointer<ffi.Void> ptr) => _bbrCwnd(ptr);
  int bbrPacingRate(ffi.Pointer<ffi.Void> ptr) => _bbrPacingRate(ptr);
  void bbrFree(ffi.Pointer<ffi.Void> ptr) => _bbrFree(ptr);

  ffi.Pointer<ffi.Void> mtuNew() => _mtuNew();
  int mtuCurrent(ffi.Pointer<ffi.Void> ptr) => _mtuCurrent(ptr);
  int? mtuNextProbe(ffi.Pointer<ffi.Void> ptr) {
    final next = _mtuNextProbe(ptr);
    return next == 0 ? null : next;
  }

  void mtuOnAcked(ffi.Pointer<ffi.Void> ptr) => _mtuOnAcked(ptr);
  void mtuOnLoss(ffi.Pointer<ffi.Void> ptr) => _mtuOnLoss(ptr);
  void mtuReset(ffi.Pointer<ffi.Void> ptr) => _mtuReset(ptr);
  void mtuFree(ffi.Pointer<ffi.Void> ptr) => _mtuFree(ptr);

  /// Returns the platform dynamic library filename for `baya-transport`.
  static String defaultLibraryName() {
    if (Platform.isWindows) return 'baya_transport.dll';
    if (Platform.isMacOS || Platform.isIOS) return 'libbaya_transport.dylib';
    return 'libbaya_transport.so';
  }

  /// Attempts to load `libbaya_transport` from [libraryPath] (or platform search
  /// paths). Returns `null` cleanly if the native shared library is unavailable.
  static RustTransportFfi? tryLoad({String? libraryPath}) {
    if (libraryPath == null && _attempted) return _cached;
    if (libraryPath == null) _attempted = true;
    try {
      final path =
          libraryPath ??
          Platform.environment['BAYA_TRANSPORT_LIB'] ??
          defaultLibraryName();
      final lib = ffi.DynamicLibrary.open(path);
      final instance = RustTransportFfi._(lib);
      if (instance.abiVersion() != expectedAbiVersion) return null;
      if (libraryPath == null) _cached = instance;
      return instance;
    } catch (_) {
      return null;
    }
  }

  ffi.Pointer<ffi.Uint8> _copyToNative(Uint8List bytes) {
    if (bytes.isEmpty) return ffi.nullptr;
    final ptr = _bufAlloc(bytes.length);
    if (ptr == ffi.nullptr) {
      throw StateError('baya_buf_alloc(${bytes.length}) returned null');
    }
    ptr.asTypedList(bytes.length).setAll(0, bytes);
    return ptr;
  }

  /// Seals a BayaQUIC packet using Rust's ChaCha20-Poly1305 AEAD.
  Uint8List? sealPacket(
    Uint8List key32,
    Uint8List header16,
    Uint8List plaintext,
  ) {
    if (key32.length != 32 || header16.length != 16) return null;
    final outLen = 16 + plaintext.length + 16;
    final keyPtr = _copyToNative(key32);
    final hdrPtr = _copyToNative(header16);
    final plainPtr = _copyToNative(plaintext);
    final outPtr = _bufAlloc(outLen);
    try {
      if (outPtr == ffi.nullptr) return null;
      final written = _packetSeal(
        keyPtr,
        hdrPtr,
        plainPtr,
        plaintext.length,
        outPtr,
        outLen,
      );
      if (written < 0) return null;
      return Uint8List.fromList(outPtr.asTypedList(written));
    } finally {
      _bufFree(keyPtr, key32.length);
      _bufFree(hdrPtr, header16.length);
      _bufFree(plainPtr, plaintext.length);
      _bufFree(outPtr, outLen);
    }
  }

  /// Opens a BayaQUIC packet using Rust's ChaCha20-Poly1305 AEAD.
  ({Uint8List header, Uint8List plaintext})? openPacket(
    Uint8List key32,
    Uint8List datagram,
  ) {
    if (key32.length != 32 || datagram.length < 32) return null;
    final plainCap = datagram.length - 32;
    final keyPtr = _copyToNative(key32);
    final dgPtr = _copyToNative(datagram);
    final hdrPtr = _bufAlloc(16);
    final plainPtr = plainCap > 0 ? _bufAlloc(plainCap) : ffi.nullptr;
    try {
      if (hdrPtr == ffi.nullptr) return null;
      final written = _packetOpen(
        keyPtr,
        dgPtr,
        datagram.length,
        hdrPtr,
        plainPtr,
        plainCap,
      );
      if (written < 0) return null;
      final header = Uint8List.fromList(hdrPtr.asTypedList(16));
      final plain = written > 0
          ? Uint8List.fromList(plainPtr.asTypedList(written))
          : Uint8List(0);
      return (header: header, plaintext: plain);
    } finally {
      _bufFree(keyPtr, key32.length);
      _bufFree(dgPtr, datagram.length);
      _bufFree(hdrPtr, 16);
      _bufFree(plainPtr, plainCap);
    }
  }

  /// Derives the 16-byte stateless UDP relay room ID via Rust HKDF-SHA256.
  Uint8List? deriveRelayRoomId(Uint8List hostPublicKey) {
    if (hostPublicKey.isEmpty) return null;
    final keyPtr = _copyToNative(hostPublicKey);
    final outPtr = _bufAlloc(16);
    try {
      if (outPtr == ffi.nullptr) return null;
      final written = _deriveRoom(keyPtr, hostPublicKey.length, outPtr);
      if (written != 16) return null;
      return Uint8List.fromList(outPtr.asTypedList(16));
    } finally {
      _bufFree(keyPtr, hostPublicKey.length);
      _bufFree(outPtr, 16);
    }
  }
}
