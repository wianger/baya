//! Proves libghostty-vt was built by Zig and links on this platform.

use libghostty_vt::Terminal;

#[test]
fn libghostty_vt_links_and_parses() {
    let mut terminal = Terminal::new(80, 24).expect("terminal");
    terminal.vt_write(b"hello\r\nwide \xe4\xb8\xad");
    assert_eq!(terminal.cols().unwrap(), 80);
    assert_eq!(terminal.cursor_y().unwrap(), 1);
    assert_eq!(
        terminal.cursor_x().unwrap(),
        7,
        "CJK cell is two columns wide"
    );
}
