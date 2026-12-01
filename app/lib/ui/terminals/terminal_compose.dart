part of 'terminal_page.dart';

/// Herdr-style inline Compose card positioned directly above the twin floating
/// pills: borderless multiline editor, Paste & Paperclip on
/// bottom-left, solid accent circular Enter/Send button on bottom-right.
class _TerminalInlineComposer extends StatefulWidget {
  const _TerminalInlineComposer({
    this.host,
    this.sessionId,
    required this.onSend,
  });

  final HostConnection? host;
  final String? sessionId;
  final ValueChanged<String> onSend;

  @override
  State<_TerminalInlineComposer> createState() =>
      _TerminalInlineComposerState();
}

class _TerminalInlineComposerState extends State<_TerminalInlineComposer> {
  final _controller = TextEditingController();
  final _focus = FocusNode();
  bool _uploading = false;
  String? _status;
  VoiceInputViewModel? _voice;
  VoiceInputViewModel? _ownedVoice;
  StreamSubscription<String>? _voiceSub;
  bool _cancelArmed = false;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) _focus.requestFocus();
    });
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    VoiceInputViewModel? next;
    try {
      next = context.read<VoiceInputViewModel>();
    } catch (_) {
      // TerminalPage is pushed on the root Navigator outside `/chat`, so create
      // a self-owned VoiceInputViewModel when no ancestor provides one.
      _ownedVoice ??= VoiceInputViewModel(SpeechToTextService());
      next = _ownedVoice;
    }
    if (!identical(next, _voice)) {
      unawaited(_voiceSub?.cancel());
      _voice = next;
      _voiceSub = _voice?.transcripts.listen(_insertAtCursor);
    }
  }

  @override
  void dispose() {
    unawaited(_voiceSub?.cancel());
    if (_voice?.state is VoiceRecording) {
      unawaited(_voice!.cancel());
    }
    _ownedVoice?.dispose();
    _controller.dispose();
    _focus.dispose();
    super.dispose();
  }

  void _insertAtCursor(String text) {
    final clean = text.trim();
    if (clean.isEmpty || !mounted) return;
    final sel = _controller.selection;
    final current = _controller.text;
    final insertAt = sel.isValid ? sel.start : current.length;
    final endAt = sel.isValid ? sel.end : current.length;
    final prefix = insertAt > 0 && !current.substring(0, insertAt).endsWith(' ')
        ? ' '
        : '';
    final inserted = '$prefix$clean';
    final next = current.replaceRange(insertAt, endAt, inserted);
    _controller.value = TextEditingValue(
      text: next,
      selection: TextSelection.collapsed(offset: insertAt + inserted.length),
    );
  }

  Future<void> _paste() async {
    final data = await Clipboard.getData(Clipboard.kTextPlain);
    final text = data?.text;
    if (text == null || text.isEmpty || !mounted) return;
    final sel = _controller.selection;
    final current = _controller.text;
    final insertAt = sel.isValid ? sel.start : current.length;
    final endAt = sel.isValid ? sel.end : current.length;
    final next = current.replaceRange(insertAt, endAt, text);
    _controller.value = TextEditingValue(
      text: next,
      selection: TextSelection.collapsed(offset: insertAt + text.length),
    );
  }

  Future<void> _attachPhoto() async {
    final host = widget.host;
    final sessionId = widget.sessionId;
    if (host == null || sessionId == null || _uploading) return;
    final picked = await ImagePicker().pickImage(source: ImageSource.gallery);
    if (picked == null || !mounted) return;
    setState(() {
      _uploading = true;
      _status = null;
    });
    try {
      final file = File(picked.path);
      final size = await file.length();
      final transfer = FileTransfer(HostTransferLink(host, sessionId));
      final uploaded = await transfer.upload(
        PhoneFile(name: picked.name, size: size, read: file.openRead),
      );
      if (!mounted) return;
      final sep = _controller.text.isNotEmpty && !_controller.text.endsWith(' ')
          ? ' '
          : '';
      _controller.text = '${_controller.text}$sep${uploaded.path}';
      _controller.selection = TextSelection.collapsed(
        offset: _controller.text.length,
      );
    } catch (error) {
      if (mounted) setState(() => _status = '$error');
    } finally {
      if (mounted) setState(() => _uploading = false);
    }
  }

  void _submit() {
    final text = _controller.text;
    _controller.clear();
    widget.onSend(text);
  }

  @override
  Widget build(BuildContext context) {
    final voice = _voice;
    if (voice == null) return _buildComposer(context, null);
    return ListenableBuilder(
      listenable: voice,
      builder: (context, _) => _buildComposer(context, voice),
    );
  }

  Widget _buildComposer(BuildContext context, VoiceInputViewModel? voice) {
    final colors = context.colors;
    final dark = Theme.of(context).brightness == Brightness.dark;
    final l10n = context.l10n;
    final accent = context.colors.accent;
    final canAttach = widget.host != null && widget.sessionId != null;
    final listening =
        voice != null &&
        (voice.state is VoiceRecording || voice.state is VoiceTranscribing);

    return Padding(
      key: const Key('terminal-inline-composer'),
      padding: const EdgeInsets.fromLTRB(12, 4, 12, 4),
      child: Stack(
        children: [
          Container(
            decoration: BoxDecoration(
              color: colors.surface.withValues(alpha: dark ? 0.98 : 0.99),
              borderRadius: BorderRadius.circular(BayaRadius.xl),
              border: Border.all(color: colors.border),
              boxShadow: [
                BoxShadow(
                  color: Colors.black.withValues(alpha: dark ? 0.35 : 0.08),
                  blurRadius: 16,
                  offset: const Offset(0, 4),
                ),
              ],
            ),
            padding: const EdgeInsets.fromLTRB(14, 10, 10, 10),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                TextField(
                  key: const Key('terminal-compose'),
                  controller: _controller,
                  focusNode: _focus,
                  minLines: 1,
                  maxLines: 5,
                  showCursor: true,
                  cursorColor: accent,
                  keyboardType: TextInputType.multiline,
                  textInputAction: TextInputAction.newline,
                  style: context.typo.sansBody.copyWith(
                    fontSize: BayaType.body,
                    color: colors.text,
                  ),
                  decoration: const InputDecoration(
                    filled: false,
                    fillColor: Colors.transparent,
                    border: InputBorder.none,
                    enabledBorder: InputBorder.none,
                    focusedBorder: InputBorder.none,
                    disabledBorder: InputBorder.none,
                    errorBorder: InputBorder.none,
                    focusedErrorBorder: InputBorder.none,
                    isDense: true,
                    contentPadding: EdgeInsets.fromLTRB(2, 4, 4, 8),
                  ),
                ),
                if (_status != null)
                  Padding(
                    padding: const EdgeInsets.only(bottom: 6),
                    child: Text(
                      _status!,
                      style: context.typo.sansBody.copyWith(
                        fontSize: BayaType.caption,
                        color: colors.muted2,
                      ),
                    ),
                  ),
                Row(
                  children: [
                    IconButton(
                      key: const Key('terminal-compose-paste'),
                      tooltip: l10n.paste,
                      visualDensity: VisualDensity.compact,
                      onPressed: _paste,
                      icon: Icon(
                        LucideIcons.clipboardPaste,
                        size: 20,
                        color: colors.muted2,
                      ),
                    ),
                    if (canAttach)
                      IconButton(
                        key: const Key('terminal-compose-attach'),
                        tooltip: l10n.attachPhoto,
                        visualDensity: VisualDensity.compact,
                        onPressed: _uploading ? null : _attachPhoto,
                        icon: _uploading
                            ? const SizedBox(
                                width: 16,
                                height: 16,
                                child: CircularProgressIndicator(
                                  strokeWidth: 2,
                                ),
                              )
                            : Icon(
                                LucideIcons.paperclip,
                                size: 19,
                                color: colors.muted2,
                              ),
                      ),
                    const Spacer(),
                    if (voice != null)
                      VoiceHoldButton(
                        voice: voice,
                        onCancelArmed: (armed) =>
                            setState(() => _cancelArmed = armed),
                        onPermissionDenied: () =>
                            setState(() => _status = l10n.microphoneAccessOff),
                      ),
                    const SizedBox(width: 4),
                    GestureDetector(
                      key: const Key('terminal-send'),
                      onTap: _submit,
                      child: SizedBox.square(
                        dimension: 48,
                        child: Center(
                          child: Container(
                            width: 38,
                            height: 38,
                            decoration: BoxDecoration(
                              color: colors.text,
                              shape: BoxShape.circle,
                            ),
                            child: Icon(
                              LucideIcons300.arrowUp,
                              size: 18,
                              color: colors.bg,
                            ),
                          ),
                        ),
                      ),
                    ),
                  ],
                ),
              ],
            ),
          ),
          // While it listens, the chat's recording strip covers it.
          if (listening)
            Positioned.fill(
              child: IgnorePointer(
                child: Container(
                  decoration: BoxDecoration(
                    color: colors.surface,
                    borderRadius: BorderRadius.circular(BayaRadius.xl),
                    border: Border.all(color: colors.border),
                  ),
                  alignment: Alignment.center,
                  child: VoiceStrip(voice: voice, cancelArmed: _cancelArmed),
                ),
              ),
            ),
        ],
      ),
    );
  }
}

