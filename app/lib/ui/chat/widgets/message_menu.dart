/// Reading an answer aloud: its Markdown as words, and their language.
library;

/// Markdown as plain words to read aloud: code blocks named, marks dropped.
String speechText(String markdown) {
  final placeholder = speechLanguage(markdown) == 'zh-CN'
      ? ' 代码块 '
      : ' code block ';
  return markdown
      .replaceAll(RegExp(r'```[\s\S]*?```'), placeholder)
      .replaceAll(RegExp('[`*_>#~-]'), ' ')
      .replaceAll(RegExp(r'\s+'), ' ')
      .trim();
}

String speechLanguage(String text) =>
    RegExp('[㐀-鿿]').hasMatch(text) ? 'zh-CN' : 'en-US';
