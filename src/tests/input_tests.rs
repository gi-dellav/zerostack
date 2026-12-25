use crate::ui::input::InputEditor;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn press(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::empty())
}

fn type_str(editor: &mut InputEditor, s: &str) {
    for c in s.chars() {
        editor.handle_key(press(KeyCode::Char(c)));
    }
}

#[test]
fn typing_ascii_keeps_cursor_in_sync() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "hello");
    assert_eq!(editor.buffer.as_str(), "hello");
    assert_eq!(editor.cursor, 5);
}

#[test]
fn typing_multibyte_chars_does_not_panic() {
    // Regression for bug where `cursor += 1` (char step) was used with
    // `CompactString::insert(byte_idx, ch)` (byte boundary required).
    // Two Norwegian characters in a row were enough to trigger a panic.
    let mut editor = InputEditor::new();
    type_str(&mut editor, "på "); // used to panic on the space after 'å'
    assert_eq!(editor.buffer.as_str(), "på ");
    assert_eq!(editor.cursor, editor.buffer.len()); // cursor in bytes
}

#[test]
fn typing_mixed_ascii_and_multibyte() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "hei på deg så fin dag æøå");
    assert_eq!(editor.buffer.as_str(), "hei på deg så fin dag æøå");
    assert_eq!(editor.cursor, editor.buffer.len());
}

#[test]
fn backspace_after_multibyte_does_not_panic() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "å");
    editor.handle_key(press(KeyCode::Backspace));
    assert_eq!(editor.buffer.as_str(), "");
    assert_eq!(editor.cursor, 0);
}

#[test]
fn left_arrow_steps_one_char_not_one_byte() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "aåb");
    // cursor is after 'b', byte-idx 4 (a=1 + å=2 + b=1)
    assert_eq!(editor.cursor, 4);
    editor.handle_key(press(KeyCode::Left));
    // after 'å' → byte-idx 3
    assert_eq!(editor.cursor, 3);
    editor.handle_key(press(KeyCode::Left));
    // after 'a' → byte-idx 1 (skips the 2 bytes of 'å')
    assert_eq!(editor.cursor, 1);
}

#[test]
fn right_arrow_steps_one_char_not_one_byte() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "aåb");
    editor.cursor = 0;
    editor.handle_key(press(KeyCode::Right));
    assert_eq!(editor.cursor, 1); // after 'a'
    editor.handle_key(press(KeyCode::Right));
    assert_eq!(editor.cursor, 3); // after 'å' (skipped 2 bytes)
}

#[test]
fn enter_returns_buffer_and_resets() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "hei på");
    let out = editor.handle_key(press(KeyCode::Enter)).unwrap();
    assert_eq!(out.as_str(), "hei på");
    assert_eq!(editor.cursor, 0);
    assert_eq!(editor.buffer.as_str(), "");
}

#[test]
fn ctrl_left_jumps_to_prev_word_start() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "hello world");
    editor.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    assert_eq!(editor.cursor, 6); // start of "world"
    editor.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
    assert_eq!(editor.cursor, 0);
}

#[test]
fn ctrl_right_jumps_to_next_word_end() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "hello world");
    editor.cursor = 0;
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
    assert_eq!(editor.cursor, 5); // just past "hello"
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
    assert_eq!(editor.cursor, 11); // end of buffer
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn alt(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT)
}

/// Ctrl-U kills from the line start to the cursor, which is a BYTE offset:
/// slicing by chars used to keep/kill the wrong text with multi-byte input.
#[test]
fn ctrl_u_kills_before_cursor_with_multibyte_text() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "héllo wörld");
    // Cursor after "héllo " (7 bytes, 6 chars).
    editor.set_cursor("héllo ".len());
    editor.handle_key(ctrl('u'));
    assert_eq!(editor.buffer.as_str(), "wörld");
    assert_eq!(editor.cursor, 0);
    // The killed text is yankable verbatim.
    editor.set_cursor(editor.buffer.len());
    editor.handle_key(ctrl('y'));
    assert_eq!(editor.buffer.as_str(), "wörldhéllo ");
    assert_eq!(editor.cursor, editor.buffer.len());
}

/// Ctrl-K kills from the cursor to the end, by bytes.
#[test]
fn ctrl_k_kills_after_cursor_with_multibyte_text() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "日本語 text");
    editor.set_cursor("日本語".len());
    editor.handle_key(ctrl('k'));
    assert_eq!(editor.buffer.as_str(), "日本語");
    assert_eq!(editor.cursor, "日本語".len());
    editor.handle_key(ctrl('a'));
    editor.handle_key(ctrl('y'));
    assert_eq!(editor.buffer.as_str(), " text日本語");
}

/// Alt-Y replaces the just-yanked text (a byte count) with the previous kill.
#[test]
fn alt_y_cycles_kill_ring_with_multibyte_text() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "ünï");
    editor.handle_key(ctrl('u')); // kill ring: ["ünï"]
    type_str(&mut editor, "çø");
    editor.handle_key(ctrl('u')); // kill ring: ["çø", "ünï"]
    type_str(&mut editor, "→ ");
    editor.handle_key(ctrl('y'));
    assert_eq!(editor.buffer.as_str(), "→ çø");
    editor.handle_key(alt('y'));
    assert_eq!(editor.buffer.as_str(), "→ ünï");
    assert_eq!(editor.cursor, editor.buffer.len());
}

/// Ctrl-D deletes the char under the cursor (also when multi-byte).
#[test]
fn ctrl_d_deletes_forward() {
    let mut editor = InputEditor::new();
    type_str(&mut editor, "äbc");
    editor.handle_key(ctrl('a'));
    editor.handle_key(ctrl('d'));
    assert_eq!(editor.buffer.as_str(), "bc");
    assert_eq!(editor.cursor, 0);
}