/// Direct raw keyboard input into the terminal: an invisible field holds a
/// marker the soft keyboard edits, forwarding typed characters and hardware
/// keys straight into the PTY.
class _RawKeys extends StatefulWidget {
  const _RawKeys({
    required this.focus,
    required this.onText,
    required this.onKey,
  });

  final FocusNode focus;
  final ValueChanged<String> onText;
  final ValueChanged<_Key> onKey;

  @override
  State<_RawKeys> createState() => _RawKeysState();
}

class _RawKeysState extends State<_RawKeys> {
  static const _marker = '  ';
  final _field = TextEditingController(text: _marker);

  @override
  void dispose() {
    _field.dispose();
    super.dispose();
  }

  void _changed(String value) {
    if (_field.value.composing.isValid && !_field.value.composing.isCollapsed) {
      return;
    }
    if (value.length < _marker.length) {
      for (var i = value.length; i < _marker.length; i++) {
        widget.onKey(_Key.backspace);
      }
    } else if (value.length > _marker.length) {
      final typed = value.substring(_marker.length).replaceAll('\n', '\r');
      widget.onText(typed);
    }
    _field.value = const TextEditingValue(
      text: _marker,
      selection: TextSelection.collapsed(offset: _marker.length),
    );
  }

  KeyEventResult _hardware(FocusNode node, KeyEvent event) {
    if (event is! KeyDownEvent && event is! KeyRepeatEvent) {
      return KeyEventResult.ignored;
    }
    final key = switch (event.logicalKey) {
      LogicalKeyboardKey.escape => _Key.escape,
      LogicalKeyboardKey.tab => _Key.tab,
      LogicalKeyboardKey.enter || LogicalKeyboardKey.numpadEnter => _Key.enter,
      LogicalKeyboardKey.backspace => _Key.backspace,
      LogicalKeyboardKey.arrowUp => _Key.up,
      LogicalKeyboardKey.arrowDown => _Key.down,
      LogicalKeyboardKey.arrowLeft => _Key.left,
      LogicalKeyboardKey.arrowRight => _Key.right,
      LogicalKeyboardKey.home => _Key.home,
      LogicalKeyboardKey.end => _Key.end,
      LogicalKeyboardKey.pageUp => _Key.pageUp,
      LogicalKeyboardKey.pageDown => _Key.pageDown,
      LogicalKeyboardKey.delete => _Key.delete,
      _ => null,
    };
    if (key == null) {
      final char = event.character;
      if (HardwareKeyboard.instance.isControlPressed &&
          char != null &&
          char.length == 1) {
        final code = char.toLowerCase().codeUnitAt(0);
        if (code >= 0x61 && code <= 0x7a) {
          widget.onText(String.fromCharCode(code - 0x60));
          return KeyEventResult.handled;
        }
      }
      return KeyEventResult.ignored;
    }
    widget.onKey(key);
    return KeyEventResult.handled;
  }

