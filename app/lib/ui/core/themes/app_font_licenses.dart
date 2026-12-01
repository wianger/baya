import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

/// Keeps the app's own GPL-3.0/NOTICE declarations, native third-party library
/// notices, and bundled font copyright notices available through Flutter's
/// license page.
void registerAppFontLicenses() {
  LicenseRegistry.addLicense(() async* {
    final gpl = await rootBundle.loadString('LICENSE');
    yield LicenseEntryWithLineBreaks(['Baya for Android (GPL-3.0)'], gpl);
    final notice = await rootBundle.loadString('NOTICE');
    yield LicenseEntryWithLineBreaks(['Baya NOTICE & Moonlight'], notice);

    yield const LicenseEntryWithLineBreaks(
      ['OpenSSL (bundled in moonlight-core)'],
      'This product includes software developed by the OpenSSL Project for '
      'use in the OpenSSL Toolkit (https://www.openssl.org/), licensed '
      'under the Apache License 2.0.',
    );
    yield const LicenseEntryWithLineBreaks(
      ['Opus (bundled in moonlight-core)'],
      'Copyright 2001-2024 Xiph.Org, Skype Limited, Octasic, Jean-Marc '
      'Valin, Timothy B. Terriberry, CSIRO, Gregory Maxwell, '
      'Mark Borgerding, Erik de Castro Lopo. Licensed under the '
      'BSD 3-Clause License.',
    );
    yield const LicenseEntryWithLineBreaks(
      ['BouncyCastle (bcprov / bcpkix)'],
      'Copyright (c) 2000-2026 The Legion of the Bouncy Castle Inc. '
      '(https://www.bouncycastle.org). Licensed under the MIT License.',
    );
    yield const LicenseEntryWithLineBreaks([
      'OkHttp',
    ], 'Copyright 2019 Square, Inc. Licensed under the Apache License 2.0.');
    yield const LicenseEntryWithLineBreaks(
      ['JCodec'],
      'Copyright (c) 2008-2024 JCodecProject. Licensed under the FreeBSD '
      '(2-Clause BSD) License.',
    );
    yield const LicenseEntryWithLineBreaks(
      ['libghostty (Ghostty VT terminal engine)'],
      'Copyright (c) 2024-2026 Mitchell Hashimoto and Ghostty Contributors. '
      'Licensed under the MIT License.',
    );
    yield const LicenseEntryWithLineBreaks(
      ['cryptography_flutter'],
      'Copyright 2020-2026 Gohilla Ltd. Licensed under the Apache License 2.0.',
    );

    for (final family in [
      'Inter',
      'JetBrainsMono',
      'NotoSansSymbols2',
      'PinyonScript',
    ]) {
      final text = await rootBundle.loadString('assets/fonts/$family/OFL.txt');
      yield LicenseEntryWithLineBreaks([family], text);
    }
    final symbols = await rootBundle.loadString(
      'assets/fonts/SymbolsNerdFont/LICENSE',
    );
    yield LicenseEntryWithLineBreaks(['Symbols Nerd Font'], symbols);
  });
}
