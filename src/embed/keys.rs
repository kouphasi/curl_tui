//! crossterm の入力イベントを、xterm 互換の端末がアプリに送るバイト列へ変換する。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use vt100::{MouseProtocolEncoding, MouseProtocolMode};

/// `application_cursor` は矢印キーを `ESC O A` 形式で送るモード (DECCKM)。
pub fn encode_key(key: KeyEvent, application_cursor: bool) -> Option<Vec<u8>> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    // xterm の修飾キー番号
    let modifier = 1 + shift as u8 + 2 * alt as u8 + 4 * ctrl as u8;

    let letter = |c: char| {
        if modifier > 1 {
            format!("\x1b[1;{modifier}{c}")
        } else if application_cursor {
            format!("\x1bO{c}")
        } else {
            format!("\x1b[{c}")
        }
    };
    let tilde = |n: u8| {
        if modifier > 1 {
            format!("\x1b[{n};{modifier}~")
        } else {
            format!("\x1b[{n}~")
        }
    };
    let special = match key.code {
        KeyCode::Up => letter('A'),
        KeyCode::Down => letter('B'),
        KeyCode::Right => letter('C'),
        KeyCode::Left => letter('D'),
        KeyCode::Home => letter('H'),
        KeyCode::End => letter('F'),
        KeyCode::Insert => tilde(2),
        KeyCode::Delete => tilde(3),
        KeyCode::PageUp => tilde(5),
        KeyCode::PageDown => tilde(6),
        KeyCode::BackTab => "\x1b[Z".to_string(),
        KeyCode::F(n @ 1..=4) => {
            let c = (b'P' + n - 1) as char;
            if modifier > 1 {
                format!("\x1b[1;{modifier}{c}")
            } else {
                format!("\x1bO{c}")
            }
        }
        KeyCode::F(n @ 5..=12) => tilde([15, 17, 18, 19, 20, 21, 23, 24][n as usize - 5]),
        _ => {
            // 1 文字分のキー。Alt は ESC を前に付けて表す
            let mut out = if alt { vec![0x1b] } else { Vec::new() };
            match key.code {
                KeyCode::Char(c) if ctrl => match control_byte(c) {
                    Some(b) => out.push(b),
                    None => out.extend(c.to_string().bytes()),
                },
                KeyCode::Char(c) => out.extend(c.to_string().bytes()),
                KeyCode::Enter => out.push(b'\r'),
                KeyCode::Tab => out.push(b'\t'),
                KeyCode::Esc => out.push(0x1b),
                KeyCode::Backspace => out.push(if ctrl { 0x08 } else { 0x7f }),
                _ => return None,
            }
            return Some(out);
        }
    };
    Some(special.into_bytes())
}

/// Ctrl と同時に押したときの制御文字。
fn control_byte(c: char) -> Option<u8> {
    Some(match c {
        'a'..='z' | 'A'..='Z' => c as u8 & 0x1f,
        ' ' | '@' | '2' => 0x00,
        '[' | '3' => 0x1b,
        // 従来の端末では Ctrl+\ ] ^ _ が Ctrl+4〜7 として届く
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '/' | '7' => 0x1f,
        '?' | '8' => 0x7f,
        _ => return None,
    })
}

pub fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    // 端末は改行を CR で送る
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed {
        // 貼り付けの終わりを示す列が本文にあると、続きがキー入力として実行されてしまう
        let text = text.replace('\x1b', "");
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.into_bytes()
    }
}

