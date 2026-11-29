import 'dart:convert';
import 'dart:typed_data';

import 'package:app/domain/session_state.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_surface.dart';
import 'package:flutter/material.dart';

/// Image thumbnail + optional caption inside a chat bubble. Tapping a valid
/// image opens a fullscreen zoomable preview ([InteractiveViewer]); bytes are
/// decoded once so list scrolling doesn't re-decode every frame.
class ImageBubble extends StatefulWidget {
  const ImageBubble({super.key, required this.image, this.caption = ''});

  final MessageImage image;
  final String caption;

  /// Cap the thumbnail height; the width follows the bubble's 300px max.
  static const double maxHeight = 220;

  @override
  State<ImageBubble> createState() => _ImageBubbleState();
}

class _ImageBubbleState extends State<ImageBubble> {
  late Uint8List _bytes;

  @override
  void initState() {
    super.initState();
    _bytes = _decode(widget.image.data);
  }

  @override
  void didUpdateWidget(ImageBubble old) {
    super.didUpdateWidget(old);
    if (old.image.data != widget.image.data) {
      _bytes = _decode(widget.image.data);
    }
  }

  static Uint8List _decode(String data) {
    try {
      return base64Decode(data);
    } catch (_) {
      return Uint8List(0);
    }
  }

  void _openPreview(BuildContext context, String caption) {
    if (_bytes.isEmpty) return;
    final bytes = _bytes;
    showGeneralDialog<void>(
      context: context,
      barrierDismissible: true,
      barrierLabel: MaterialLocalizations.of(context).modalBarrierDismissLabel,
      barrierColor: Colors.black.withValues(alpha: 0.92),
      transitionDuration: MediaQuery.disableAnimationsOf(context)
          ? Duration.zero
          : const Duration(milliseconds: 180),
      pageBuilder: (dialogContext, _, _) => Scaffold(
        backgroundColor: Colors.transparent,
        body: SafeArea(
          child: Stack(
            children: [
              Positioned.fill(
                child: InteractiveViewer(
                  minScale: 1,
                  maxScale: 5,
                  child: Center(
                    child: Image.memory(
                      bytes,
                      fit: BoxFit.contain,
                      gaplessPlayback: true,
                    ),
                  ),
                ),
              ),
              Positioned(
                top: 8,
                right: 8,
                child: IconButton(
                  tooltip: MaterialLocalizations.of(dialogContext)
                      .closeButtonTooltip,
                  style: IconButton.styleFrom(
                    backgroundColor: Colors.black54,
                    foregroundColor: Colors.white,
                  ),
                  icon: const Icon(Icons.close),
                  onPressed: () => Navigator.of(dialogContext).pop(),
                ),
              ),
              if (caption.isNotEmpty)
                Positioned(
                  left: 16,
                  right: 16,
                  bottom: 16,
                  child: IgnorePointer(
                    child: DecoratedBox(
                      decoration: BoxDecoration(
                        color: Colors.black54,
                        borderRadius: BorderRadius.circular(10),
                      ),
                      child: Padding(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 12,
                          vertical: 8,
                        ),
                        child: Text(
                          caption,
                          textAlign: TextAlign.center,
                          style: const TextStyle(
                            color: Colors.white,
                            fontSize: 14,
                            height: 1.4,
                          ),
                        ),
                      ),
                    ),
                  ),
                ),
            ],
          ),
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final caption = widget.caption.trim();
    final colors = context.colors;
    return BayaSurface(
      role: BayaSurfaceRole.user,
      radius: 12,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        mainAxisSize: MainAxisSize.min,
        children: [
          ConstrainedBox(
            constraints: const BoxConstraints(
              minHeight: 48,
              maxHeight: ImageBubble.maxHeight,
            ),
            child: _bytes.isEmpty
                ? _broken(context)
                : Semantics(
                    button: true,
                    image: true,
                    child: InkWell(
                      onTap: () => _openPreview(context, caption),
                      child: Image.memory(
                        _bytes,
                        fit: BoxFit.cover,
                        gaplessPlayback: true,
                      ),
                    ),
                  ),
          ),
          if (caption.isNotEmpty)
            Padding(
              padding: const EdgeInsets.symmetric(horizontal: 13, vertical: 10),
              child: Text(
                caption,
                style: context.typo.sansBody.copyWith(color: colors.text),
              ),
            ),
        ],
      ),
    );
  }

  Widget _broken(BuildContext context) {
    final colors = context.colors;
    return SizedBox(
      height: 120,
      child: BayaSurface(
        role: BayaSurfaceRole.content,
        radius: 0,
        elevated: false,
        child: Center(
          child: Icon(
            Icons.broken_image_outlined,
            color: colors.muted,
            size: 28,
          ),
        ),
      ),
    );
  }
}
