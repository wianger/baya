import 'dart:async';
import 'dart:io';

import 'package:flutter/services.dart';

/// Streams OS-level active network transport transitions (`wifi`, `cellular`,
/// `ethernet`, `other`, `lost`) from Android's `ConnectivityManager`.
/// Silently emits nothing in tests or on non-Android platforms.
class NetworkMonitor {
  NetworkMonitor._();

  static const _channel = EventChannel('dev.wianger.baya/network');
  static Stream<String>? _stream;

  /// Broadcast stream of transport kinds whenever the default interface switches.
  static Stream<String> get changes {
    if (!Platform.isAndroid) {
      return const Stream<String>.empty();
    }
    return _stream ??= _channel
        .receiveBroadcastStream()
        .where((event) => event is String)
        .cast<String>()
        .handleError((Object _) {})
        .asBroadcastStream();
  }
}
