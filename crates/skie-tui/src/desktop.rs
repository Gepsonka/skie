//! The little a terminal program needs from the desktop around it: the clipboard and the
//! browser.

use std::io::Write as _;
use std::process::{Command, Stdio};

use base64::Engine as _;

/// More than this does not go to the clipboard through the terminal: many drop it silently.
const MAX_ESCAPE: usize = 74_000;

/// Programs that put their input on the clipboard, with the variable that must be set for them.
const fn clipboard_programs() -> &'static [(&'static str, &'static [&'static str], &'static str)] {
    if cfg!(target_os = "macos") {
        &[("pbcopy", &[], "")]
    } else if cfg!(windows) {
        &[("clip.exe", &[], "")]
    } else {
        &[
            ("wl-copy", &[], "WAYLAND_DISPLAY"),
            ("xclip", &["-selection", "clipboard"], "DISPLAY"),
            ("xsel", &["--clipboard", "--input"], "DISPLAY"),
        ]
    }
}

/// Put `text` on the clipboard: with the system's own program, or by asking the terminal, which
/// also works over SSH.
///
/// # Errors
///
/// When the text is too long for the terminal and there is no program for it.
pub fn copy(text: &str) -> Result<(), String> {
    // Over SSH the program would fill the clipboard of the wrong computer.
    let remote = std::env::var_os("SSH_CONNECTION").is_some();
    if !remote {
        for (program, args, needs) in clipboard_programs() {
            if (needs.is_empty() || std::env::var_os(needs).is_some())
                && feed(program, args, text).is_ok()
            {
                return Ok(());
            }
        }
    }
    let escape = clipboard_escape(text)?;
    let mut out = std::io::stdout();
    out.write_all(escape.as_bytes())
        .and_then(|()| out.flush())
        .map_err(|error| format!("Could not reach the terminal: {error}"))
}

/// The escape sequence (OSC 52) that asks a terminal to put `text` on the clipboard.
fn clipboard_escape(text: &str) -> Result<String, String> {
    if text.len() > MAX_ESCAPE {
        return Err("That is too long to copy through the terminal: save it to a file".to_owned());
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(text);
    Ok(format!("\u{1b}]52;c;{encoded}\u{7}"))
}

fn feed(program: &str, args: &[&str], text: &str) -> std::io::Result<()> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut input) = child.stdin.take() {
        input.write_all(text.as_bytes())?;
    }
    if child.wait()?.success() {
        Ok(())
    } else {
        Err(std::io::Error::other("it failed"))
    }
}

/// Open a web address in the browser.
///
/// # Errors
///
/// When there is no browser to open it in.
pub fn open_url(url: &str) -> Result<(), String> {
    // Only what Skie itself makes gets here, but a shell must never see anything else.
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!("{url} is not a web address"));
    }
    let (program, args): (&str, &[&str]) = if cfg!(target_os = "macos") {
        ("open", &[])
    } else if cfg!(windows) {
        ("rundll32", &["url.dll,FileProtocolHandler"])
    } else {
        ("xdg-open", &[])
    };
    let mut child = Command::new(program)
        .args(args)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_error| format!("No browser to open {url} in"))?;
    // Collect it when it ends; some of these run as long as the browser does.
    std::thread::spawn(move || drop(child.wait()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{MAX_ESCAPE, clipboard_escape, open_url};

    #[test]
    fn the_terminal_is_asked_with_an_escape_sequence() {
        assert_eq!(
            clipboard_escape("hi").as_deref(),
            Ok("\u{1b}]52;c;aGk=\u{7}")
        );
        let long = "x".repeat(MAX_ESCAPE + 1);
        assert!(clipboard_escape(&long).is_err_and(|why| why.contains("file")));
    }

    #[test]
    fn only_web_addresses_are_opened() {
        assert!(open_url("file:///etc/passwd").is_err());
        assert!(open_url("-a Calculator").is_err());
    }
}
