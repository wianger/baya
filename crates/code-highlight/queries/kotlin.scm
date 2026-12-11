;; Kotlin, for tree-sitter-kotlin-ng, which ships no highlight query: only
;; the captures code-highlight colours. Ours; the grammar is MIT.

[
  "abstract" "actual" "annotation" "as" "as?" "by" "catch" "class" "companion"
  "const" "constructor" "crossinline" "data" "do" "else" "enum" "expect"
  "external" "final" "finally" "for" "fun" "get" "if" "import" "in" "infix"
  "init" "inline" "inner" "interface" "internal" "is" "!is" "!in" "lateinit"
  "noinline" "object" "open" "operator" "out" "override" "package" "private"
  "protected" "public" "return" "sealed" "set" "suspend" "tailrec" "throw"
  "try" "typealias" "val" "value" "var" "vararg" "when" "where" "while"
  (this_expression) (super_expression)
] @keyword

(line_comment) @comment
(block_comment) @comment
(shebang) @comment

(string_literal) @string
(multiline_string_literal) @string
(character_literal) @string
(escape_sequence) @escape
(interpolation ["$" "${" "}"] @punctuation.special)

(number_literal) @number
(float_literal) @number
((identifier) @constant.builtin
  (#any-of? @constant.builtin "true" "false" "null"))
((identifier) @constant
  (#match? @constant "^[A-Z][A-Z0-9_]+$"))

(function_declaration name: (identifier) @function)
(call_expression (identifier) @function.call)
(call_expression (navigation_expression (identifier) @function.call .))

(class_declaration name: (identifier) @type)
(object_declaration name: (identifier) @type)
(type_alias type: (identifier) @type)
(user_type (identifier) @type)
(enum_entry (identifier) @constant)

(annotation "@" @attribute)
(annotation (user_type (identifier) @attribute))
(annotation (constructor_invocation (user_type (identifier) @attribute)))
(label) @label

(package_header (qualified_identifier) @module)
(import (qualified_identifier) @module)

[
  "!" "!!" "!=" "!==" "%" "%=" "&&" "*" "*=" "+" "++" "+=" "-" "--" "-=" "->"
  ".." "..<" "/" "/=" "<" "<=" "=" "==" "===" ">" ">=" "?:" "||" "::" "?."
] @operator

["(" ")" "[" "]" "{" "}" "," ";" ":" "."] @punctuation
