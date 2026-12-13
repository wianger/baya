libghostty-vt from libghostty-rs (uzaaft/libghostty-rs at 0d92d01e), for
libghostty-vt 1.1.0, with one addition for Collie: `Terminal::primary_history`
(and `terminal::History`), calling `ghostty_terminal_primary_history`, which
the patch `vendor/libghostty-vt-sys/patches/0001-primary-history-accounting.patch`
adds to Ghostty's C API.