  @override
  Widget build(BuildContext context) => Positioned(
    left: 0,
    bottom: 0,
    width: 1,
    height: 1,
    child: Opacity(
      opacity: 0,
      child: Focus(
        onKeyEvent: _hardware,
        skipTraversal: true,
        child: TextField(
          key: const Key('terminal-raw-keys'),
          controller: _field,
          focusNode: widget.focus,
          autocorrect: false,
          keyboardType: TextInputType.text,
          maxLines: null,
          onChanged: _changed,
        ),
      ),
    ),
  );
}

/// When the program waits: what it asks, and answers as buttons.
class _Answers extends StatelessWidget {
  const _Answers({required this.status, required this.onAnswer});

  final TerminalStatus status;
  final ValueChanged<String> onAnswer;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    final answers = <(String, String, Key)>[
      ('1', '1', const Key('terminal-answer-1')),
      ('2', '2', const Key('terminal-answer-2')),
      ('3', '3', const Key('terminal-answer-3')),
      ('y', 'y', const Key('terminal-answer-y')),
      ('n', 'n', const Key('terminal-answer-n')),
      (l10n.enterKey, '\r', const Key('terminal-answer-enter')),
    ];
    return Container(
      key: const Key('terminal-answers'),
      width: double.infinity,
      padding: const EdgeInsets.fromLTRB(12, 10, 12, 8),
      decoration: BoxDecoration(
        color: colors.surface,
        border: Border(top: BorderSide(color: colors.border)),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Icon(
                LucideIcons.messageCircleQuestionMark,
                size: 16,
                color: colors.text,
              ),
              const SizedBox(width: 8),
              Expanded(
                child: Text(
                  status.message ?? l10n.terminalStateBlocked,
                  maxLines: 2,
                  overflow: TextOverflow.ellipsis,
                  style: context.typo.sansBody.copyWith(
                    fontSize: BayaType.footnote,
                    fontWeight: FontWeight.w600,
                    color: colors.text,
                  ),
                ),
              ),
            ],
          ),
          const SizedBox(height: 8),
          SingleChildScrollView(
            scrollDirection: Axis.horizontal,
            child: Row(
              children: [
                for (final (label, keys, key) in answers)
                  Padding(
                    padding: const EdgeInsets.only(right: 6),
                    child: OutlinedButton(
                      key: key,
                      style: OutlinedButton.styleFrom(
                        minimumSize: const Size(46, 40),
                        padding: const EdgeInsets.symmetric(horizontal: 14),
                        textStyle: context.typo.mono.copyWith(
                          fontSize: BayaType.subhead,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                      onPressed: () => onAnswer(keys),
                      child: Text(label),
                    ),
                  ),
              ],
            ),
          ),
        ],
      ),
    );
  }
}

