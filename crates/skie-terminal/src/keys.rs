//! Translating GPUI keystrokes into the bytes a terminal program expects on stdin.

use gpui::Keystroke;

use crate::emulator::Modes;

/// Encodes `ks`, or returns `None` when it should not reach the program (Cmd shortcuts,
/// bare modifier presses, keys with no terminal meaning).
#[must_use]
pub fn encode(ks: &Keystroke, modes: Modes) -> Option<Vec<u8>> {
    let m = ks.modifiers;
    if m.platform || m.function && ks.key_char.is_none() && !is_named_key(&ks.key) {
        return None;
    }
    // xterm modifier parameter: 1 + shift(1) + alt(2) + ctrl(4).
    let param = 1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.control);
    let modified = param > 1;

    if let Some(code) = cursor_key(&ks.key) {
        return Some(if modified {
            format!("\x1b[1;{param}{code}").into_bytes()
        } else if modes.app_cursor {
            format!("\x1bO{code}").into_bytes()
        } else {
            format!("\x1b[{code}").into_bytes()
        });
    }
    if let Some(n) = tilde_key(&ks.key) {
        return Some(if modified {
            format!("\x1b[{n};{param}~").into_bytes()
        } else {
            format!("\x1b[{n}~").into_bytes()
        });
    }
    if let Some(code) = ss3_key(&ks.key) {
        return Some(if modified {
            format!("\x1b[1;{param}{code}").into_bytes()
        } else {
            format!("\x1bO{code}").into_bytes()
        });
    }

    match ks.key.as_str() {
        "enter" => {
            return Some(if m.alt {
                b"\x1b\r".to_vec()
            } else {
                b"\r".to_vec()
            });
        }
        "escape" => return Some(b"\x1b".to_vec()),
        "backspace" => {
            let mut out = Vec::new();
            if m.alt {
                out.push(0x1b);
            }
            out.push(if m.control { 0x08 } else { 0x7f });
            return Some(out);
        }
        "tab" => {
            return Some(if m.shift {
                b"\x1b[Z".to_vec()
            } else {
                b"\t".to_vec()
            });
        }
        "space" => return Some(control_or(m.control, m.alt, 0, b" ")),
        _ => {}
    }

    // Control characters: ctrl-a..z, ctrl-[ \ ] ^ _ and ctrl-space/@.
    if m.control && !m.platform {
        let mut chars = ks.key.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            let byte = match c.to_ascii_lowercase() {
                c @ 'a'..='z' => Some(c as u8 - b'a' + 1),
                '@' | '2' | ' ' => Some(0),
                '[' | '3' => Some(0x1b),
                '\\' | '4' => Some(0x1c),
                ']' | '5' => Some(0x1d),
                '^' | '6' => Some(0x1e),
                '_' | '7' | '/' => Some(0x1f),
                '8' => Some(0x7f),
                _ => None,
            };
            if let Some(b) = byte {
                return Some(if m.alt { vec![0x1b, b] } else { vec![b] });
            }
        }
    }

    // Printable text. `key_char` carries what the layout produced (dead keys, Option-compose,
    // shifted symbols); prefer it so international layouts type correctly.
    if let Some(text) = ks.key_char.as_deref().filter(|t| !t.is_empty()) {
        return Some(text.as_bytes().to_vec());
    }
    let mut chars = ks.key.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if !c.is_control() => {
            let mut out = Vec::new();
            if m.alt {
                out.push(0x1b);
            }
            out.extend_from_slice(c.to_string().as_bytes());
            Some(out)
        }
        _ => None,
    }
}

fn control_or(control: bool, alt: bool, ctl: u8, plain: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if alt {
        out.push(0x1b);
    }
    if control {
        out.push(ctl);
    } else {
        out.extend_from_slice(plain);
    }
    out
}

fn is_named_key(key: &str) -> bool {
    cursor_key(key).is_some() || tilde_key(key).is_some() || ss3_key(key).is_some()
}

fn cursor_key(key: &str) -> Option<char> {
    Some(match key {
        "up" => 'A',
        "down" => 'B',
        "right" => 'C',
        "left" => 'D',
        "home" => 'H',
        "end" => 'F',
        _ => return None,
    })
}

fn tilde_key(key: &str) -> Option<u8> {
    Some(match key {
        "insert" => 2,
        "delete" => 3,
        "pageup" => 5,
        "pagedown" => 6,
        "f5" => 15,
        "f6" => 17,
        "f7" => 18,
        "f8" => 19,
        "f9" => 20,
        "f10" => 21,
        "f11" => 23,
        "f12" => 24,
        _ => return None,
    })
}

fn ss3_key(key: &str) -> Option<char> {
    Some(match key {
        "f1" => 'P',
        "f2" => 'Q',
        "f3" => 'R',
        "f4" => 'S',
        _ => return None,
    })
}

