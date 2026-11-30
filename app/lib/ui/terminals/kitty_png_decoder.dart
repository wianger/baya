/// Pure-Dart synchronous PNG → RGBA8888 decoder for libghostty's Kitty
/// Graphics Protocol (`f=100` PNG payloads, e.g. `kitty +kitten icat`).
///
/// Supports standard non-interlaced PNG color types (0 grayscale, 2 RGB,
/// 3 indexed palette + `tRNS`, 4 grayscale+alpha, 6 RGBA) at 8-bit and
/// 16-bit channel depths with all five PNG scanline filters (None, Sub, Up,
/// Average, Paeth).
library;

import 'dart:io';
import 'dart:typed_data';

import 'package:libghostty/libghostty.dart' as vt;

bool _pngDecoderInstalled = false;

/// Installs the synchronous PNG decoder on [vt.LibGhostty] once per process.
void installKittyPngDecoder() {
  if (_pngDecoderInstalled) return;
  _pngDecoderInstalled = true;
  try {
    vt.LibGhostty.setPngDecoder(decodePngToRgba);
  } catch (_) {
    // Native library unavailable in headless unit tests or unsupported build.
  }
}

const _pngSignature = <int>[137, 80, 78, 71, 13, 10, 26, 10];
const int _maxPixels = 4096 * 4096;

