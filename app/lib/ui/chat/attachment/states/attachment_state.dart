import 'package:app/data/images/image_picker_service.dart';
import 'package:app/ui/chat/widgets/input_bar.dart' show VoiceHint;

/// Composer attachment state.
///
/// Models the photo pick lifecycle (empty → picking → attached) and
/// carries [visionSupported] so the attach button can grey out for a
/// text-only model (#9). `visionSupported` is tri-state: `true`/`false` once
/// the model catalogue is known, `null` while unknown (don't gate yet).
sealed class AttachmentState {
  const AttachmentState({required this.visionSupported});

  /// Whether the active model accepts images. `null` = not yet known.
  final bool? visionSupported;

  /// Convenience: gate the attach affordance only when we *know* it's false.
  bool get attachBlockedByVision => visionSupported == false;
}

/// No image attached; composer behaves as text/voice.
final class AttachmentEmpty extends AttachmentState {
  const AttachmentEmpty({super.visionSupported});

  @override
  bool operator ==(Object other) =>
      other is AttachmentEmpty && other.visionSupported == visionSupported;

  @override
  int get hashCode => visionSupported.hashCode;
}

/// A pick is in flight (camera/gallery sheet → compression).
final class AttachmentPicking extends AttachmentState {
  const AttachmentPicking({super.visionSupported});

  @override
  bool operator ==(Object other) =>
      other is AttachmentPicking && other.visionSupported == visionSupported;

  @override
  int get hashCode => visionSupported.hashCode;
}

/// Photos are attached and previewed in the composer, in order.
final class AttachmentAttached extends AttachmentState {
  const AttachmentAttached({required this.images, super.visionSupported});

  final List<PickedImage> images;

  @override
  bool operator ==(Object other) =>
      other is AttachmentAttached &&
      identical(other.images, images) &&
      other.visionSupported == visionSupported;

  @override
  int get hashCode => Object.hash(identityHashCode(images), visionSupported);
}

/// One-shot hints the composer asks the host page to surface (snackbar /
/// settings deep-link), mirroring the voice [VoiceHint] pattern.
enum AttachHint {
  /// Camera permission denied — guide to system Settings (#10).
  cameraPermissionDenied,

  /// Pick/compress failed for some other reason.
  pickFailed,
}