/// Wraps pasted text for the program: bracketed-paste markers when it asked for them, and
/// bare `\n` turned into `\r` the way a terminal types Enter.
#[must_use]
pub fn paste_bytes(text: &str, modes: Modes) -> Vec<u8> {
    let body = text.replace("\r\n", "\r").replace('\n', "\r");
    if modes.bracketed_paste {
        // Strip any embedded end marker so pasted text can't break out of the paste.
        let body = body.replace("\x1b[201~", "");
        format!("\x1b[200~{body}\x1b[201~").into_bytes()
    } else {
        body.into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(s: &str) -> Option<Vec<u8>> {
        encode(&Keystroke::parse(s).unwrap(), Modes::default())
    }

    fn enc_app(s: &str) -> Option<Vec<u8>> {
        let modes = Modes {
            app_cursor: true,
            ..Modes::default()
        };
        encode(&Keystroke::parse(s).unwrap(), modes)
    }

    #[test]
    fn plain_characters_use_key_char() {
        assert_eq!(enc("a").unwrap(), b"a");
        assert_eq!(enc("shift-a->A").unwrap(), b"A");
        assert_eq!(enc("alt-s->ß").unwrap(), "ß".as_bytes());
        assert_eq!(enc("é").unwrap(), "é".as_bytes());
    }

    #[test]
    fn editing_keys() {
        assert_eq!(enc("enter").unwrap(), b"\r");
        assert_eq!(enc("backspace").unwrap(), [0x7f]);
        assert_eq!(enc("tab").unwrap(), b"\t");
        assert_eq!(enc("shift-tab").unwrap(), b"\x1b[Z");
        assert_eq!(enc("escape").unwrap(), b"\x1b");
        assert_eq!(enc("delete").unwrap(), b"\x1b[3~");
        assert_eq!(enc("pageup").unwrap(), b"\x1b[5~");
        assert_eq!(enc("space").unwrap(), b" ");
    }

    #[test]
    fn control_combinations() {
        assert_eq!(enc("ctrl-c").unwrap(), [3]);
        assert_eq!(enc("ctrl-d").unwrap(), [4]);
        assert_eq!(enc("ctrl-z").unwrap(), [26]);
        assert_eq!(enc("ctrl-[").unwrap(), [0x1b]);
        assert_eq!(enc("ctrl-\\").unwrap(), [0x1c]);
        assert_eq!(enc("ctrl-space").unwrap(), [0]);
        assert_eq!(enc("ctrl-alt-a").unwrap(), [0x1b, 1]);
    }

    #[test]
    fn alt_prefixes_escape() {
        assert_eq!(enc("alt-b").unwrap(), b"\x1bb");
        assert_eq!(enc("alt-enter").unwrap(), b"\x1b\r");
        assert_eq!(enc("alt-backspace").unwrap(), [0x1b, 0x7f]);
    }

    #[test]
    fn cursor_keys_follow_application_mode() {
        assert_eq!(enc("up").unwrap(), b"\x1b[A");
        assert_eq!(enc_app("up").unwrap(), b"\x1bOA");
        assert_eq!(enc("home").unwrap(), b"\x1b[H");
        assert_eq!(enc_app("end").unwrap(), b"\x1bOF");
        // Modified cursor keys always use the CSI 1;m form.
        assert_eq!(enc_app("ctrl-left").unwrap(), b"\x1b[1;5D");
        assert_eq!(enc("shift-right").unwrap(), b"\x1b[1;2C");
        assert_eq!(enc("alt-up").unwrap(), b"\x1b[1;3A");
    }

    #[test]
    fn function_keys() {
        assert_eq!(enc("f1").unwrap(), b"\x1bOP");
        assert_eq!(enc("f5").unwrap(), b"\x1b[15~");
        assert_eq!(enc("f12").unwrap(), b"\x1b[24~");
        assert_eq!(enc("shift-f5").unwrap(), b"\x1b[15;2~");
    }

    #[test]
    fn command_shortcuts_never_reach_the_program() {
        assert_eq!(enc("cmd-c"), None);
        assert_eq!(enc("cmd-v"), None);
        assert_eq!(enc("cmd-left"), None);
    }

    #[test]
    fn bare_modifiers_are_ignored() {
        assert_eq!(enc("shift"), None);
        assert_eq!(enc("ctrl"), None);
    }

    #[test]
    fn paste_wrapping() {
        let plain = Modes::default();
        assert_eq!(paste_bytes("a\nb\r\nc", plain), b"a\rb\rc");
        let bracketed = Modes {
            bracketed_paste: true,
            ..plain
        };
        assert_eq!(
            paste_bytes("ls\x1b[201~", bracketed),
            b"\x1b[200~ls\x1b[201~"
        );
    }
}