/// Decodes a PNG byte buffer into an RGBA8888 [vt.DecodedImage], or returns
/// `null` if the payload is malformed, interlaced, or exceeds safety limits.
vt.DecodedImage? decodePngToRgba(Uint8List bytes) {
  if (bytes.length < 33) return null;
  for (var i = 0; i < 8; i++) {
    if (bytes[i] != _pngSignature[i]) return null;
  }

  final data = ByteData.sublistView(bytes);
  var offset = 8;
  int? width;
  int? height;
  var bitDepth = 0;
  var colorType = 0;
  var interlace = 0;
  Uint8List? palette;
  Uint8List? trns;
  final idat = BytesBuilder(copy: false);

  while (offset + 12 <= bytes.length) {
    final length = data.getUint32(offset);
    final chunkStart = offset + 8;
    final chunkEnd = chunkStart + length;
    if (chunkEnd + 4 > bytes.length) return null;

    final c0 = bytes[offset + 4];
    final c1 = bytes[offset + 5];
    final c2 = bytes[offset + 6];
    final c3 = bytes[offset + 7];

    // IHDR
    if (c0 == 0x49 && c1 == 0x48 && c2 == 0x44 && c3 == 0x52) {
      if (length < 13) return null;
      width = data.getUint32(chunkStart);
      height = data.getUint32(chunkStart + 4);
      bitDepth = bytes[chunkStart + 8];
      colorType = bytes[chunkStart + 9];
      final compression = bytes[chunkStart + 10];
      final filter = bytes[chunkStart + 11];
      interlace = bytes[chunkStart + 12];
      if (compression != 0 || filter != 0 || interlace != 0) return null;
      if (width == 0 || height == 0 || width * height > _maxPixels) return null;
      if (bitDepth != 8 && bitDepth != 16) return null;
      if (colorType == 3 && bitDepth != 8) return null;
    } else if (c0 == 0x50 && c1 == 0x4C && c2 == 0x54 && c3 == 0x45) {
      // PLTE
      palette = Uint8List.sublistView(bytes, chunkStart, chunkEnd);
    } else if (c0 == 0x74 && c1 == 0x52 && c2 == 0x4E && c3 == 0x53) {
      // tRNS
      trns = Uint8List.sublistView(bytes, chunkStart, chunkEnd);
    } else if (c0 == 0x49 && c1 == 0x44 && c2 == 0x41 && c3 == 0x54) {
      // IDAT
      idat.add(Uint8List.sublistView(bytes, chunkStart, chunkEnd));
    } else if (c0 == 0x49 && c1 == 0x45 && c2 == 0x4E && c3 == 0x44) {
      // IEND
      break;
    }
    offset = chunkEnd + 4;
  }

  if (width == null || height == null) return null;
  final channels = switch (colorType) {
    0 => 1,
    2 => 3,
    3 => 1,
    4 => 2,
    6 => 4,
    _ => 0,
  };
  if (channels == 0) return null;
  if (colorType == 3 && (palette == null || palette.length < 3)) return null;

  final bytesPerChannel = bitDepth ~/ 8;
  final bpp = channels * bytesPerChannel;
  final stride = width * bpp;

  final List<int> raw;
  try {
    raw = ZLibDecoder().convert(idat.takeBytes());
  } catch (_) {
    return null;
  }
  if (raw.length < height * (stride + 1)) return null;

  final recon = Uint8List(height * stride);
  var srcPos = 0;
  for (var y = 0; y < height; y++) {
    final filterType = raw[srcPos++];
    final rowStart = y * stride;
    final prevStart = (y - 1) * stride;

    for (var x = 0; x < stride; x++) {
      final filt = raw[srcPos++];
      final a = x >= bpp ? recon[rowStart + x - bpp] : 0;
      final b = y > 0 ? recon[prevStart + x] : 0;
      final c = (x >= bpp && y > 0) ? recon[prevStart + x - bpp] : 0;
      final value = switch (filterType) {
        0 => filt,
        1 => (filt + a) & 0xFF,
        2 => (filt + b) & 0xFF,
        3 => (filt + ((a + b) >> 1)) & 0xFF,
        4 => (filt + _paeth(a, b, c)) & 0xFF,
        _ => -1,
      };
      if (value < 0) return null;
      recon[rowStart + x] = value;
    }
  }

  final rgba = Uint8List(width * height * 4);
  var out = 0;
  for (var y = 0; y < height; y++) {
    var row = y * stride;
    for (var x = 0; x < width; x++) {
      switch (colorType) {
        case 0: // Grayscale
          final g = recon[row];
          final alpha = trns != null && trns.length >= 2 && g == trns[1]
              ? 0
              : 255;
          rgba[out++] = g;
          rgba[out++] = g;
          rgba[out++] = g;
          rgba[out++] = alpha;
          row += bytesPerChannel;
        case 2: // RGB
          final r = recon[row];
          final g = recon[row + bytesPerChannel];
          final b = recon[row + bytesPerChannel * 2];
          final transparent =
              trns != null &&
              trns.length >= 6 &&
              r == trns[1] &&
              g == trns[3] &&
              b == trns[5];
          rgba[out++] = r;
          rgba[out++] = g;
          rgba[out++] = b;
          rgba[out++] = transparent ? 0 : 255;
          row += 3 * bytesPerChannel;
        case 3: // Indexed palette
          final idx = recon[row++];
          final pOff = idx * 3;
          if (pOff + 2 >= palette!.length) return null;
          rgba[out++] = palette[pOff];
          rgba[out++] = palette[pOff + 1];
          rgba[out++] = palette[pOff + 2];
          rgba[out++] = trns != null && idx < trns.length ? trns[idx] : 255;
        case 4: // Grayscale + Alpha
          final g = recon[row];
          final a = recon[row + bytesPerChannel];
          rgba[out++] = g;
          rgba[out++] = g;
          rgba[out++] = g;
          rgba[out++] = a;
          row += 2 * bytesPerChannel;
        case 6: // RGBA
          rgba[out++] = recon[row];
          rgba[out++] = recon[row + bytesPerChannel];
          rgba[out++] = recon[row + bytesPerChannel * 2];
          rgba[out++] = recon[row + bytesPerChannel * 3];
          row += 4 * bytesPerChannel;
      }
    }
  }

  return vt.DecodedImage(width: width, height: height, rgba: rgba);
}

int _paeth(int a, int b, int c) {
  final p = a + b - c;
  final pa = (p - a).abs();
  final pb = (p - b).abs();
  final pc = (p - c).abs();
  if (pa <= pb && pa <= pc) return a;
  if (pb <= pc) return b;
  return c;
}
