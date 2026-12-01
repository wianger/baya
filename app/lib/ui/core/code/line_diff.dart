/// A line diff of two texts, grouped into hunks with a little context.
library;

import 'dart:isolate';

enum DiffKind { context, added, removed }

class DiffLine {
  const DiffLine(
    this.kind,
    this.text, {
    this.oldNumber,
    this.newNumber,
    this.spans,
  });

  final DiffKind kind;
  final String text;
  final int? oldNumber;
  final int? newNumber;

  /// Optional intra-line `[start, end)` character spans highlighting the exact
  /// modified words within paired removed/added lines.
  final List<(int, int)>? spans;
}

typedef DiffHunk = List<DiffLine>;

/// Lines past which the exact diff is skipped for one changed block.
const _maxCells = 1500000;

/// The hunks turning [oldText] into [newText]; a null [oldText] is a new
/// file. Unchanged runs longer than twice [context] are left out between
/// hunks. Lines are numbered from [firstLine], where the texts start.
List<DiffHunk> lineDiff(
  String? oldText,
  String newText, {
  int context = 3,
  int firstLine = 1,
}) {
  final a = oldText == null || oldText.isEmpty
      ? <String>[]
      : oldText.split('\n');
  final b = newText.isEmpty ? <String>[] : newText.split('\n');
  final lines = _diff(a, b, firstLine);
  final hunks = <DiffHunk>[];
  final changed = [
    for (var i = 0; i < lines.length; i++)
      if (lines[i].kind != DiffKind.context) i,
  ];
  if (changed.isEmpty) return hunks;
  var start = (changed.first - context).clamp(0, lines.length);
  var end = (changed.first + context + 1).clamp(0, lines.length);
  for (final index in changed.skip(1)) {
    if (index - context <= end) {
      end = (index + context + 1).clamp(0, lines.length);
    } else {
      hunks.add(lines.sublist(start, end));
      start = index - context;
      end = (index + context + 1).clamp(0, lines.length);
    }
  }
  hunks.add(lines.sublist(start, end));
  return [for (final h in hunks) _annotateIntraLineSpans(h)];
}

/// Runs [lineDiff] in a background isolate for large inputs to keep UI frames smooth.
Future<List<DiffHunk>> lineDiffAsync(
  String? oldText,
  String newText, {
  int context = 3,
  int firstLine = 1,
}) => Isolate.run(
  () => lineDiff(oldText, newText, context: context, firstLine: firstLine),
);

/// Computes lightweight prefix/suffix intra-line changed spans for adjacent
/// removed/added line pairs so `HunkLines` highlights the exact edited words.
DiffHunk _annotateIntraLineSpans(DiffHunk hunk) {
  final out = List<DiffLine>.from(hunk);
  var i = 0;
  while (i < out.length) {
    if (out[i].kind != DiffKind.removed) {
      i++;
      continue;
    }
    final remStart = i;
    while (i < out.length && out[i].kind == DiffKind.removed) {
      i++;
    }
    final addStart = i;
    while (i < out.length && out[i].kind == DiffKind.added) {
      i++;
    }
    final pairs = (addStart - remStart) < (i - addStart)
        ? (addStart - remStart)
        : (i - addStart);
    for (var p = 0; p < pairs; p++) {
      final rem = out[remStart + p];
      final add = out[addStart + p];
      if (rem.spans != null || add.spans != null) continue;
      final a = rem.text;
      final b = add.text;
      if (a == b || a.length > 1000 || b.length > 1000) continue;
      var pre = 0;
      final minLen = a.length < b.length ? a.length : b.length;
      while (pre < minLen && a.codeUnitAt(pre) == b.codeUnitAt(pre)) {
        pre++;
      }
      var suf = 0;
      while (suf < minLen - pre &&
          a.codeUnitAt(a.length - 1 - suf) ==
              b.codeUnitAt(b.length - 1 - suf)) {
        suf++;
      }
      if (pre == 0 && suf == 0) continue;
      final remEnd = a.length - suf;
      final addEnd = b.length - suf;
      if (remEnd > pre) {
        out[remStart + p] = DiffLine(
          rem.kind,
          rem.text,
          oldNumber: rem.oldNumber,
          newNumber: rem.newNumber,
          spans: [(pre, remEnd)],
        );
      }
      if (addEnd > pre) {
        out[addStart + p] = DiffLine(
          add.kind,
          add.text,
          oldNumber: add.oldNumber,
          newNumber: add.newNumber,
          spans: [(pre, addEnd)],
        );
      }
    }
  }
  return out;
}

List<DiffLine> _diff(List<String> a, List<String> b, int firstLine) {
  var prefix = 0;
  while (prefix < a.length && prefix < b.length && a[prefix] == b[prefix]) {
    prefix++;
  }
  var suffix = 0;
  while (suffix < a.length - prefix &&
      suffix < b.length - prefix &&
      a[a.length - 1 - suffix] == b[b.length - 1 - suffix]) {
    suffix++;
  }
  final out = <DiffLine>[];
  var oldNo = firstLine;
  var newNo = firstLine;
  void same(String text) => out.add(
    DiffLine(DiffKind.context, text, oldNumber: oldNo++, newNumber: newNo++),
  );
  void removed(String text) =>
      out.add(DiffLine(DiffKind.removed, text, oldNumber: oldNo++));
  void added(String text) =>
      out.add(DiffLine(DiffKind.added, text, newNumber: newNo++));

  for (var i = 0; i < prefix; i++) {
    same(a[i]);
  }
  final midA = a.sublist(prefix, a.length - suffix);
  final midB = b.sublist(prefix, b.length - suffix);
  final n = midA.length;
  final m = midB.length;
  if (n * m > _maxCells) {
    midA.forEach(removed);
    midB.forEach(added);
  } else {
    // Longest common subsequence, then walk it forwards.
    final width = m + 1;
    final table = List<int>.filled((n + 1) * width, 0);
    for (var i = n - 1; i >= 0; i--) {
      for (var j = m - 1; j >= 0; j--) {
        table[i * width + j] = midA[i] == midB[j]
            ? table[(i + 1) * width + j + 1] + 1
            : (table[(i + 1) * width + j] >= table[i * width + j + 1]
                  ? table[(i + 1) * width + j]
                  : table[i * width + j + 1]);
      }
    }
    var i = 0;
    var j = 0;
    while (i < n && j < m) {
      if (midA[i] == midB[j]) {
        same(midA[i]);
        i++;
        j++;
      } else if (table[(i + 1) * width + j] >= table[i * width + j + 1]) {
        removed(midA[i++]);
      } else {
        added(midB[j++]);
      }
    }
    while (i < n) {
      removed(midA[i++]);
    }
    while (j < m) {
      added(midB[j++]);
    }
  }
  for (var i = a.length - suffix; i < a.length; i++) {
    same(a[i]);
  }
  return out;
}

/// Lines added and removed across [hunks].
({int added, int removed}) diffStats(List<DiffHunk> hunks) {
  var added = 0;
  var removed = 0;
  for (final hunk in hunks) {
    for (final line in hunk) {
      if (line.kind == DiffKind.added) added++;
      if (line.kind == DiffKind.removed) removed++;
    }
  }
  return (added: added, removed: removed);
}
