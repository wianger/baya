import 'dart:async';
import 'dart:convert';

import 'package:app/data/images/image_picker_service.dart';
import 'package:app/domain/session_state.dart';
import 'package:app/ui/chat/attachment/states/attachment_state.dart';
import 'package:app/ui/core/viewmodel/viewmodel.dart';

/// Drives image attachment for the composer: the picked-image preview and
/// whether the session's agent accepts images (its ACP prompt capabilities).
class AttachmentViewModel extends ViewModel<AttachmentState> {
  AttachmentViewModel(this._picker) : super(const AttachmentEmpty());

  final IImagePickerService _picker;

  final StreamController<AttachHint> _hints =
      StreamController<AttachHint>.broadcast();

  /// One-shot hints (permission denied / pick failed) for the host page.
  Stream<AttachHint> get hints => _hints.stream;

  bool get hasImage => state is AttachmentAttached;

  /// At most this many photos go with one message.
  static const maxImages = 9;

  List<PickedImage> get _attached => switch (state) {
    AttachmentAttached(:final images) => images,
    _ => const [],
  };

  /// Whether another photo can be added.
  bool get canAddImage => _attached.length < maxImages;

  // ---------------------------------------------------------------------------
  // Picking: each pick adds to what is attached.
  // ---------------------------------------------------------------------------

  Future<void> pickFromCamera() => _pick(() async {
    final one = await _picker.pickFromCamera();
    return [?one];
  });

  Future<void> pickFromGallery() {
    // Room left now: once picking, nothing reads as attached.
    final room = maxImages - _attached.length;
    return _pick(() => _picker.pickFromGallery(limit: room));
  }

  Future<void> _pick(Future<List<PickedImage>> Function() pick) async {
    if (state is AttachmentPicking || !canAddImage) return;
    final vision = state.visionSupported;
    final before = _attached;
    emit(AttachmentPicking(visionSupported: vision));
    void settle(List<PickedImage> images) => emit(
      images.isEmpty
          ? AttachmentEmpty(visionSupported: vision)
          : AttachmentAttached(images: images, visionSupported: vision),
    );
    try {
      final picked = await pick();
      settle([...before, ...picked].take(maxImages).toList());
    } on ImagePermissionDeniedException {
      settle(before);
      if (!_hints.isClosed) _hints.add(AttachHint.cameraPermissionDenied);
    } catch (_) {
      settle(before);
      if (!_hints.isClosed) _hints.add(AttachHint.pickFailed);
    }
  }

  /// Attach photos sent before, to send them again.
  void restore(List<MessageImage> images) {
    if (images.isEmpty) return;
    emit(
      AttachmentAttached(
        images: [
          for (final image in images)
            PickedImage(bytes: base64Decode(image.data), mime: image.mime),
        ],
        visionSupported: state.visionSupported,
      ),
    );
  }

  /// Discard the photo at [index] (the "X" on its preview).
  void removeImage(int index) {
    final images = [..._attached];
    if (index < 0 || index >= images.length) return;
    images.removeAt(index);
    emit(
      images.isEmpty
          ? AttachmentEmpty(visionSupported: state.visionSupported)
          : AttachmentAttached(
              images: images,
              visionSupported: state.visionSupported,
            ),
    );
  }

  /// Hand the attached photos to the send path as base64 [MessageImage]s
  /// and reset to empty.
  List<MessageImage> takeImagesForSend() {
    final images = _attached;
    if (images.isEmpty) return const [];
    emit(AttachmentEmpty(visionSupported: state.visionSupported));
    return [
      for (final image in images)
        MessageImage(data: base64Encode(image.bytes), mime: image.mime),
    ];
  }

  /// Whether the agent accepts images; null while unknown (don't gate).
  void setVision(bool? vision) => _setVision(vision);

  void _setVision(bool? vision) {
    if (vision == state.visionSupported) return;
    emit(switch (state) {
      AttachmentEmpty() => AttachmentEmpty(visionSupported: vision),
      AttachmentPicking() => AttachmentPicking(visionSupported: vision),
      AttachmentAttached(:final images) => AttachmentAttached(
        images: images,
        visionSupported: vision,
      ),
    });
  }

  @override
  void dispose() {
    unawaited(_hints.close());
    super.dispose();
  }
}
