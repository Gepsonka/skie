//! Answers the questions OpenSSH asks while it connects.
//!
//! OpenSSH has no option for a password; it asks a person, or the program named in `SSH_ASKPASS`.
//! Skie names itself there. The copy of Skie that OpenSSH starts (see [`run_helper`]) hands the
//! question to the Skie that is connecting, over a private socket, and prints the answer. So a
//! password is never on a command line, in an environment variable or in a file, and only ever
//! answers the question of the server it belongs to.

use std::{
    ffi::OsString,
    fmt::Write as _,
    io::{self, BufRead as _, BufReader, Read as _, Write as _},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{
    ssh::SshProblem,
    transport::{self, Conn, Listener},
};

const ENDPOINT: &str = "SKIE_ASKPASS_ENDPOINT";
const TOKEN: &str = "SKIE_ASKPASS_TOKEN";
/// OpenSSH questions are a few lines; anything longer is not one.
const MAX_QUESTION: u64 = 64 * 1024;
const QUESTION_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Serialize, Deserialize)]
struct Question {
    token: String,
    prompt: String,
}

#[derive(Serialize, Deserialize)]
struct Reply {
    answer: Option<String>,
}

/// What Skie may tell OpenSSH. `Debug` shows no secret.
#[derive(Clone, Default)]
pub struct Answers {
    /// Whether the server's password question may be answered with the secret, as opposed to the
    /// question for a key's passphrase.
    pub password: bool,
    /// The password, or the key's passphrase.
    pub secret: Option<String>,
    /// `user@host` as OpenSSH words it, for every name the server may go by. The password answers
    /// no other server, such as a jump host on the way.
    pub accounts: Vec<String>,
    /// A host key fingerprint the user has agreed to.
    pub trusted: Option<String>,
}

impl std::fmt::Debug for Answers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Answers")
            .field("password", &self.password)
            .field("secret", &self.secret.as_ref().map(|_| "<redacted>"))
            .field("accounts", &self.accounts)
            .field("trusted", &self.trusted)
            .finish()
    }
}

impl Answers {
    /// The answer to one question, or what is missing to answer it.
    fn answer(&self, prompt: &str) -> Result<String, SshProblem> {
        let prompt = prompt.trim();
        let lower = prompt.to_lowercase();
        if lower.contains("continue connecting") {
            return self.host_key(prompt);
        }
        if lower.starts_with("enter passphrase for") {
            return self.secret.clone().ok_or(SshProblem::PassphraseNeeded);
        }
        if self.password && self.is_password_question(prompt) {
            return self.secret.clone().ok_or(SshProblem::PasswordNeeded);
        }
        Err(SshProblem::Unsupported(printable(prompt)))
    }

    fn host_key(&self, prompt: &str) -> Result<String, SshProblem> {
        let fingerprint = prompt
            .split_whitespace()
            .find(|word| word.starts_with("SHA256:") || word.starts_with("MD5:"))
            .map(|word| word.trim_end_matches('.').to_owned());
        let Some(fingerprint) = fingerprint else {
            return Err(SshProblem::Unsupported(printable(prompt)));
        };
        if self.trusted.as_ref() == Some(&fingerprint) {
            // OpenSSH takes the fingerprint itself for a yes, and only if it is the right one.
            return Ok(fingerprint);
        }
        let host = prompt
            .split('\'')
            .nth(1)
            .map_or_else(String::new, printable);
        Err(SshProblem::UnknownHost { host, fingerprint })
    }

    /// `user@host's password:`, or `(user@host) Password:` where the server words the question.
    fn is_password_question(&self, prompt: &str) -> bool {
        let account = if let Some(account) = prompt.strip_suffix("'s password:") {
            account
        } else {
            let Some((account, question)) = prompt
                .strip_prefix('(')
                .and_then(|rest| rest.split_once(") "))
            else {
                return false;
            };
            let question = question.to_lowercase();
            // An expired password or a one-time code is something else.
            if !question.contains("password")
                || ["new", "one-time", "retype", "current"]
                    .iter()
                    .any(|other| question.contains(other))
            {
                return false;
            }
            account
        };
        self.accounts.iter().any(|known| known == account)
    }
}

/// Server-worded text without control characters, short enough to show.
fn printable(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(300)
        .collect()
}

/// The question side: listens for the helper while a connection lives.
pub struct Askpass {
    endpoint: PathBuf,
    token: String,
    program: PathBuf,
    shared: Arc<Shared>,
}

struct Shared {
    answers: Answers,
    token: String,
    stop: AtomicBool,
    /// The first question that could not be answered since [`Askpass::reset`].
    problem: Mutex<Option<SshProblem>>,
    /// Whether the secret has been given out since [`Askpass::reset`].
    used: AtomicBool,
}

impl std::fmt::Debug for Askpass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Askpass")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

