part of 'terminal_page.dart';

/// A terminal's history as far back as the computer keeps it, as plain
/// text: read-only, selectable, opening at the newest line.
class TerminalHistoryPage extends StatefulWidget {
  const TerminalHistoryPage({
    super.key,
    required this.title,
    required this.load,
    this.fontSize = 13,
  });

  final String title;
  final Future<String> Function() load;
  final double fontSize;

  @override
  State<TerminalHistoryPage> createState() => _TerminalHistoryPageState();
}

class _TerminalHistoryPageState extends State<TerminalHistoryPage> {
  late final Future<List<String>> _lines = widget.load().then(
    (text) => text.trimRight().split('\n'),
  );

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    final style = context.typo.mono.copyWith(
      fontSize: widget.fontSize,
      height: 1.35,
      color: colors.text,
    );
    return Scaffold(
      backgroundColor: colors.bg,
      appBar: BayaHeader(title: l10n.earlierOutput, subtitle: widget.title),
      body: FutureBuilder<List<String>>(
        future: _lines,
        builder: (context, snapshot) {
          if (snapshot.hasError) {
            return Center(
              child: Padding(
                padding: const EdgeInsets.all(32),
                child: Text(
                  '${snapshot.error}',
                  textAlign: TextAlign.center,
                  style: TextStyle(color: colors.muted),
                ),
              ),
            );
          }
          final lines = snapshot.data;
          if (lines == null) {
            return const Center(
              child: SizedBox.square(
                dimension: 22,
                child: CircularProgressIndicator(strokeWidth: 1.8),
              ),
            );
          }
          // Newest at the bottom, where it opens; only the lines on screen
          // are built, however long the history, and long lines wrap so wide
          // output is never clipped off-screen.
          return SelectionArea(
            child: ListView.builder(
              key: const Key('terminal-history'),
              reverse: true,
              padding: const EdgeInsets.fromLTRB(10, 8, 10, 24),
              itemCount: lines.length,
              itemBuilder: (_, i) =>
                  Text(lines[lines.length - 1 - i], style: style),
            ),
          );
        },
      ),
    );
  }
}
