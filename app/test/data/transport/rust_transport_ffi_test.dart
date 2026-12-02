import 'dart:io';

import 'package:app/data/transport/rust_transport_ffi.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test(
    'RustTransportFfi returns null cleanly when native library is absent',
    () {
      expect(
        RustTransportFfi.tryLoad(
          libraryPath: '/nonexistent/libbaya_transport_missing.so',
        ),
        isNull,
      );
      expect(
        RustTransportFfi.defaultLibraryName(),
        Platform.isWindows
            ? 'baya_transport.dll'
            : (Platform.isMacOS || Platform.isIOS
                  ? 'libbaya_transport.dylib'
                  : 'libbaya_transport.so'),
      );
    },
  );
}
