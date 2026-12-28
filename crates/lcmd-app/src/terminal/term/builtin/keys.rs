//! Keyboard and mouse input to the bytes a terminal program expects.
//!
//! Pure functions of the key, the modifiers and the emulator's mode
//! (application cursor and keypad keys), so they are tested without a display.

use alacritty_terminal::term::TermMode;
use gtk::gdk::{Key, ModifierType};

/// The xterm modifier parameter (`1 + shift + 2 alt + 4 ctrl + 8 meta`), or
/// `None` without modifiers.
fn modifier_parameter(state: ModifierType) -> Option<u8> {
    let mut value = 0;
    if state.contains(ModifierType::SHIFT_MASK) {
        value |= 1;
    }
    if state.contains(ModifierType::ALT_MASK) {
        value |= 2;
    }
    if state.contains(ModifierType::CONTROL_MASK) {
        value |= 4;
    }
    if state.intersects(ModifierType::SUPER_MASK | ModifierType::META_MASK) {
        value |= 8;
    }
    (value != 0).then_some(value + 1)
}

/// `ESC [ <final>` or `ESC O <final>`, with the modifier parameter when the
/// key is modified (`ESC [ 1 ; m <final>`).
fn cursor_sequence(final_byte: char, modifier: Option<u8>, application: bool) -> Vec<u8> {
    match modifier {
        Some(modifier) => format!("\x1b[1;{modifier}{final_byte}").into_bytes(),
        None if application => format!("\x1bO{final_byte}").into_bytes(),
        None => format!("\x1b[{final_byte}").into_bytes(),
    }
}

/// `ESC [ <number> ~`, with the modifier parameter when modified.
fn tilde_sequence(number: u8, modifier: Option<u8>) -> Vec<u8> {
    match modifier {
        Some(modifier) => format!("\x1b[{number};{modifier}~").into_bytes(),
        None => format!("\x1b[{number}~").into_bytes(),
    }
}

/// The control character for `Ctrl` plus the character `c`, if there is one.
fn control_character(c: char) -> Option<u8> {
    match c {
        '@' | ' ' | '2' => Some(0x00),
        'a'..='z' => Some(c as u8 - b'a' + 1),
        'A'..='Z' => Some(c as u8 - b'A' + 1),
        '[' | '3' => Some(0x1b),
        '\\' | '4' => Some(0x1c),
        ']' | '5' => Some(0x1d),
        '^' | '6' => Some(0x1e),
        '_' | '7' | '/' => Some(0x1f),
        '8' | '?' => Some(0x7f),
        _ => None,
    }
}

/// The bytes for a key press that is not text for the input method (and not
/// a shortcut of the application), or `None` when the key produces nothing
/// (a modifier alone, an unknown key).
///
/// Plain printable keys are normally committed by the input method; they are
/// handled here too (`state` without Ctrl and Alt), for the case it does not
/// consume them.
#[must_use]
pub fn encode_key(key: Key, state: ModifierType, mode: TermMode) -> Option<Vec<u8>> {
    let modifier = modifier_parameter(state);
    let application = mode.contains(TermMode::APP_CURSOR);
    let keypad = mode.contains(TermMode::APP_KEYPAD);
    let alt = state.contains(ModifierType::ALT_MASK);
    let shift = state.contains(ModifierType::SHIFT_MASK);
    let function = |number: u8| -> Vec<u8> {
        match number {
            1..=4 => {
                let final_byte = char::from(b'O' + number);
                match modifier {
                    Some(modifier) => format!("\x1b[1;{modifier}{final_byte}").into_bytes(),
                    None => format!("\x1bO{final_byte}").into_bytes(),
                }
            }
            5 => tilde_sequence(15, modifier),
            6 => tilde_sequence(17, modifier),
            7 => tilde_sequence(18, modifier),
            8 => tilde_sequence(19, modifier),
            9 => tilde_sequence(20, modifier),
            10 => tilde_sequence(21, modifier),
            11 => tilde_sequence(23, modifier),
            _ => tilde_sequence(24, modifier),
        }
    };
    let bytes = match key {
        Key::KP_Enter if keypad && modifier.is_none() => b"\x1bOM".to_vec(),
        Key::Return | Key::KP_Enter | Key::ISO_Enter => with_alt(b"\r", alt),
        Key::Tab if shift => b"\x1b[Z".to_vec(),
        Key::ISO_Left_Tab => b"\x1b[Z".to_vec(),
        Key::Tab => with_alt(b"\t", alt),
        Key::BackSpace if state.contains(ModifierType::CONTROL_MASK) => with_alt(&[0x08], alt),
        Key::BackSpace => with_alt(&[0x7f], alt),
        Key::Escape => with_alt(b"\x1b", alt),
        Key::Up | Key::KP_Up => cursor_sequence('A', modifier, application),
        Key::Down | Key::KP_Down => cursor_sequence('B', modifier, application),
        Key::Right | Key::KP_Right => cursor_sequence('C', modifier, application),
        Key::Left | Key::KP_Left => cursor_sequence('D', modifier, application),
        Key::Home | Key::KP_Home => cursor_sequence('H', modifier, application),
        Key::End | Key::KP_End => cursor_sequence('F', modifier, application),
        Key::Insert | Key::KP_Insert => tilde_sequence(2, modifier),
        Key::Delete | Key::KP_Delete => tilde_sequence(3, modifier),
        Key::Page_Up | Key::KP_Page_Up => tilde_sequence(5, modifier),
        Key::Page_Down | Key::KP_Page_Down => tilde_sequence(6, modifier),
        Key::F1 => function(1),
        Key::F2 => function(2),
        Key::F3 => function(3),
        Key::F4 => function(4),
        Key::F5 => function(5),
        Key::F6 => function(6),
        Key::F7 => function(7),
        Key::F8 => function(8),
        Key::F9 => function(9),
        Key::F10 => function(10),
        Key::F11 => function(11),
        Key::F12 => function(12),
        _ => return encode_character(key, state, keypad),
    };
    Some(bytes)
}

