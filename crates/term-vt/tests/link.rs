//! Proves libghostty-vt was built by Zig and links on this platform.

use libghostty_vt::{Terminal, TerminalOptions};

#[test]
fn libghostty_vt_links_and_parses() {
    let mut terminal = Terminal::new(TerminalOptions {
        cols: 80,
        rows: 24,
        max_scrollback: 0,
    })
    .expect("terminal");
    terminal.vt_write(b"hello\r\nwide \xe4\xb8\xad");
    assert_eq!(terminal.cols().unwrap(), 80);
    assert_eq!(terminal.cursor_y().unwrap(), 1);
    assert_eq!(
        terminal.cursor_x().unwrap(),
        7,
        "CJK cell is two columns wide"
    );
}
