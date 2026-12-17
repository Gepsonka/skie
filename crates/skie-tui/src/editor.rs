//! Editing text in the user's own editor.
//!
//! The text goes to a private temporary file, the editor runs on it with the terminal handed
//! over, and the file is read back afterwards. Nothing here touches the screen: the caller
//! suspends and restores the terminal around [`edit`].

use std::ffi::OsStr;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

/// Makes two edits in one process use different files.
static EDITS: AtomicU32 = AtomicU32::new(0);

/// What to run when neither `VISUAL` nor `EDITOR` is set.
const FALLBACK: &str = "vi";

/// The editor command to use: `visual`, else `editor`, else `vi`. Blank values are skipped.
pub fn resolve(visual: Option<&OsStr>, editor: Option<&OsStr>) -> String {
    [visual, editor]
        .into_iter()
        .flatten()
        .filter_map(OsStr::to_str)
        .map(str::trim)
        .find(|command| !command.is_empty())
        .unwrap_or(FALLBACK)
        .to_owned()
}

/// Open `text` in `editor` as a file named after `name`.
///
/// The editor is a program with optional arguments, split on spaces, so `code -w` works.
/// `Ok(Some(new))` when the text changed, `Ok(None)` when it did not, and an error saying what
/// failed otherwise.
///
/// # Errors
///
/// When no editor is configured, the file can't be written or read back, or the editor fails.
pub fn edit(editor: &str, name: &str, text: &str) -> Result<Option<String>, String> {
    let mut words = editor.split_whitespace();
    let program = words.next().ok_or("No editor is configured")?;
    let path = temp_path(name);
    write_private(&path, text)
        .map_err(|error| format!("Could not write {}: {error}", path.display()))?;
    let outcome = run(program, words, &path).and_then(|()| {
        fs::read_to_string(&path)
            .map_err(|error| format!("Could not read the edited file back: {error}"))
    });
    // The file may hold secrets (environment values); never leave it behind.
    drop(fs::remove_file(&path));
    let edited = outcome?;
    Ok((normalised(&edited) != normalised(text)).then_some(edited))
}

fn run<'a>(program: &str, args: impl Iterator<Item = &'a str>, path: &Path) -> Result<(), String> {
    let status = Command::new(program)
        .args(args)
        .arg(path)
        .status()
        .map_err(|error| format!("Could not start the editor `{program}`: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "The editor `{program}` exited with {status}; nothing was saved"
        ))
    }
}

/// A file name that is unique to this process and keeps the quadlet's extension, so editors
/// pick the right highlighting.
fn temp_path(name: &str) -> PathBuf {
    let safe: String = name
        .chars()
        .map(|letter| {
            if letter.is_ascii_alphanumeric() || matches!(letter, '.' | '-' | '_') {
                letter
            } else {
                '_'
            }
        })
        .collect();
    let count = EDITS.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("skie-{}-{count}-{safe}", std::process::id()))
}

#[cfg(unix)]
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(text.as_bytes())
}

#[cfg(not(unix))]
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(text.as_bytes())
}

/// Text without the differences editors introduce on their own: a final newline and CRLF.
fn normalised(text: &str) -> String {
    text.replace("\r\n", "\n").trim_end_matches('\n').to_owned()
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::{edit, normalised, resolve};

    #[test]
    fn visual_beats_editor_and_blank_values_are_skipped() {
        assert_eq!(
            resolve(Some(OsStr::new("nvim")), Some(OsStr::new("nano"))),
            "nvim"
        );
        assert_eq!(resolve(None, Some(OsStr::new("nano"))), "nano", "editor");
        assert_eq!(
            resolve(Some(OsStr::new("  ")), Some(OsStr::new("nano"))),
            "nano",
            "blank"
        );
        assert_eq!(resolve(None, None), "vi", "fallback");
    }

    #[test]
    fn a_final_newline_or_crlf_is_not_a_change() {
        assert_eq!(normalised("a\r\nb\n\n"), normalised("a\nb"));
    }

    #[test]
    fn a_missing_editor_is_an_error_not_a_panic() {
        assert!(edit("", "web.container", "x").is_err(), "empty command");
        let error = edit("definitely-not-an-editor-skie", "web.container", "x");
        assert!(
            error
                .as_ref()
                .is_err_and(|message| message.contains("Could not start")),
            "{error:?}"
        );
    }

    #[cfg(unix)]
    mod unix {
        use std::fs;
        use std::os::unix::fs::PermissionsExt as _;
        use std::path::{Path, PathBuf};

        use super::edit;

        /// An "editor" that is a script, so no terminal is needed.
        fn script(name: &str, body: &str) -> PathBuf {
            let path =
                std::env::temp_dir().join(format!("skie-test-{}-{name}", std::process::id()));
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write the script");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
            path
        }

        /// The editor command for a test script. It runs through `sh` rather than being executed
        /// itself: exec fails with "Text file busy" while another test thread's fork still holds
        /// the just-written file open.
        fn sh(script: &Path) -> String {
            format!("sh {}", script.display())
        }

        #[test]
        fn changed_text_comes_back_and_unchanged_text_does_not() {
            let appender = script("append", r#"printf 'Label=x\n' >> "$1""#);
            let changed = edit(&sh(&appender), "web.container", "[Container]\n");
            assert_eq!(
                changed,
                Ok(Some("[Container]\nLabel=x\n".to_owned())),
                "appended"
            );

            let noop = script("noop", "true");
            assert_eq!(
                edit(&sh(&noop), "web.container", "[Container]\n"),
                Ok(None),
                "untouched"
            );
            drop(fs::remove_file(appender));
            drop(fs::remove_file(noop));
        }

        #[test]
        fn the_editor_sees_the_text_in_a_private_file_that_is_cleaned_up() {
            let out = std::env::temp_dir().join(format!("skie-probe-{}", std::process::id()));
            let out = out.to_string_lossy();
            let probe = script(
                "probe",
                &format!(r#"cp -p "$1" "{out}.copy"; echo "$1" > "{out}.path""#),
            );
            let result = edit(&sh(&probe), "a b.container", "SECRET=1\n");
            assert_eq!(result, Ok(None), "the editor changed nothing");
            let read =
                |suffix: &str| fs::read_to_string(format!("{out}.{suffix}")).unwrap_or_default();
            // `cp -p` keeps the mode on GNU and BSD alike; `stat` cannot be used here, as its
            // flags differ (GNU `stat -f` reports the file system, not the file).
            let mode = fs::metadata(format!("{out}.copy"))
                .map(|metadata| format!("{:o}", metadata.permissions().mode() & 0o777))
                .unwrap_or_default();
            assert_eq!(mode, "600", "only the owner can read it");
            assert_eq!(read("copy"), "SECRET=1\n", "the editor was given the text");
            let path = read("path");
            assert!(
                path.trim().ends_with("a_b.container"),
                "named after the quadlet: {path}"
            );
            assert!(!Path::new(path.trim()).exists(), "removed afterwards");
            for suffix in ["copy", "path"] {
                drop(fs::remove_file(format!("{out}.{suffix}")));
            }
            drop(fs::remove_file(probe));
        }

        #[test]
        fn a_failing_editor_saves_nothing() {
            let failing = script("fail", r#"echo changed > "$1"; exit 3"#);
            let result = edit(&sh(&failing), "web.container", "x\n");
            assert!(
                result
                    .as_ref()
                    .is_err_and(|message| message.contains("nothing was saved")),
                "{result:?}"
            );
            drop(fs::remove_file(failing));
        }
    }
}
