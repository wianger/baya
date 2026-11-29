part of 'terminal_page.dart';

/// Keys mode: the phone's keyboard typing straight into the terminal. An
/// invisible field holds a marker the keyboard edits: what is added goes in
/// as typed, what is taken away as Backspace; hardware keys go as their
/// sequences.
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
  /// What the field holds between keys: something to delete.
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
      // Ctrl+letter from a hardware keyboard.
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
          enableSuggestions: false,
          keyboardType: TextInputType.visiblePassword,
          maxLines: null,
          onChanged: _changed,
        ),
      ),
    ),
  );
}

/// The terminals of one place (a space, a folder) as tabs: the agent's and
/// the shells beside it; the one shown is marked.
class _Tabs extends StatelessWidget {
  const _Tabs({
    required this.terminals,
    required this.current,
    required this.onPick,
    required this.onClose,
  });

  final List<HerdrTerminal> terminals;
  final String current;
  final ValueChanged<HerdrTerminal> onPick;
  final ValueChanged<HerdrTerminal> onClose;

  @override
  Widget build(BuildContext context) {
    return SizedBox(
      height: 44,
      child: ListView(
        key: const Key('terminal-tabs'),
        scrollDirection: Axis.horizontal,
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
        children: [
          for (final terminal in terminals)
            Padding(
              padding: const EdgeInsets.only(right: 6),
              child: _Tab(
                terminal: terminal,
                selected: terminal.address == current,
                onPick: () => onPick(terminal),
                onClose: () => onClose(terminal),
              ),
            ),
        ],
      ),
    );
  }
}

/// One terminal: what it is, its name, and a way to close it, centred.
class _Tab extends StatelessWidget {
  const _Tab({
    required this.terminal,
    required this.selected,
    required this.onPick,
    required this.onClose,
  });

