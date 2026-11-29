// InputBar image wiring: attach button gating, preview +
// remove, send-with-image. Drives a real AttachmentViewModel + fakes.

import 'dart:convert';
import 'dart:typed_data';

import 'package:app/data/images/image_picker_service.dart';
import 'package:app/domain/session_state.dart';
import 'package:app/ui/chat/attachment/viewmodels/attachment_viewmodel.dart';
import 'package:app/ui/chat/widgets/input_bar.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:lucide_icons_flutter/lucide_icons_300.dart';

// 1×1 transparent PNG so Image.memory decodes cleanly in the test env.
final Uint8List _pngBytes = base64Decode(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==',
);

class _FakePicker implements IImagePickerService {
  PickedImage next = PickedImage(bytes: _pngBytes, mime: 'image/jpeg');
  @override
  Future<PickedImage?> pickFromCamera() async => next;
  @override
  Future<List<PickedImage>> pickFromGallery({required int limit}) async => [
    next,
    next,
  ];
}

void main() {
  late _FakePicker picker;
  late AttachmentViewModel vm;

  setUp(() {
    picker = _FakePicker();
    vm = AttachmentViewModel(picker);
  });

  tearDown(() => vm.dispose());

  Future<void> pumpBar(WidgetTester tester, {bool channelOpen = true}) {
    return tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: Align(
            alignment: Alignment.bottomCenter,
            child: InputBar(
              onSend: (text) {},
              attachment: vm,
              onOpenAttach: channelOpen ? () {} : null,
            ),
          ),
        ),
      ),
    );
  }

  testWidgets('attach button is present and enabled by default', (
    tester,
  ) async {
    await pumpBar(tester);
    await tester.pump();
    final btn = tester.widget<IconButton>(
      find.byKey(const Key('input-bar-attach')),
    );
    expect(btn.onPressed, isNotNull);
  });

  testWidgets('vision=false keeps attach open for files', (tester) async {
    vm.setVision(false);
    await pumpBar(tester);
    await tester.pump(); // resolve vision
    final btn = tester.widget<IconButton>(
      find.byKey(const Key('input-bar-attach')),
    );
    expect(btn.onPressed, isNotNull);
  });

  testWidgets('offline (null onOpenAttach) disables the attach button', (
    tester,
  ) async {
    await pumpBar(tester, channelOpen: false);
    await tester.pump();
    final btn = tester.widget<IconButton>(
      find.byKey(const Key('input-bar-attach')),
    );
    expect(btn.onPressed, isNull);
  });

  testWidgets('picking shows the preview + send icon; X removes it', (
    tester,
  ) async {
    await pumpBar(tester);
    await tester.pump();

    await vm.pickFromGallery();
    await tester.pump();

    expect(find.byKey(const Key('attach-preview')), findsOneWidget);
    expect(
      find.byIcon(LucideIcons300.arrowUp),
      findsOneWidget,
    ); // send-mode (#6)
    // More can join until there are nine.
    expect(
      tester
          .widget<IconButton>(find.byKey(const Key('input-bar-attach')))
          .onPressed,
      isNotNull,
    );
    expect(find.byKey(const Key('attach-remove-1')), findsOneWidget);

    await tester.tap(find.byKey(const Key('attach-remove-1')));
    await tester.pump();
    expect(find.byKey(const Key('attach-remove-1')), findsNothing);
    await tester.tap(find.byKey(const Key('attach-remove-0')));
    await tester.pump();
    expect(find.byKey(const Key('attach-preview')), findsNothing);
  });

  testWidgets(
    'send with an attached image + empty caption dispatches the image',
    (tester) async {
      List<MessageImage>? sent;
      String? sentText;
      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: Align(
              alignment: Alignment.bottomCenter,
              child: InputBar(
                attachment: vm,
                onOpenAttach: () {},
                onSend: (text) {
                  sentText = text;
                  sent = vm.takeImagesForSend(); // mirrors chat_page wiring
                },
              ),
            ),
          ),
        ),
      );
      await tester.pump();

      await vm.pickFromGallery();
      await tester.pumpAndSettle(); // let the send icon's switcher settle

      await tester.tap(find.byIcon(LucideIcons300.arrowUp));
      await tester.pump();

      expect(sentText, '');
      expect(sent, hasLength(2));
      expect(sent!.first.mime, 'image/jpeg');
    },
  );
}