impl Askpass {
    /// Starts answering at `endpoint`; `program` is what OpenSSH runs to ask.
    pub fn start(endpoint: PathBuf, program: PathBuf, answers: Answers) -> io::Result<Self> {
        let token = random_token()?;
        let listener = Listener::bind(&endpoint)?;
        let shared = Arc::new(Shared {
            answers,
            token: token.clone(),
            stop: AtomicBool::new(false),
            problem: Mutex::new(None),
            used: AtomicBool::new(false),
        });
        let worker = Arc::clone(&shared);
        thread::Builder::new()
            .name("skie-askpass".into())
            .spawn(move || {
                loop {
                    let accepted = listener.accept();
                    if worker.stop.load(Ordering::Relaxed) {
                        break;
                    }
                    match accepted {
                        // A question that breaks off is OpenSSH going away.
                        Ok((conn, _)) => drop(worker.serve(conn)),
                        Err(_) => thread::sleep(Duration::from_millis(50)),
                    }
                }
            })?;
        Ok(Self {
            endpoint,
            token,
            program,
            shared,
        })
    }

    /// Makes `command`, an OpenSSH, ask here instead of on the terminal.
    pub fn prepare(&self, command: &mut Command) {
        command
            .env("SSH_ASKPASS", &self.program)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env(ENDPOINT, &self.endpoint)
            .env(TOKEN, &self.token);
        // Before 8.4, OpenSSH only asks a program where it believes there is a screen.
        if std::env::var_os("DISPLAY").is_none() {
            command.env("DISPLAY", "skie");
        }
    }

    /// Forgets earlier questions, before a new login.
    pub fn reset(&self) {
        *lock(&self.shared.problem) = None;
        self.shared.used.store(false, Ordering::Relaxed);
    }

    pub fn problem(&self) -> Option<SshProblem> {
        lock(&self.shared.problem).clone()
    }

    pub fn secret_used(&self) -> bool {
        self.shared.used.load(Ordering::Relaxed)
    }
}

impl Drop for Askpass {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        // Wakes the thread, which then sees that it is over.
        drop(transport::connect(&self.endpoint));
    }
}

