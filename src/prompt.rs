//! Asks the user questions on the terminal (port of `internal/prompt`).
//! Every question has a non-interactive path (`--yes` or an explicit
//! argument), so commands can run from scripts and cron.

use std::fmt;
use std::io::{self, BufRead, BufReader, IsTerminal, Read, Write};

/// Why a question got no answer.
#[derive(Debug)]
pub enum Error {
    /// The user cancelled a selection.
    Cancelled,
    /// Input is needed but stdin is not a terminal.
    NotInteractive,
    /// There is nothing to choose from.
    NothingToChoose,
    /// Reading or writing the terminal failed (or input ended).
    Io(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Cancelled => f.write_str("cancelled"),
            Error::NotInteractive => {
                f.write_str("input required but stdin is not a terminal; pass the value as an argument or use --yes")
            }
            Error::NothingToChoose => f.write_str("nothing to choose from"),
            Error::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

/// Whether `err` (or its cause) is [`Error::Cancelled`].
pub fn is_cancelled(err: &anyhow::Error) -> bool {
    err.chain().any(|e| matches!(e.downcast_ref::<Error>(), Some(Error::Cancelled)))
}

/// Whether `err` (or its cause) is [`Error::NotInteractive`].
pub fn is_not_interactive(err: &anyhow::Error) -> bool {
    err.chain().any(|e| matches!(e.downcast_ref::<Error>(), Some(Error::NotInteractive)))
}

type Result<T> = std::result::Result<T, Error>;

/// Reads answers and writes questions.
pub struct Prompter {
    input: Box<dyn BufRead + Send>,
    out: Box<dyn Write + Send>,
    /// Whether questions may be asked (stdin is a terminal).
    pub interactive: bool,
    /// Answer every confirmation with yes.
    pub yes: bool,
    /// Read passwords from the terminal on stdin.
    tty: bool,
}

impl Prompter {
    /// A Prompter on stdin and stdout; interactive when stdin is a
    /// terminal.
    pub fn stdio(yes: bool) -> Self {
        let tty = io::stdin().is_terminal();
        Prompter {
            input: Box::new(BufReader::new(io::stdin())),
            out: Box::new(io::stdout()),
            interactive: tty,
            yes,
            tty,
        }
    }

    /// A Prompter reading `input` and writing `out` (never a terminal).
    pub fn new(input: impl Read + Send + 'static, out: impl Write + Send + 'static, yes: bool) -> Self {
        Prompter { input: Box::new(BufReader::new(input)), out: Box::new(out), interactive: false, yes, tty: false }
    }

    fn read_line(&mut self) -> Result<String> {
        let mut line = String::new();
        // A last line without a newline is still an answer.
        if self.input.read_line(&mut line)? == 0 {
            return Err(Error::Io(io::ErrorKind::UnexpectedEof.into()));
        }
        Ok(line.trim().to_string())
    }

    fn say(&mut self, s: &str) -> Result<()> {
        self.out.write_all(s.as_bytes())?;
        self.out.flush()?;
        Ok(())
    }

    /// Ask a yes/no question. `--yes` answers yes without asking.
    pub fn confirm(&mut self, question: &str) -> Result<bool> {
        if self.yes {
            return Ok(true);
        }
        if !self.interactive {
            return Err(Error::NotInteractive);
        }
        loop {
            self.say(&format!("{question} (y/N): "))?;
            match self.read_line()?.to_lowercase().as_str() {
                "y" | "yes" => return Ok(true),
                "" | "n" | "no" => return Ok(false),
                _ => self.say("Please answer y or n.\n")?,
            }
        }
    }

    /// Show a numbered menu and return the chosen index. The item equal to
    /// `highlight` is marked. 0 cancels.
    pub fn choose(&mut self, title: &str, items: &[String], highlight: &str) -> Result<usize> {
        if !self.interactive {
            return Err(Error::NotInteractive);
        }
        if items.is_empty() {
            return Err(Error::NothingToChoose);
        }
        let mut menu = format!("{title}\n");
        for (i, it) in items.iter().enumerate() {
            let mark = if it == highlight { " (current)" } else { "" };
            menu.push_str(&format!(" {:>2}) {it}{mark}\n", i + 1));
        }
        menu.push_str(&format!(" {:>2}) Cancel\n", 0));
        self.say(&menu)?;
        loop {
            self.say(&format!("Choice [0-{}]: ", items.len()))?;
            match self.read_line()?.parse::<usize>() {
                Ok(0) => return Err(Error::Cancelled),
                Ok(n) if n <= items.len() => return Ok(n - 1),
                _ => self.say(&format!("Enter a number between 0 and {}.\n", items.len()))?,
            }
        }
    }

    /// Let the user pick several items by number.
    pub fn choose_many(&mut self, title: &str, items: &[String]) -> Result<Vec<usize>> {
        if !self.interactive {
            return Err(Error::NotInteractive);
        }
        let mut menu = format!("{title}\n");
        for (i, it) in items.iter().enumerate() {
            menu.push_str(&format!(" {:>2}) {it}\n", i + 1));
        }
        menu.push_str(&format!(" {:>2}) Cancel\n", 0));
        self.say(&menu)?;
        loop {
            self.say("Numbers separated by spaces: ")?;
            let ans = self.read_line()?;
            let mut picked = Vec::new();
            let mut valid = !ans.is_empty();
            for f in ans.split_whitespace() {
                match f.parse::<usize>() {
                    Ok(0) => return Err(Error::Cancelled),
                    Ok(n) if n <= items.len() => picked.push(n - 1),
                    _ => {
                        valid = false;
                        break;
                    }
                }
            }
            if valid {
                return Ok(picked);
            }
            self.say(&format!("Enter numbers between 1 and {}, or 0 to cancel.\n", items.len()))?;
        }
    }

    /// Read a free-text answer; an empty answer is `default`.
    pub fn ask(&mut self, question: &str, default: &str) -> Result<String> {
        if !self.interactive {
            return Err(Error::NotInteractive);
        }
        self.say(&format!("{question} [{default}]: "))?;
        let ans = self.read_line()?;
        Ok(if ans.is_empty() { default.to_string() } else { ans })
    }

    /// Read a secret from the terminal without echo.
    pub fn password(&mut self, question: &str) -> Result<String> {
        if !self.interactive || !self.tty {
            return Err(Error::NotInteractive);
        }
        self.say(&format!("{question}: "))?;
        let stdin = io::stdin();
        let fd = std::os::fd::AsFd::as_fd(&stdin);
        let saved = rustix::termios::tcgetattr(fd).map_err(io::Error::from)?;
        let mut quiet = saved.clone();
        quiet.local_modes.remove(rustix::termios::LocalModes::ECHO);
        quiet.local_modes.insert(rustix::termios::LocalModes::ICANON);
        rustix::termios::tcsetattr(fd, rustix::termios::OptionalActions::Flush, &quiet).map_err(io::Error::from)?;
        let line = self.read_line();
        let _ = rustix::termios::tcsetattr(fd, rustix::termios::OptionalActions::Flush, &saved);
        self.say("\n")?;
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Buf;

    fn interactive(input: &'static str) -> (Prompter, Buf) {
        let out = Buf::default();
        let mut p = Prompter::new(input.as_bytes(), out.clone(), false);
        p.interactive = true;
        (p, out)
    }

    fn items(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn non_interactive() {
        let mut p = Prompter::new(&b"y\n"[..], Buf::default(), false);
        assert!(matches!(p.confirm("ok?"), Err(Error::NotInteractive)));
        assert!(matches!(p.choose("t", &items(&["a"]), ""), Err(Error::NotInteractive)));
        assert!(matches!(p.ask("q", "d"), Err(Error::NotInteractive)));
        assert!(matches!(p.password("p"), Err(Error::NotInteractive)));
        let err: anyhow::Error = Error::NotInteractive.into();
        assert!(is_not_interactive(&err.context("restore")));
    }

    #[test]
    fn confirm_yes_flag() {
        let mut p = Prompter::new(&b""[..], Buf::default(), true);
        assert!(p.confirm("ok?").unwrap());
    }

    #[test]
    fn confirm() {
        for (input, want) in
            [("y\n", true), ("YES\n", true), ("\n", false), ("n\n", false), ("maybe\ny\n", true), ("y", true)]
        {
            let (mut p, _) = interactive(input);
            assert_eq!(p.confirm("ok?").unwrap(), want, "{input:?}");
        }
        let (mut p, _) = interactive("");
        assert!(p.confirm("ok?").is_err(), "EOF must fail");
    }

    #[test]
    fn choose() {
        let (mut p, out) = interactive("9\nx\n2\n");
        assert_eq!(p.choose("Pick", &items(&["11.315", "13.346"]), "13.346").unwrap(), 1);
        assert!(out.text().contains("13.346 (current)"), "{}", out.text());
        assert!(out.text().contains("  0) Cancel"), "{}", out.text());
        let (mut p, _) = interactive("0\n");
        let err = p.choose("Pick", &items(&["a"]), "").unwrap_err();
        assert!(matches!(err, Error::Cancelled));
        assert!(is_cancelled(&err.into()));
        let (mut p, _) = interactive("1\n");
        assert!(p.choose("Pick", &[], "").is_err());
    }

    #[test]
    fn choose_many() {
        let (mut p, _) = interactive("\n1 5\n1 3\n");
        assert_eq!(p.choose_many("Pick", &items(&["a", "b", "c"])).unwrap(), [0, 2]);
        let (mut p, _) = interactive("1 0\n");
        assert!(matches!(p.choose_many("Pick", &items(&["a"])), Err(Error::Cancelled)));
    }

    #[test]
    fn ask() {
        let (mut p, _) = interactive("\nvalue\n");
        assert_eq!(p.ask("q", "def").unwrap(), "def");
        assert_eq!(p.ask("q", "def").unwrap(), "value");
    }
}