fn with_alt(bytes: &[u8], alt: bool) -> Vec<u8> {
    let mut result = Vec::with_capacity(bytes.len() + 1);
    if alt {
        result.push(0x1b);
    }
    result.extend_from_slice(bytes);
    result
}

/// Keypad keys in application mode: `ESC O <letter>`.
fn application_keypad(key: Key) -> Option<u8> {
    Some(match key {
        Key::KP_0 => b'p',
        Key::KP_1 => b'q',
        Key::KP_2 => b'r',
        Key::KP_3 => b's',
        Key::KP_4 => b't',
        Key::KP_5 => b'u',
        Key::KP_6 => b'v',
        Key::KP_7 => b'w',
        Key::KP_8 => b'x',
        Key::KP_9 => b'y',
        Key::KP_Add => b'k',
        Key::KP_Subtract => b'm',
        Key::KP_Multiply => b'j',
        Key::KP_Divide => b'o',
        Key::KP_Decimal => b'n',
        _ => return None,
    })
}

fn encode_character(key: Key, state: ModifierType, keypad: bool) -> Option<Vec<u8>> {
    if keypad
        && !state.intersects(ModifierType::CONTROL_MASK | ModifierType::ALT_MASK)
        && let Some(letter) = application_keypad(key)
    {
        return Some(vec![0x1b, b'O', letter]);
    }
    let character = key.to_unicode()?;
    if character.is_control() {
        return None;
    }
    let control = state.contains(ModifierType::CONTROL_MASK);
    let alt = state.contains(ModifierType::ALT_MASK);
    // Ctrl+Alt with a character that is not an ASCII letter is AltGr on most
    // layouts: the character itself.
    let alt_gr = control && alt && !character.is_ascii_alphabetic();
    let mut bytes = Vec::new();
    if control && !alt_gr {
        bytes.push(control_character(character)?);
        return Some(with_alt(&bytes, alt));
    }
    if alt && !alt_gr {
        bytes.push(0x1b);
    }
    let mut buffer = [0; 4];
    bytes.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
    Some(bytes)
}

/// A mouse button or wheel step reported to the program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
    /// Motion without a button.
    None,
}

/// What the mouse did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    Motion,
}

