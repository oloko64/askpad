//! Runs the installed Git, so that logins, signing and hooks work as usual.

use std::{
    env, fmt,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{LazyLock, mpsc::channel},
    thread,
    time::{Duration, Instant},
};

use regex::Regex;

const OLDEST: (u32, u32) = (2, 28);
const TIMEOUT: Duration = Duration::from_secs(30);
/// Signing, hooks and slow connections need more time.
const LONG_TIMEOUT: Duration = Duration::from_secs(180);
const PAUSE: Duration = Duration::from_millis(5);
const MAX_MESSAGE_CHARS: usize = 400;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Missing,
    TooOld(String),
    Login(String),
    Network(String),
    /// The remote has changes that are not here yet.
    Rejected,
    /// The same files were changed on both sides. Nothing was changed.
    Conflict(Vec<String>),
    Timeout,
    /// A secret appeared after the user looked at the changes.
    NotReviewed,
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("Git is not installed"),
            Self::TooOld(version) => write!(
                f,
                "Git {version} is too old. Version {}.{} or newer is needed",
                OLDEST.0, OLDEST.1
            ),
            Self::Login(text) => write!(
                f,
                "The remote refused the login. Check that Git works in a terminal.\n{text}"
            ),
            Self::Network(text) => write!(f, "The remote cannot be reached.\n{text}"),
            Self::Rejected => f.write_str("The remote has new changes. Pull them first"),
            Self::Conflict(files) => {
                write!(f, "Changed here and on the remote: {}", files.join(", "))
            }
            Self::Timeout => f.write_str("Git took too long and was stopped"),
            Self::NotReviewed => f.write_str(
                "Something changed since you looked at it. Nothing was pushed. Check it again",
            ),
            Self::Other(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for Error {}

pub(super) type Result<T, E = Error> = std::result::Result<T, E>;

/// Hides the login in an address, such as `https://user:token@host`.
pub fn without_login(text: &str) -> String {
    static LOGIN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(https?://)[^/\s@]+@").expect("the pattern is valid"));
    LOGIN.replace_all(text, "$1").into_owned()
}

/// Whether an address contains a login, which Git would store in plain text.
pub fn has_login(address: &str) -> bool {
    without_login(address) != address
}

#[derive(Debug, Clone)]
pub(super) struct Git {
    folder: PathBuf,
    /// Without windows that ask for a password, for checks in the background.
    is_quiet: bool,
}

pub(super) struct Output {
    pub is_success: bool,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl Output {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).trim().to_owned()
    }

    /// Entries that Git separates with a zero byte.
    pub fn entries(&self) -> Vec<String> {
        self.stdout
            .split(|byte| *byte == 0)
            .filter(|entry| !entry.is_empty())
            .map(|entry| String::from_utf8_lossy(entry).into_owned())
            .collect()
    }
}

impl Git {
    pub fn new(folder: &Path, is_quiet: bool) -> Self {
        Self {
            folder: folder.to_owned(),
            is_quiet,
        }
    }

    pub fn check_version(&self) -> Result<()> {
        let text = self.run(&["--version"])?.text();
        let version = text.trim_start_matches("git version ").to_owned();
        let mut parts = version.split('.').map_while(|part| part.parse().ok());
        let found: (u32, u32) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
        if found < OLDEST {
            return Err(Error::TooOld(version));
        }
        Ok(())
    }

    /// Runs Git. An exit code that is not zero is an error.
    pub fn run(&self, args: &[&str]) -> Result<Output> {
        self.run_with(args, &[])
    }

    pub fn run_with(&self, args: &[&str], input: &[u8]) -> Result<Output> {
        let output = self.try_run(args, input)?;
        if output.is_success {
            Ok(output)
        } else {
            Err(explain(&output))
        }
    }

    /// `None` for an exit code that is not zero.
    pub fn ask(&self, args: &[&str]) -> Result<Option<String>> {
        let output = self.try_run(args, &[])?;
        Ok(output.is_success.then(|| output.text()))
    }

    pub fn try_run(&self, args: &[&str], input: &[u8]) -> Result<Output> {
        let timeout = match args.first() {
            Some(&("commit" | "fetch" | "ls-remote" | "merge" | "push")) if !self.is_quiet => {
                LONG_TIMEOUT
            }
            _ => TIMEOUT,
        };
        let mut command = self.command();
        if let Some(&("fetch" | "ls-remote" | "push")) = args.first() {
            command.env("GIT_SSH_COMMAND", self.ssh());
        }
        command.args(args);
        run(command, input, timeout)
    }

    fn command(&self) -> Command {
        let mut command = Command::new("git");
        command
            .current_dir(&self.folder)
            .args(["-c", "core.quotePath=false", "-c", "core.fsmonitor=false"])
            .args(["-c", "merge.autoStash=false"])
            .arg("--literal-pathspecs")
            .env("LC_ALL", "C")
            .env("GIT_TERMINAL_PROMPT", "0");
        #[cfg(test)]
        command
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/askpad-no-such-file");
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
            command.env_remove(name);
        }
        if self.is_quiet {
            command
                .env("GIT_OPTIONAL_LOCKS", "0")
                .env("GIT_ASKPASS", "")
                .env("SSH_ASKPASS", "")
                .env("GCM_INTERACTIVE", "never");
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        command
    }

    /// Without this, SSH waits for a passphrase that nobody is asked for.
    fn ssh(&self) -> String {
        let configured = || {
            let mut command = self.command();
            command.args(["config", "core.sshCommand"]);
            let output = run(command, &[], TIMEOUT).ok()?;
            Some(output.text()).filter(|text| !text.is_empty())
        };
        let ssh = env::var("GIT_SSH_COMMAND")
            .ok()
            .filter(|text| !text.is_empty())
            .or_else(configured)
            .unwrap_or_else(|| "ssh".into());
        format!("{ssh} -oBatchMode=yes")
    }
}

fn run(mut command: Command, input: &[u8], timeout: Duration) -> Result<Output> {
    let failed = |error: std::io::Error| Error::Other(format!("Could not run Git: {error}"));
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => Error::Missing,
            _ => failed(error),
        })?;
    // All three at once, or a full pipe would block both sides.
    let stdin = child.stdin.take();
    let input = input.to_vec();
    thread::spawn(move || stdin.map(|mut stdin| stdin.write_all(&input)));
    let (out_sender, stdout) = channel();
    let (error_sender, stderr) = channel();
    for (pipe, sender) in [
        (
            child
                .stdout
                .take()
                .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
            out_sender,
        ),
        (
            child
                .stderr
                .take()
                .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
            error_sender,
        ),
    ] {
        thread::spawn(move || {
            let mut data = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut data);
            }
            let _ = sender.send(data);
        });
    }
    let end = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait().map_err(failed)? {
            break status;
        }
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::Timeout);
        }
        thread::sleep(PAUSE);
    };
    // A program that Git started can keep the pipes open after Git ended.
    let rest = Duration::from_secs(5);
    let stdout = stdout.recv_timeout(rest).map_err(|_| Error::Timeout)?;
    let stderr = stderr.recv_timeout(rest).unwrap_or_default();
    Ok(Output {
        is_success: status.success(),
        stdout,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

fn explain(output: &Output) -> Error {
    const LOGIN: [&str; 8] = [
        "Authentication failed",
        "could not read Username",
        "could not read Password",
        "Permission denied",
        "Host key verification failed",
        "Repository not found",
        "returned error: 401",
        "returned error: 403",
    ];
    const NETWORK: [&str; 7] = [
        "Could not resolve host",
        "Could not resolve hostname",
        "Connection refused",
        "Connection timed out",
        "Connection reset",
        "Network is unreachable",
        "Failed to connect",
    ];
    let text = without_login(output.stderr.trim());
    let text: String = if text.is_empty() {
        output.text().chars().take(MAX_MESSAGE_CHARS).collect()
    } else {
        text.chars().take(MAX_MESSAGE_CHARS).collect()
    };
    let has = |parts: &[&str]| parts.iter().any(|part| text.contains(part));
    if has(&["[rejected]", "non-fast-forward", "fetch first"]) {
        Error::Rejected
    } else if has(&NETWORK) {
        Error::Network(text)
    } else if has(&LOGIN) {
        Error::Login(text)
    } else {
        Error::Other(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logins_are_hidden() {
        for (text, expected) in [
            ("https://me:token@host/a", "https://host/a"),
            ("https://token@host/a", "https://host/a"),
            ("https://host/a@b", "https://host/a@b"),
            ("git@host:a", "git@host:a"),
            ("ssh://git@host/a", "ssh://git@host/a"),
        ] {
            assert_eq!(without_login(text), expected);
            assert_eq!(has_login(text), text != expected);
        }
    }

    #[test]
    fn errors_are_recognized() {
        let explain = |stderr: &str| {
            explain(&Output {
                is_success: false,
                stdout: Vec::new(),
                stderr: stderr.into(),
            })
        };
        assert!(matches!(
            explain("fatal: Authentication failed for 'https://a:b@h/'"),
            Error::Login(text) if !text.contains("a:b")
        ));
        assert!(matches!(
            explain("ssh: Could not resolve hostname h: Name or service not known"),
            Error::Network(_)
        ));
        assert_eq!(
            explain("! [rejected] HEAD -> main (fetch first)"),
            Error::Rejected
        );
        assert_eq!(explain("odd"), Error::Other("odd".into()));
    }

    #[cfg(unix)]
    #[test]
    fn a_program_that_never_ends_is_stopped() {
        let mut command = Command::new("sleep");
        command.arg("30");
        let start = Instant::now();
        let result = run(command, &[], Duration::from_millis(50));
        assert_eq!(result.err(), Some(Error::Timeout));
        assert!(start.elapsed() < Duration::from_secs(5));
        let missing = run(Command::new("askpad-no-such-program"), &[], TIMEOUT);
        assert_eq!(missing.err(), Some(Error::Missing));
    }
}
