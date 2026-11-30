import 'package:app/domain/contracts/repository.dart';

enum SessionFileKind { file, directory }

class SessionFileEntry {
  const SessionFileEntry({
    required this.name,
    required this.path,
    required this.kind,
    this.size,
    this.modifiedAt,
  });

  final String name;
  final String path;
  final SessionFileKind kind;
  final int? size;
  final DateTime? modifiedAt;
}

class SessionDirectoryListing {
  const SessionDirectoryListing({
    required this.root,
    required this.path,
    required this.parent,
    required this.entries,
    this.truncated = false,
  });

  final String root;
  final String path;
  final String? parent;
  final List<SessionFileEntry> entries;
  final bool truncated;
}

class SessionFileContent {
  const SessionFileContent({
    required this.name,
    required this.path,
    required this.size,
    required this.modifiedAt,
    required this.content,
    required this.binary,
    required this.truncated,
  });

  final String name;
  final String path;
  final int size;
  final DateTime? modifiedAt;
  final String? content;
  final bool binary;
  final bool truncated;
}

class SessionFilesFailure implements Exception {
  const SessionFilesFailure(this.message);
  final String message;

  @override
  String toString() => message;
}

class FileSearchHit {
  const FileSearchHit({
    required this.name,
    required this.path,
    required this.relativePath,
  });

  final String name;
  final String path;
  final String relativePath;
}

class FileGrepHit {
  const FileGrepHit({
    required this.path,
    required this.relativePath,
    required this.line,
    required this.column,
    required this.text,
  });

  final String path;
  final String relativePath;
  final int line;
  final int column;
  final String text;
}

abstract class ISessionFilesRepository extends Repository {
  Future<SessionDirectoryListing> browse({
    String? path,
    bool showHidden = false,
  });

  Future<SessionFileContent> read(String path);

  Future<SessionFileContent> write(
    String path,
    String content, {
    DateTime? expectedModifiedAt,
  }) => throw const SessionFilesFailure('File editing is not supported.');

  Future<List<FileSearchHit>> searchFiles(String query, {int limit = 100}) =>
      throw const SessionFilesFailure('File search is not supported.');

  Future<List<FileGrepHit>> grepFiles(String query, {int limit = 120}) =>
      throw const SessionFilesFailure('Code search is not supported.');
}