class _Pill extends StatelessWidget {
  const _Pill({super.key, required this.text});
  final String text;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    return DecoratedBox(
      decoration: ShapeDecoration(
        color: colors.text,
        shape: const StadiumBorder(),
      ),
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 6),
        child: Text(
          text,
          style: context.typo.monoSmall.copyWith(
            fontSize: BayaType.caption,
            fontWeight: FontWeight.w600,
            color: colors.bg,
          ),
        ),
      ),
    );
  }
}

/// Above the screen: reconnecting, ended, or why it would not open.
class _Notice extends StatelessWidget {
  const _Notice({required this.online, required this.ended, this.error});

  final ValueListenable<bool>? online;
  final String? ended;
  final String? error;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    return ValueListenableBuilder<bool>(
      valueListenable: online ?? const _Always(),
      builder: (context, isOnline, _) {
        final text =
            error ??
            (ended != null
                ? l10n.terminalEnded(ended!)
                : (isOnline ? null : l10n.terminalReconnecting));
        return AnimatedSize(
          duration: BayaMotion.standard,
          curve: BayaMotion.enter,
          alignment: Alignment.topCenter,
          child: text == null
              ? const SizedBox(width: double.infinity)
              : Container(
                  key: const Key('terminal-notice'),
                  width: double.infinity,
                  padding: const EdgeInsets.symmetric(
                    horizontal: 16,
                    vertical: 8,
                  ),
                  color: context.colors.inputFill,
                  child: Text(
                    text,
                    style: context.typo.sansBody.copyWith(
                      fontSize: BayaType.footnote,
                      color: error != null
                          ? context.colors.error
                          : context.colors.muted2,
                    ),
                  ),
                ),
        );
      },
    );
  }
}

class _Always implements ValueListenable<bool> {
  const _Always();
  @override
  bool get value => true;
  @override
  void addListener(VoidCallback listener) {}
  @override
  void removeListener(VoidCallback listener) {}
}