  final HerdrTerminal terminal;
  final bool selected;
  final VoidCallback onPick;
  final VoidCallback onClose;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    return Material(
      key: ValueKey('terminal-tab-${terminal.address}'),
      // The one shown: a tint and a ring, its words still read.
      color: selected ? colors.accent.withValues(alpha: .14) : colors.inputFill,
      shape: StadiumBorder(
        side: BorderSide(
          color: selected ? colors.accent.withValues(alpha: .6) : colors.border,
        ),
      ),
      clipBehavior: Clip.antiAlias,
      child: InkWell(
        onTap: onPick,
        child: Padding(
          padding: const EdgeInsets.only(left: 10),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(
                // An agent says what it is doing; a shell doesn't.
                terminal.status?.app != null
                    ? LucideIcons.bot
                    : LucideIcons.squareTerminal,
                size: 14,
                color: colors.muted2,
              ),
              const SizedBox(width: 6),
              ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: 160),
                child: Text(
                  terminal.label,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: context.typo.sansBody.copyWith(
                    fontSize: BayaType.footnote,
                    color: colors.text,
                    height: 1,
                  ),
                ),
              ),
              const SizedBox(width: 6),
              // Its close: plain to see, set apart from the name.
              Container(width: 1, height: 16, color: colors.border),
              InkResponse(
                key: ValueKey('terminal-tab-close-${terminal.address}'),
                onTap: onClose,
                radius: 18,
                child: Semantics(
                  button: true,
                  label: context.l10n.closeTerminal(terminal.label),
                  child: Padding(
                    padding: const EdgeInsets.fromLTRB(6, 4, 10, 4),
                    child: Icon(LucideIcons.x, size: 16, color: colors.text),
                  ),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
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
    // Agents' prompts pick by number or y/n, confirm with Enter.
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

/// The phone's way to type: a line written with the phone's keyboard, sent
/// with Enter; or, toggled, keys straight into the terminal.
class _Composer extends StatelessWidget {
  const _Composer({
    required this.mode,
    required this.controller,
    required this.focus,
    required this.onSubmit,
    required this.onToggle,
  });

  final _Input mode;
  final TextEditingController controller;
  final FocusNode focus;
  final VoidCallback onSubmit;
  final VoidCallback onToggle;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    final composing = mode == _Input.compose;
    return Container(
      padding: const EdgeInsets.fromLTRB(8, 4, 8, 8),
      color: colors.bg,
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.end,
        children: [
          IconButton(
            key: const Key('terminal-input-mode'),
            tooltip: composing ? l10n.typeIntoTerminal : l10n.composeLine,
            onPressed: onToggle,
            icon: Icon(
              composing ? LucideIcons.keyboard : LucideIcons.messageSquareText,
              size: 20,
            ),
          ),
          Expanded(
            child: AnimatedSwitcher(
              duration: BayaMotion.fast,
              child: composing
                  ? TextField(
                      key: const Key('terminal-compose'),
                      controller: controller,
                      focusNode: focus,
                      minLines: 1,
                      maxLines: 4,
                      // Enter is a new line; the send button sends.
                      keyboardType: TextInputType.multiline,
                      textInputAction: TextInputAction.newline,
                      style: context.typo.sansBody.copyWith(
                        fontSize: BayaType.body,
                      ),
                      decoration: InputDecoration(
                        isDense: true,
                        hintText: l10n.terminalComposeHint,
                        contentPadding: const EdgeInsets.symmetric(
                          horizontal: 16,
                          vertical: 11,
                        ),
                        border: OutlineInputBorder(
                          borderRadius: BorderRadius.circular(22),
                          borderSide: BorderSide.none,
                        ),
                        filled: true,
                        fillColor: colors.inputFill,
                      ),
                    )
                  : Padding(
                      key: const Key('terminal-keys-mode'),
                      padding: const EdgeInsets.symmetric(vertical: 12),
                      child: Text(
                        l10n.typingIntoTerminal,
                        style: context.typo.sansBody.copyWith(
                          fontSize: BayaType.footnote,
                          color: colors.muted,
                        ),
                      ),
                    ),
            ),
          ),
          if (composing)
            Padding(
              padding: const EdgeInsets.only(left: 6),
              child: IconButton.filled(
                key: const Key('terminal-send'),
                tooltip: l10n.sendMessage,
                style: IconButton.styleFrom(
                  backgroundColor: colors.text,
                  foregroundColor: colors.bg,
                ),
                onPressed: onSubmit,
                icon: const Icon(LucideIcons.cornerDownLeft, size: 18),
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

/// The keys a phone keyboard lacks: Esc, Tab, Ctrl and Alt (for the next
/// key), arrows, and the symbols shells want most.
class _KeyBar extends StatelessWidget {
  const _KeyBar({
    required this.ctrl,
    required this.alt,
    required this.onCtrl,
    required this.onAlt,
    required this.onKey,
    required this.onText,
  });

  final bool ctrl;
  final bool alt;
  final VoidCallback onCtrl;
  final VoidCallback onAlt;
  final ValueChanged<_Key> onKey;
  final ValueChanged<String> onText;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    Widget key(
      String label, {
      required VoidCallback onTap,
      bool on = false,
      IconData? icon,
      String? semanticsLabel,
      Key? id,
    }) {
      final child = Container(
        constraints: const BoxConstraints(minWidth: 44),
        height: 36,
        alignment: Alignment.center,
        padding: const EdgeInsets.symmetric(horizontal: 10),
        child: icon != null
            ? Icon(icon, size: 18, color: on ? colors.bg : colors.text)
            : Text(
                label,
                style: context.typo.monoSmall.copyWith(
                  fontSize: BayaType.footnote,
                  fontWeight: FontWeight.w600,
                  color: on ? colors.bg : colors.text,
                ),
              ),
      );
      final spoken = semanticsLabel ?? label;
      return Padding(
        padding: const EdgeInsets.symmetric(horizontal: 2.5),
        child: Semantics(
          button: true,
          toggled: on ? true : null,
          label: spoken,
          excludeSemantics: true,
          child: Tooltip(
            message: spoken,
            child: Material(
              color: on ? colors.text : colors.inputFill,
              shape: const StadiumBorder(),
              child: InkWell(
                key: id,
                customBorder: const StadiumBorder(),
                onTap: onTap,
                child: child,
              ),
            ),
          ),
        ),
      );
    }

    return DecoratedBox(
      decoration: BoxDecoration(
        color: colors.bg,
        border: Border(top: BorderSide(color: colors.border)),
      ),
      child: SizedBox(
        height: 48,
        child: ListView(
          key: const Key('terminal-keys'),
          scrollDirection: Axis.horizontal,
          padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 6),
          children: [
            key('esc', onTap: () => onKey(_Key.escape)),
            key(
              'ctrl',
              id: const Key('terminal-key-ctrl'),
              on: ctrl,
              onTap: onCtrl,
            ),
            key('alt', on: alt, onTap: onAlt),
            key('tab', onTap: () => onKey(_Key.tab)),
            key(
              '^C',
              id: const Key('terminal-key-interrupt'),
              semanticsLabel: 'Ctrl+C',
              onTap: () => onText('\x03'),
            ),
            key(
              '←',
              icon: LucideIcons.arrowLeft,
              semanticsLabel: 'Left arrow',
              onTap: () => onKey(_Key.left),
            ),
            key(
              '↑',
              icon: LucideIcons.arrowUp,
              semanticsLabel: 'Up arrow',
              onTap: () => onKey(_Key.up),
            ),
            key(
              '↓',
              icon: LucideIcons.arrowDown,
              semanticsLabel: 'Down arrow',
              onTap: () => onKey(_Key.down),
            ),
            key(
              '→',
              icon: LucideIcons.arrowRight,
              semanticsLabel: 'Right arrow',
              onTap: () => onKey(_Key.right),
            ),
            for (final symbol in const ['/', '-', '|', '~', '*', r'$'])
              key(symbol, onTap: () => onText(symbol)),
            key('home', onTap: () => onKey(_Key.home)),
            key('end', onTap: () => onKey(_Key.end)),
            key('pgup', onTap: () => onKey(_Key.pageUp)),
            key('pgdn', onTap: () => onKey(_Key.pageDown)),
          ],
        ),
      ),
    );
  }
}

/// The keys a phone keyboard lacks, as the key bar and keys mode send them.
enum _Key {
  escape,
  tab,
  enter,
  backspace,
  up,
  down,
  right,
  left,
  home,
  end,
  pageUp,
  pageDown,
  delete;

  /// Its bytes; arrows in the program's cursor mode (`application`: SS3,
  /// as vim and less ask for), [alt] as a leading Esc.
  String sequence({required bool alt, bool application = false}) {
    final arrow = application ? '\x1bO' : '\x1b[';
    final out = switch (this) {
      escape => '\x1b',
      tab => '\t',
      enter => '\r',
      backspace => '\x7f',
      up => '${arrow}A',
      down => '${arrow}B',
      right => '${arrow}C',
      left => '${arrow}D',
      home => '${arrow}H',
      end => '${arrow}F',
      pageUp => '\x1b[5~',
      pageDown => '\x1b[6~',
      delete => '\x1b[3~',
    };
    return alt ? '\x1b$out' : out;
  }
}

/// The private modes a program set that change what a drag means: the
/// alternate screen (a full-screen program), mouse reporting, SGR codes.
@visibleForTesting
class ScreenModes {
  bool alt = false;
  bool mouse = false;
  bool sgr = false;

  /// Arrows in application mode (DECCKM).
  bool cursorKeys = false;

  /// Pastes wrapped so the program takes them as one (2004).
  bool bracketedPaste = false;

  static final _set = RegExp(r'\x1b\[\?([\d;]+)([hl])');
  String _tail = '';

  void reset() {
    alt = false;
    mouse = false;
    sgr = false;
    cursorKeys = false;
    bracketedPaste = false;
    _tail = '';
  }

  void feed(List<int> bytes) {
    // Latin-1 keeps every byte one character: the escapes are ASCII.
    final text = _tail + String.fromCharCodes(bytes);
    for (final m in _set.allMatches(text)) {
      final on = m.group(2) == 'h';
      for (final mode in m.group(1)!.split(';')) {
        switch (mode) {
          case '47' || '1047' || '1049':
            alt = on;
          case '9' || '1000' || '1002' || '1003':
            mouse = on;
          case '1006':
            sgr = on;
          case '1':
            cursorKeys = on;
          case '2004':
            bracketedPaste = on;
        }
      }
    }
    // An escape cut across two chunks is read with the next one.
    final cut = text.lastIndexOf('\x1b');
    _tail = cut >= 0 && text.length - cut < 24 ? text.substring(cut) : '';
  }
}