impl Shared {
    fn serve(&self, conn: Conn) -> io::Result<()> {
        conn.set_read_timeout(Some(QUESTION_TIMEOUT))?;
        conn.set_write_timeout(Some(QUESTION_TIMEOUT))?;
        let mut writer = conn.try_clone()?;
        let mut line = String::new();
        BufReader::new(conn.take(MAX_QUESTION)).read_line(&mut line)?;
        let question: Question = serde_json::from_str(&line)?;
        if question.token != self.token {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let answer = match self.answers.answer(&question.prompt) {
            Ok(answer) => {
                if self.answers.secret.as_ref() == Some(&answer) {
                    self.used.store(true, Ordering::Relaxed);
                }
                Some(answer)
            }
            Err(problem) => {
                lock(&self.problem).get_or_insert(problem);
                None
            }
        };
        let mut reply = serde_json::to_string(&Reply { answer })?;
        reply.push('\n');
        writer.write_all(reply.as_bytes())?;
        writer.flush()
    }
}

/// Answers OpenSSH if this process was started to do so, and returns its exit code.
///
/// Every program that connects over SSH calls this before anything else in `main`, because it is
/// what OpenSSH starts to ask for a password.
#[must_use]
pub fn run_helper() -> Option<u8> {
    let endpoint = std::env::var_os(ENDPOINT).filter(|value| !value.is_empty())?;
    let token = std::env::var(TOKEN).ok()?;
    // OpenSSH only shows this one, e.g. to say that a security key waits for a touch.
    if std::env::var_os("SSH_ASKPASS_PROMPT") == Some(OsString::from("none")) {
        return Some(0);
    }
    let prompt = std::env::args().nth(1).unwrap_or_default();
    let answer = ask(Path::new(&endpoint), token, prompt).ok().flatten();
    Some(answer.map_or(1, |answer| {
        let mut out = io::stdout().lock();
        u8::from(
            writeln!(out, "{answer}")
                .and_then(|()| out.flush())
                .is_err(),
        )
    }))
}

fn ask(endpoint: &Path, token: String, prompt: String) -> io::Result<Option<String>> {
    let mut conn = transport::connect(endpoint)?;
    conn.set_read_timeout(Some(QUESTION_TIMEOUT))?;
    let mut question = serde_json::to_string(&Question { token, prompt })?;
    question.push('\n');
    conn.write_all(question.as_bytes())?;
    conn.flush()?;
    let mut line = String::new();
    BufReader::new(conn).read_line(&mut line)?;
    let reply: Reply = serde_json::from_str(&line)?;
    Ok(reply.answer)
}

/// 32 hexadecimal digits nobody can guess.
pub fn random_token() -> io::Result<String> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    }))
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST_KEY: &str = "The authenticity of host 'box.test (10.0.0.7)' can't be established.\n\
        ED25519 key fingerprint is SHA256:abc/DEF+123.\n\
        This key is not known by any other names.\n\
        Are you sure you want to continue connecting (yes/no/[fingerprint])? ";

    fn password(secret: Option<&str>) -> Answers {
        Answers {
            password: true,
            secret: secret.map(str::to_owned),
            accounts: vec!["pod@box.test".into()],
            trusted: None,
        }
    }

    #[test]
    fn the_password_goes_only_to_its_own_server() {
        let answers = password(Some("hunter2"));
        for prompt in [
            "pod@box.test's password: ",
            "(pod@box.test) Password: ",
            "(pod@box.test) Password for pod@box:",
        ] {
            assert_eq!(answers.answer(prompt).unwrap(), "hunter2", "{prompt}");
        }
        for prompt in [
            "pod@jump.test's password: ",
            "other@box.test's password: ",
            "(pod@jump.test) Password: ",
            "Password: ",
            "(pod@box.test) Verification code: ",
            "(pod@box.test) New password: ",
            "(pod@box.test) One-time password: ",
            "Enter PIN for 'token': ",
        ] {
            assert!(
                matches!(answers.answer(prompt), Err(SshProblem::Unsupported(_))),
                "{prompt}"
            );
        }
    }

    #[test]
    fn a_key_login_never_tells_a_server_the_passphrase() {
        let answers = Answers {
            password: false,
            ..password(Some("open sesame"))
        };
        assert_eq!(
            answers
                .answer("Enter passphrase for key '/home/me/.ssh/id_ed25519': ")
                .unwrap(),
            "open sesame"
        );
        assert!(answers.answer("pod@box.test's password: ").is_err());
    }

    #[test]
    fn missing_secrets_say_which_one_is_needed() {
        let answers = password(None);
        assert_eq!(
            answers.answer("pod@box.test's password: "),
            Err(SshProblem::PasswordNeeded)
        );
        assert_eq!(
            answers.answer("Enter passphrase for key 'k': "),
            Err(SshProblem::PassphraseNeeded)
        );
    }

    #[test]
    fn an_unknown_host_is_trusted_by_its_fingerprint_only() {
        let mut answers = password(None);
        assert_eq!(
            answers.answer(HOST_KEY),
            Err(SshProblem::UnknownHost {
                host: "box.test (10.0.0.7)".into(),
                fingerprint: "SHA256:abc/DEF+123".into(),
            })
        );
        answers.trusted = Some("SHA256:other".into());
        assert!(answers.answer(HOST_KEY).is_err());
        answers.trusted = Some("SHA256:abc/DEF+123".into());
        assert_eq!(answers.answer(HOST_KEY).unwrap(), "SHA256:abc/DEF+123");
    }

    #[test]
    fn the_helper_gets_its_answer_over_the_private_socket() {
        let askpass = Askpass::start(
            transport::test_endpoint("askpass"),
            PathBuf::from("skie"),
            password(Some("line\"one")),
        )
        .unwrap();
        let ask_as =
            |token: &str, prompt: &str| ask(&askpass.endpoint, token.to_owned(), prompt.to_owned());
        let prompt = "pod@box.test's password: ";
        assert!(ask_as("guess", prompt).is_err(), "a stranger is ignored");
        assert!(!askpass.secret_used());
        assert_eq!(
            ask_as(&askpass.token, prompt).unwrap().as_deref(),
            Some("line\"one")
        );
        assert!(askpass.secret_used());
        assert_eq!(ask_as(&askpass.token, HOST_KEY).unwrap(), None);
        assert!(matches!(
            askpass.problem(),
            Some(SshProblem::UnknownHost { .. })
        ));
        askpass.reset();
        assert_eq!(askpass.problem(), None);
        assert!(!askpass.secret_used());
    }

    #[test]
    fn nothing_secret_is_printed_or_put_in_the_environment() {
        let answers = password(Some("hunter2"));
        assert!(!format!("{answers:?}").contains("hunter2"));
        let askpass = Askpass::start(
            transport::test_endpoint("askenv"),
            PathBuf::from("skie"),
            answers,
        )
        .unwrap();
        let mut command = Command::new("ssh");
        askpass.prepare(&mut command);
        assert!(
            command
                .get_envs()
                .all(|(_, value)| value.is_none_or(|v| v != "hunter2"))
        );
        assert!(!format!("{askpass:?}").contains("hunter2"));
    }

    #[test]
    fn tokens_differ() {
        let (one, two) = (random_token().unwrap(), random_token().unwrap());
        assert_eq!(one.len(), 32);
        assert_ne!(one, two);
    }
}