/// The report for a mouse event at the zero-based cell (`column`, `line`), or
/// `None` when the mode does not report it. SGR (`1006`) is used when the
/// program asked for it, else the classic X10 encoding (limited to 223 cells).
#[must_use]
pub fn encode_mouse(
    button: MouseButton,
    action: MouseAction,
    column: usize,
    line: usize,
    state: ModifierType,
    mode: TermMode,
) -> Option<Vec<u8>> {
    if !mode.intersects(TermMode::MOUSE_MODE) {
        return None;
    }
    match action {
        MouseAction::Motion => {
            let any_motion = mode.contains(TermMode::MOUSE_MOTION);
            let drag = mode.contains(TermMode::MOUSE_DRAG) && button != MouseButton::None;
            if !any_motion && !drag {
                return None;
            }
        }
        MouseAction::Release if matches!(button, MouseButton::WheelUp | MouseButton::WheelDown) => {
            return None;
        }
        _ => {}
    }
    let mut code: u32 = match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::WheelUp => 64,
        MouseButton::WheelDown => 65,
        MouseButton::None => 3,
    };
    if state.contains(ModifierType::SHIFT_MASK) {
        code |= 4;
    }
    if state.contains(ModifierType::ALT_MASK) {
        code |= 8;
    }
    if state.contains(ModifierType::CONTROL_MASK) {
        code |= 16;
    }
    if action == MouseAction::Motion {
        code |= 32;
    }
    let (column, line) = (column + 1, line + 1);
    if mode.contains(TermMode::SGR_MOUSE) {
        let final_byte = if action == MouseAction::Release {
            'm'
        } else {
            'M'
        };
        return Some(format!("\x1b[<{code};{column};{line}{final_byte}").into_bytes());
    }
    // X10: a release is reported as button 3, coordinates are bytes + 32.
    if action == MouseAction::Release {
        code = (code & !3) | 3;
    }
    let to_byte = |value: usize| u8::try_from(value + 32).ok();
    Some(vec![
        0x1b,
        b'[',
        b'M',
        u8::try_from(code + 32).ok()?,
        to_byte(column)?,
        to_byte(line)?,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: ModifierType = ModifierType::empty();
    const PLAIN: TermMode = TermMode::empty();

    fn keys(key: Key, state: ModifierType, mode: TermMode) -> String {
        String::from_utf8(encode_key(key, state, mode).unwrap()).unwrap()
    }

    #[test]
    fn printable_keys_are_text() {
        assert_eq!(keys(Key::a, NONE, PLAIN), "a");
        assert_eq!(keys(Key::A, ModifierType::SHIFT_MASK, PLAIN), "A");
        assert_eq!(keys(Key::aogonek, NONE, PLAIN), "ą");
        assert_eq!(keys(Key::space, NONE, PLAIN), " ");
    }

    #[test]
    fn control_and_alt_combinations() {
        let ctrl = ModifierType::CONTROL_MASK;
        let alt = ModifierType::ALT_MASK;
        assert_eq!(keys(Key::c, ctrl, PLAIN), "\x03");
        assert_eq!(keys(Key::C, ctrl | ModifierType::SHIFT_MASK, PLAIN), "\x03");
        assert_eq!(keys(Key::a, ctrl, PLAIN), "\x01");
        assert_eq!(keys(Key::z, ctrl, PLAIN), "\x1a");
        assert_eq!(keys(Key::bracketleft, ctrl, PLAIN), "\x1b");
        assert_eq!(keys(Key::backslash, ctrl, PLAIN), "\x1c");
        assert_eq!(keys(Key::space, ctrl, PLAIN), "\0");
        assert_eq!(keys(Key::b, alt, PLAIN), "\x1bb");
        assert_eq!(keys(Key::d, ctrl | alt, PLAIN), "\x1b\x04");
        // AltGr on a Polish layout reports Ctrl+Alt with a letter that is not ASCII.
        assert_eq!(keys(Key::aogonek, ctrl | alt, PLAIN), "ą");
        assert_eq!(keys(Key::at, ctrl | alt, PLAIN), "@");
    }

    #[test]
    fn editing_keys() {
        assert_eq!(keys(Key::Return, NONE, PLAIN), "\r");
        assert_eq!(keys(Key::KP_Enter, NONE, PLAIN), "\r");
        assert_eq!(keys(Key::KP_Enter, NONE, TermMode::APP_KEYPAD), "\x1bOM");
        assert_eq!(keys(Key::Tab, NONE, PLAIN), "\t");
        assert_eq!(
            keys(Key::ISO_Left_Tab, ModifierType::SHIFT_MASK, PLAIN),
            "\x1b[Z"
        );
        assert_eq!(keys(Key::Tab, ModifierType::SHIFT_MASK, PLAIN), "\x1b[Z");
        assert_eq!(keys(Key::BackSpace, NONE, PLAIN), "\x7f");
        assert_eq!(
            keys(Key::BackSpace, ModifierType::CONTROL_MASK, PLAIN),
            "\x08"
        );
        assert_eq!(
            keys(Key::BackSpace, ModifierType::ALT_MASK, PLAIN),
            "\x1b\x7f"
        );
        assert_eq!(keys(Key::Escape, NONE, PLAIN), "\x1b");
        assert_eq!(keys(Key::Delete, NONE, PLAIN), "\x1b[3~");
        assert_eq!(keys(Key::Insert, NONE, PLAIN), "\x1b[2~");
        assert_eq!(keys(Key::Page_Up, NONE, PLAIN), "\x1b[5~");
        assert_eq!(keys(Key::Page_Down, NONE, PLAIN), "\x1b[6~");
    }

    #[test]
    fn cursor_keys_follow_the_application_mode() {
        assert_eq!(keys(Key::Up, NONE, PLAIN), "\x1b[A");
        assert_eq!(keys(Key::Down, NONE, TermMode::APP_CURSOR), "\x1bOB");
        assert_eq!(keys(Key::Left, NONE, TermMode::APP_CURSOR), "\x1bOD");
        assert_eq!(keys(Key::Home, NONE, PLAIN), "\x1b[H");
        assert_eq!(keys(Key::End, NONE, TermMode::APP_CURSOR), "\x1bOF");
        // Modified keys always use the CSI form with the parameter.
        assert_eq!(
            keys(Key::Right, ModifierType::CONTROL_MASK, TermMode::APP_CURSOR),
            "\x1b[1;5C"
        );
        assert_eq!(keys(Key::Left, ModifierType::ALT_MASK, PLAIN), "\x1b[1;3D");
        assert_eq!(
            keys(Key::End, ModifierType::CONTROL_MASK, PLAIN),
            "\x1b[1;5F"
        );
        assert_eq!(
            keys(Key::Delete, ModifierType::CONTROL_MASK, PLAIN),
            "\x1b[3;5~"
        );
    }

    #[test]
    fn function_keys() {
        assert_eq!(keys(Key::F1, NONE, PLAIN), "\x1bOP");
        assert_eq!(keys(Key::F4, NONE, PLAIN), "\x1bOS");
        assert_eq!(keys(Key::F5, NONE, PLAIN), "\x1b[15~");
        assert_eq!(keys(Key::F10, NONE, PLAIN), "\x1b[21~");
        assert_eq!(keys(Key::F12, NONE, PLAIN), "\x1b[24~");
        assert_eq!(keys(Key::F1, ModifierType::SHIFT_MASK, PLAIN), "\x1b[1;2P");
        assert_eq!(
            keys(Key::F5, ModifierType::CONTROL_MASK, PLAIN),
            "\x1b[15;5~"
        );
    }

    #[test]
    fn keypad_keys_are_digits_unless_the_application_asks() {
        assert_eq!(keys(Key::KP_5, NONE, PLAIN), "5");
        assert_eq!(keys(Key::KP_Add, NONE, PLAIN), "+");
        assert_eq!(keys(Key::KP_5, NONE, TermMode::APP_KEYPAD), "\x1bOu");
        assert_eq!(keys(Key::KP_Add, NONE, TermMode::APP_KEYPAD), "\x1bOk");
    }

    #[test]
    fn modifiers_alone_produce_nothing() {
        for key in [
            Key::Shift_L,
            Key::Control_L,
            Key::Alt_L,
            Key::Caps_Lock,
            Key::Super_L,
        ] {
            assert_eq!(encode_key(key, NONE, PLAIN), None);
        }
    }

    #[test]
    fn mouse_reports() {
        let click = TermMode::MOUSE_REPORT_CLICK;
        let sgr = click | TermMode::SGR_MOUSE;
        assert_eq!(
            encode_mouse(MouseButton::Left, MouseAction::Press, 0, 0, NONE, PLAIN),
            None,
            "no mouse mode"
        );
        assert_eq!(
            encode_mouse(MouseButton::Left, MouseAction::Press, 9, 4, NONE, sgr).unwrap(),
            b"\x1b[<0;10;5M"
        );
        assert_eq!(
            encode_mouse(MouseButton::Left, MouseAction::Release, 9, 4, NONE, sgr).unwrap(),
            b"\x1b[<0;10;5m"
        );
        assert_eq!(
            encode_mouse(MouseButton::WheelUp, MouseAction::Press, 0, 0, NONE, sgr).unwrap(),
            b"\x1b[<64;1;1M"
        );
        assert_eq!(
            encode_mouse(
                MouseButton::Right,
                MouseAction::Press,
                0,
                0,
                ModifierType::CONTROL_MASK,
                sgr
            )
            .unwrap(),
            b"\x1b[<18;1;1M"
        );
        assert_eq!(
            encode_mouse(MouseButton::Left, MouseAction::Press, 0, 0, NONE, click).unwrap(),
            [0x1b, b'[', b'M', 32, 33, 33]
        );
        assert_eq!(
            encode_mouse(MouseButton::Left, MouseAction::Release, 0, 0, NONE, click).unwrap(),
            [0x1b, b'[', b'M', 35, 33, 33]
        );
        // Out of the X10 range.
        assert_eq!(
            encode_mouse(MouseButton::Left, MouseAction::Press, 300, 0, NONE, click),
            None
        );
        // Motion needs the drag or motion mode.
        assert_eq!(
            encode_mouse(MouseButton::Left, MouseAction::Motion, 1, 1, NONE, sgr),
            None
        );
        assert_eq!(
            encode_mouse(
                MouseButton::Left,
                MouseAction::Motion,
                1,
                1,
                NONE,
                sgr | TermMode::MOUSE_DRAG
            )
            .unwrap(),
            b"\x1b[<32;2;2M"
        );
    }
}