/// エディタがマウスを使っていて、`area` の中の操作なら変換する。
pub fn encode_mouse(
    mouse: MouseEvent,
    area: Rect,
    mode: MouseProtocolMode,
    encoding: MouseProtocolEncoding,
) -> Option<Vec<u8>> {
    if !area.contains(Position::new(mouse.column, mouse.row)) {
        return None;
    }
    let button = |b| match b {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
    };
    use MouseProtocolMode as M;
    let (code, release, wanted) = match mouse.kind {
        MouseEventKind::Down(b) => (button(b), false, mode != M::None),
        MouseEventKind::Up(b) => (button(b), true, !matches!(mode, M::None | M::Press)),
        MouseEventKind::Drag(b) => (
            button(b) + 32,
            false,
            matches!(mode, M::ButtonMotion | M::AnyMotion),
        ),
        MouseEventKind::Moved => (35, false, mode == M::AnyMotion),
        MouseEventKind::ScrollUp => (64, false, mode != M::None),
        MouseEventKind::ScrollDown => (65, false, mode != M::None),
        MouseEventKind::ScrollLeft => (66, false, mode != M::None),
        MouseEventKind::ScrollRight => (67, false, mode != M::None),
    };
    if !wanted {
        return None;
    }
    let mut mods = 0;
    for (modifier, bit) in [
        (KeyModifiers::SHIFT, 4),
        (KeyModifiers::ALT, 8),
        (KeyModifiers::CONTROL, 16),
    ] {
        if mouse.modifiers.contains(modifier) {
            mods += bit;
        }
    }
    let (x, y) = (mouse.column - area.x + 1, mouse.row - area.y + 1);
    if encoding == MouseProtocolEncoding::Sgr {
        let end = if release { 'm' } else { 'M' };
        return Some(format!("\x1b[<{};{x};{y}{end}", code + mods).into_bytes());
    }
    // 従来の形式は座標を 1 バイトで表すので、ASCII に収まる範囲だけ送る
    let code = if release { 3 } else { code };
    let coord = |v: u16| u8::try_from(v + 32).ok().filter(u8::is_ascii);
    Some(vec![
        0x1b,
        b'[',
        b'M',
        32 + code + mods,
        coord(x)?,
        coord(y)?,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(code: KeyCode, mods: KeyModifiers) -> Vec<u8> {
        encode_key(KeyEvent::new(code, mods), false).unwrap()
    }

    #[test]
    fn encodes_keys_like_xterm() {
        let none = KeyModifiers::NONE;
        let ctrl = KeyModifiers::CONTROL;
        assert_eq!(enc(KeyCode::Char('a'), none), b"a");
        assert_eq!(enc(KeyCode::Char('A'), KeyModifiers::SHIFT), b"A");
        assert_eq!(enc(KeyCode::Char('あ'), none), "あ".as_bytes());
        assert_eq!(enc(KeyCode::Char('w'), ctrl), b"\x17");
        assert_eq!(enc(KeyCode::Char('['), ctrl), b"\x1b");
        assert_eq!(enc(KeyCode::Char('x'), KeyModifiers::ALT), b"\x1bx");
        assert_eq!(enc(KeyCode::Esc, none), b"\x1b");
        assert_eq!(enc(KeyCode::Enter, none), b"\r");
        assert_eq!(enc(KeyCode::Backspace, none), b"\x7f");
        assert_eq!(enc(KeyCode::BackTab, KeyModifiers::SHIFT), b"\x1b[Z");
        assert_eq!(enc(KeyCode::Up, none), b"\x1b[A");
        assert_eq!(enc(KeyCode::Left, ctrl), b"\x1b[1;5D");
        assert_eq!(enc(KeyCode::Delete, none), b"\x1b[3~");
        assert_eq!(enc(KeyCode::F(1), none), b"\x1bOP");
        assert_eq!(enc(KeyCode::F(5), none), b"\x1b[15~");
        let up = KeyEvent::new(KeyCode::Up, none);
        assert_eq!(encode_key(up, true).unwrap(), b"\x1bOA");
    }

    #[test]
    fn paste_cannot_escape_from_brackets() {
        assert_eq!(encode_paste("a\nb", false), b"a\rb");
        assert_eq!(
            encode_paste("a\r\nb\x1b[201~:q", true),
            b"\x1b[200~a\rb[201~:q\x1b[201~"
        );
    }

    #[test]
    fn mouse_is_relative_to_the_area_and_respects_the_mode() {
        let area = Rect::new(10, 5, 20, 10);
        let at = |kind, column, row| MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        let down = MouseEventKind::Down(MouseButton::Left);
        let sgr = MouseProtocolEncoding::Sgr;
        let mode = MouseProtocolMode::ButtonMotion;
        assert_eq!(
            encode_mouse(at(down, 12, 5), area, mode, sgr).unwrap(),
            b"\x1b[<0;3;1M"
        );
        assert_eq!(encode_mouse(at(down, 2, 5), area, mode, sgr), None);
        let none = MouseProtocolMode::None;
        assert_eq!(encode_mouse(at(down, 12, 5), area, none, sgr), None);
        let default = MouseProtocolEncoding::Default;
        assert_eq!(
            encode_mouse(at(MouseEventKind::ScrollDown, 10, 5), area, mode, default).unwrap(),
            [0x1b, b'[', b'M', 97, 33, 33]
        );
    }
}
