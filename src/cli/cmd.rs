//! A small command-line framework with the behaviour of the Go version's
//! cobra and pflag: the same flag syntax, help screens, argument checks
//! and error messages, so `docs/commands.md` and `--help` stay identical
//! and the binary stays small.
//!
//! Commands are data ([`Command`]) with a plain function to run. Flags are
//! `--name value`, `--name=value`, `-s`, combined short booleans (`-yf`),
//! repeatable string arrays, and `--` ends them. Persistent flags of the
//! root are accepted by every command.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use anyhow::{Result, anyhow, bail};

/// The value type of a flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `--flag` or `--flag=false`.
    Bool,
    /// One string; the last one given wins.
    Str,
    /// An integer.
    Int,
    /// A string that may be repeated (pflag's stringArray).
    StrArray,
}

/// One flag.
#[derive(Clone, Debug)]
pub struct Flag {
    /// Long name, without dashes.
    pub name: &'static str,
    /// One-letter short name.
    pub short: Option<char>,
    /// Value type.
    pub kind: Kind,
    /// Help text.
    pub usage: String,
    /// Default value, as text ("" for none).
    pub default: String,
}

impl Flag {
    /// A boolean flag.
    pub fn bool(name: &'static str, usage: impl Into<String>) -> Self {
        Flag { name, short: None, kind: Kind::Bool, usage: usage.into(), default: String::new() }
    }

    /// A string flag.
    pub fn string(name: &'static str, default: &str, usage: impl Into<String>) -> Self {
        Flag { name, short: None, kind: Kind::Str, usage: usage.into(), default: default.to_string() }
    }

    /// An integer flag defaulting to 0.
    pub fn int(name: &'static str, usage: impl Into<String>) -> Self {
        Flag { name, short: None, kind: Kind::Int, usage: usage.into(), default: String::new() }
    }

    /// A repeatable string flag.
    pub fn array(name: &'static str, usage: impl Into<String>) -> Self {
        Flag { name, short: None, kind: Kind::StrArray, usage: usage.into(), default: String::new() }
    }

    /// With a one-letter short name.
    pub fn short(mut self, c: char) -> Self {
        self.short = Some(c);
        self
    }

    fn type_name(&self) -> &'static str {
        match self.kind {
            Kind::Bool => "bool",
            Kind::Str => "string",
            Kind::Int => "int",
            Kind::StrArray => "stringArray",
        }
    }

    /// The default shown in help (pflag's DefValue).
    fn def_value(&self) -> String {
        match self.kind {
            Kind::Bool if self.default.is_empty() => "false".into(),
            Kind::Int if self.default.is_empty() => "0".into(),
            Kind::StrArray => "[]".into(),
            _ => self.default.clone(),
        }
    }

    fn default_is_zero(&self) -> bool {
        matches!(
            (self.kind, self.def_value().as_str()),
            (Kind::Bool, "false") | (Kind::Int, "0") | (Kind::Str, "") | (Kind::StrArray, "[]")
        )
    }
}

/// How many positional arguments a command accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Args {
    /// None (cobra.NoArgs).
    None,
    /// Exactly n.
    Exact(usize),
    /// At most n.
    Max(usize),
    /// At least n.
    Min(usize),
    /// Any number.
    Any,
}

/// Runs a command.
pub type RunFn<A> = fn(&mut A, &crate::ctx::Ctx, &Matches) -> Result<()>;

/// A command and its subcommands.
pub struct Command<A> {
    /// "name [args]".
    pub use_: String,
    /// One-line description.
    pub short: String,
    /// Longer description.
    pub long: String,
    /// Usage examples.
    pub example: String,
    /// Help group of this command in its parent's help.
    pub group: &'static str,
    /// Other names.
    pub aliases: Vec<&'static str>,
    /// Left out of help and docs.
    pub hidden: bool,
    /// Accepted positional arguments.
    pub args: Args,
    /// Flags of this command.
    pub flags: Vec<Flag>,
    /// Flags of this command and all its subcommands.
    pub persistent: Vec<Flag>,
    /// Groups of subcommands (id, title), in help order.
    pub groups: Vec<(&'static str, &'static str)>,
    /// Requires a valid .env.
    pub needs_env: bool,
    /// The version printed by `--version` (root only).
    pub version: Option<String>,
    /// What it does; `None` for a group of subcommands.
    pub run: Option<RunFn<A>>,
    /// Subcommands.
    pub subs: Vec<Command<A>>,
}

impl<A> Command<A> {
    /// A command with a usage line and a one-line description.
    pub fn new(use_: impl Into<String>, short: impl Into<String>) -> Self {
        Command {
            use_: use_.into(),
            short: short.into(),
            long: String::new(),
            example: String::new(),
            group: "",
            aliases: Vec::new(),
            hidden: false,
            args: Args::None,
            flags: Vec::new(),
            persistent: Vec::new(),
            groups: Vec::new(),
            needs_env: false,
            version: None,
            run: None,
            subs: Vec::new(),
        }
    }

    /// Set the long description.
    pub fn long(mut self, s: impl Into<String>) -> Self {
        self.long = s.into();
        self
    }

    /// Set the examples.
    pub fn example(mut self, s: impl Into<String>) -> Self {
        self.example = s.into();
        self
    }

    /// Put it in a help group.
    pub fn group(mut self, g: &'static str) -> Self {
        self.group = g;
        self
    }

    /// Add another name.
    pub fn alias(mut self, a: &'static str) -> Self {
        self.aliases.push(a);
        self
    }

    /// Hide it from help and docs.
    pub fn hidden(mut self) -> Self {
        self.hidden = true;
        self
    }

    /// Set the accepted arguments.
    pub fn args(mut self, a: Args) -> Self {
        self.args = a;
        self
    }

    /// Add a flag.
    pub fn flag(mut self, f: Flag) -> Self {
        self.flags.push(f);
        self
    }

    /// Require a valid .env.
    pub fn env(mut self) -> Self {
        self.needs_env = true;
        self
    }

    /// Set the function that runs it.
    pub fn run(mut self, f: RunFn<A>) -> Self {
        self.run = Some(f);
        self
    }

    /// Add subcommands.
    pub fn subs(mut self, subs: impl IntoIterator<Item = Command<A>>) -> Self {
        self.subs.extend(subs);
        self
    }

    /// The first word of the usage line.
    pub fn name(&self) -> &str {
        self.use_.split_whitespace().next().unwrap_or("")
    }

    fn runnable(&self) -> bool {
        self.run.is_some()
    }

    fn available(&self) -> bool {
        !self.hidden && (self.runnable() || self.subs.iter().any(Command::available))
    }

    fn find_sub(&self, name: &str) -> Option<usize> {
        self.subs.iter().position(|c| c.name() == name || c.aliases.contains(&name))
    }

    fn sorted_subs(&self) -> Vec<&Command<A>> {
        let mut v: Vec<&Command<A>> = self.subs.iter().collect();
        v.sort_by(|a, b| a.name().cmp(b.name()));
        v
    }
}

/// The parsed flags and arguments of a command line.
#[derive(Debug, Default, Clone)]
pub struct Matches {
    values: HashMap<String, Vec<String>>,
    changed: HashSet<String>,
    /// Positional arguments.
    pub args: Vec<String>,
    /// The command's path without the program name ("backup list").
    pub path: String,
    /// Whether the command requires a valid .env.
    pub needs_env: bool,
}

impl Matches {
    /// A set of values (tests).
    pub fn with(pairs: &[(&str, &str)], args: &[&str]) -> Self {
        let mut m = Matches::default();
        for (k, v) in pairs {
            m.values.entry(k.to_string()).or_default().push(v.to_string());
            m.changed.insert(k.to_string());
        }
        m.args = args.iter().map(|s| s.to_string()).collect();
        m
    }

    fn last(&self, name: &str) -> &str {
        self.values.get(name).and_then(|v| v.last()).map_or("", String::as_str)
    }

    /// A boolean flag.
    pub fn bool(&self, name: &str) -> bool {
        self.last(name) == "true"
    }

    /// A string flag.
    pub fn str(&self, name: &str) -> String {
        self.last(name).to_string()
    }

    /// An integer flag.
    pub fn int(&self, name: &str) -> i64 {
        self.last(name).parse().unwrap_or(0)
    }

    /// Every value of a repeatable flag.
    pub fn strings(&self, name: &str) -> Vec<String> {
        self.values.get(name).cloned().unwrap_or_default()
    }

    /// Whether the flag was given on the command line.
    pub fn changed(&self, name: &str) -> bool {
        self.changed.contains(name)
    }

    /// The first positional argument, or "".
    pub fn arg0(&self) -> &str {
        self.args.first().map_or("", String::as_str)
    }
}

/// What [`parse`] found.
pub enum Parsed {
    /// Run the command at this path with these matches.
    Run(Vec<usize>, Matches),
    /// Print this text on standard output and succeed.
    Print(String),
}

fn help_flag(name: &str) -> Flag {
    Flag::bool("help", format!("help for {name}")).short('h')
}

fn version_flag(name: &str) -> Flag {
    Flag::bool("version", format!("version for {name}")).short('v')
}

fn command_path<A>(root: &Command<A>, path: &[usize]) -> String {
    let mut out = root.name().to_string();
    let mut c = root;
    for &i in path {
        c = &c.subs[i];
        out.push(' ');
        out.push_str(c.name());
    }
    out
}

fn at<'c, A>(root: &'c Command<A>, path: &[usize]) -> &'c Command<A> {
    path.iter().fold(root, |c, &i| &c.subs[i])
}

/// The flags a command accepts: its own, the help flag, the root's
/// version flag and the persistent flags of its ancestors.
fn all_flags<A>(root: &Command<A>, path: &[usize]) -> Vec<Flag> {
    let c = at(root, path);
    let mut v = c.flags.clone();
    v.push(help_flag(c.name()));
    if path.is_empty() && root.version.is_some() {
        v.push(version_flag(root.name()));
    }
    let mut p = root;
    v.extend(p.persistent.iter().cloned());
    for &i in path {
        p = &p.subs[i];
        v.extend(p.persistent.iter().cloned());
    }
    v
}

fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

fn set_value(m: &mut Matches, f: &Flag, shown: &str, v: &str) -> Result<()> {
    let v = match f.kind {
        Kind::Bool => match parse_bool(v) {
            Some(b) => b.to_string(),
            None => {
                bail!("invalid argument {v:?} for {shown:?} flag: strconv.ParseBool: parsing {v:?}: invalid syntax")
            }
        },
        Kind::Int => match v.parse::<i64>() {
            Ok(n) => n.to_string(),
            Err(_) => {
                bail!("invalid argument {v:?} for {shown:?} flag: strconv.ParseInt: parsing {v:?}: invalid syntax")
            }
        },
        _ => v.to_string(),
    };
    let e = m.values.entry(f.name.to_string()).or_default();
    if f.kind != Kind::StrArray {
        e.clear();
    }
    e.push(v);
    m.changed.insert(f.name.to_string());
    Ok(())
}

/// Parse `argv` (without the program name) against the command tree.
pub fn parse<A>(root: &Command<A>, argv: &[String]) -> Result<Parsed> {
    let mut path: Vec<usize> = Vec::new();
    let mut m = Matches::default();
    let mut descending = true;
    let mut i = 0;
    let mut used: Vec<String> = Vec::new();
    while i < argv.len() {
        let a = &argv[i];
        i += 1;
        if a == "--" {
            m.args.extend(argv[i..].iter().cloned());
            break;
        }
        let flags = all_flags(root, &path);
        if let Some(body) = a.strip_prefix("--").filter(|b| !b.is_empty()) {
            let (name, inline) = match body.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (body, None),
            };
            let f = flags.iter().find(|f| f.name == name).ok_or_else(|| anyhow!("unknown flag: --{name}"))?;
            let shown = format!("--{name}");
            let v = match (inline, f.kind) {
                (Some(v), _) => v.to_string(),
                (None, Kind::Bool) => "true".into(),
                (None, _) => {
                    let Some(v) = argv.get(i) else { bail!("flag needs an argument: {shown}") };
                    i += 1;
                    v.clone()
                }
            };
            set_value(&mut m, f, &shown, &v)?;
            used.push(name.to_string());
            continue;
        }
        if let Some(body) = a.strip_prefix('-').filter(|b| !b.is_empty()) {
            let chars: Vec<char> = body.chars().collect();
            let mut j = 0;
            while j < chars.len() {
                let c = chars[j];
                j += 1;
                let f = flags
                    .iter()
                    .find(|f| f.short == Some(c))
                    .ok_or_else(|| anyhow!("unknown shorthand flag: '{c}' in -{body}"))?;
                let shown = format!("-{c}");
                let v = if chars.get(j) == Some(&'=') {
                    let v: String = chars[j + 1..].iter().collect();
                    j = chars.len();
                    v
                } else if f.kind == Kind::Bool {
                    "true".into()
                } else if j < chars.len() {
                    let v: String = chars[j..].iter().collect();
                    j = chars.len();
                    v
                } else {
                    let Some(v) = argv.get(i) else { bail!("flag needs an argument: '{c}' in -{body}") };
                    i += 1;
                    v.clone()
                };
                set_value(&mut m, f, &shown, &v)?;
                used.push(f.name.to_string());
            }
            continue;
        }
        let cur = at(root, &path);
        if descending && let Some(k) = cur.find_sub(a) {
            path.push(k);
            continue;
        }
        // `vttctl help [command]`.
        if descending && path.is_empty() && a == "help" {
            let mut target: Vec<usize> = Vec::new();
            for name in &argv[i..] {
                match at(root, &target).find_sub(name) {
                    Some(k) => target.push(k),
                    None => {
                        return Ok(Parsed::Print(format!(
                            "Unknown help topic {:?}\n{}",
                            argv[i..].to_vec(),
                            usage(root, &[])
                        )));
                    }
                }
            }
            return Ok(Parsed::Print(help(root, &target)));
        }
        descending = false;
        m.args.push(a.clone());
    }
    // Flags given before a subcommand must also belong to it.
    let flags = all_flags(root, &path);
    for u in &used {
        if !flags.iter().any(|f| f.name == *u) {
            bail!("unknown flag: --{u}");
        }
    }
    let cmd = at(root, &path);
    if m.bool("help") {
        return Ok(Parsed::Print(help(root, &path)));
    }
    if path.is_empty()
        && m.bool("version")
        && let Some(v) = &root.version
    {
        return Ok(Parsed::Print(format!("{} version {v}\n", root.name())));
    }
    let cp = command_path(root, &path);
    if !cmd.runnable() {
        if let Some(a) = m.args.first() {
            bail!("unknown command {a:?} for {cp:?}");
        }
        return Ok(Parsed::Print(help(root, &path)));
    }
    let n = m.args.len();
    match cmd.args {
        Args::None if n > 0 => bail!("unknown command {:?} for {cp:?}", m.args[0]),
        Args::Exact(k) if n != k => bail!("accepts {k} arg(s), received {n}"),
        Args::Max(k) if n > k => bail!("accepts at most {k} arg(s), received {n}"),
        Args::Min(k) if n < k => bail!("requires at least {k} arg(s), only received {n}"),
        _ => {}
    }
    // Defaults for flags that were not given.
    for f in &flags {
        if !m.values.contains_key(f.name) && f.kind != Kind::StrArray {
            let d = match f.kind {
                Kind::Bool => "false".to_string(),
                Kind::Int if f.default.is_empty() => "0".into(),
                _ => f.default.clone(),
            };
            m.values.insert(f.name.to_string(), vec![d]);
        }
    }
    m.path = cp.split_once(' ').map_or(String::new(), |(_, rest)| rest.to_string());
    m.needs_env = cmd.needs_env;
    Ok(Parsed::Run(path, m))
}

/// pflag's FlagUsages: one line per flag, sorted by name, with the usage
/// texts aligned.
pub fn flag_usages(flags: &[Flag]) -> String {
    let mut sorted: Vec<&Flag> = flags.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(b.name));
    let mut lines = Vec::new();
    let mut maxlen = 0;
    for f in sorted {
        let mut line = match f.short {
            Some(c) => format!("  -{c}, --{}", f.name),
            None => format!("      --{}", f.name),
        };
        let (varname, usage) = unquote_usage(f);
        if !varname.is_empty() {
            line.push(' ');
            line.push_str(&varname);
        }
        line.push('\0');
        maxlen = maxlen.max(line.len());
        line.push_str(&usage);
        if !f.default_is_zero() {
            if f.kind == Kind::Str {
                let _ = write!(line, " (default {:?})", f.def_value());
            } else {
                let _ = write!(line, " (default {})", f.def_value());
            }
        }
        lines.push(line);
    }
    let mut out = String::new();
    for line in lines {
        let sidx = line.find('\0').unwrap_or(line.len());
        let spacing = " ".repeat(maxlen - sidx);
        let usage = line[sidx + 1..].replace('\n', &format!("\n{}", " ".repeat(maxlen + 2)));
        let _ = writeln!(out, "{} {spacing} {usage}", &line[..sidx]);
    }
    out
}

/// pflag's UnquoteUsage: a `backquoted` word in the usage names the value;
/// otherwise the type does.
fn unquote_usage(f: &Flag) -> (String, String) {
    let u = &f.usage;
    if let Some(start) = u.find('`')
        && let Some(len) = u[start + 1..].find('`')
    {
        let name = &u[start + 1..start + 1 + len];
        let usage = format!("{}{}{}", &u[..start], name, &u[start + 2 + len..]);
        return (name.to_string(), usage);
    }
    let name = if f.kind == Kind::Bool { "" } else { f.type_name() };
    (name.to_string(), u.clone())
}

fn use_line<A>(root: &Command<A>, path: &[usize], with_flags: bool) -> String {
    let c = at(root, path);
    let mut s = if path.is_empty() {
        c.use_.clone()
    } else {
        format!("{} {}", command_path(root, &path[..path.len() - 1]), c.use_)
    };
    if with_flags && !s.contains("[flags]") {
        s.push_str(" [flags]");
    }
    s
}

fn trim_trailing(s: &str) -> &str {
    s.trim_end_matches([' ', '\t', '\n', '\r'])
}

/// cobra's usage text for the command at `path`.
pub fn usage<A>(root: &Command<A>, path: &[usize]) -> String {
    let c = at(root, path);
    let cp = command_path(root, path);
    let mut b = String::from("Usage:");
    let subs: Vec<&Command<A>> = c.sorted_subs();
    let has_subs = subs.iter().any(|s| s.available());
    if c.runnable() {
        let _ = write!(b, "\n  {}", use_line(root, path, true));
    }
    if has_subs {
        let _ = write!(b, "\n  {cp} [command]");
    }
    if !c.aliases.is_empty() {
        let _ = write!(
            b,
            "\n\nAliases:\n  {}",
            std::iter::once(c.name()).chain(c.aliases.iter().copied()).collect::<Vec<_>>().join(", ")
        );
    }
    if !c.example.is_empty() {
        let _ = write!(b, "\n\nExamples:\n{}", c.example);
    }
    if has_subs {
        let pad = c.subs.iter().map(|s| s.name().len()).chain([4]).max().unwrap_or(0).max(11);
        let line = |s: &Command<A>| format!("\n  {:<pad$} {}", s.name(), s.short);
        let help_line = format!("\n  {:<pad$} {}", "help", "Help about any command");
        let is_root = path.is_empty();
        if c.groups.is_empty() {
            b.push_str("\n\nAvailable Commands:");
            let mut entries: Vec<(String, String)> =
                subs.iter().filter(|s| s.available()).map(|s| (s.name().to_string(), line(s))).collect();
            if is_root {
                entries.push(("help".into(), help_line.clone()));
                entries.sort();
            }
            for (_, l) in entries {
                b.push_str(&l);
            }
        } else {
            for (id, title) in &c.groups {
                let _ = write!(b, "\n\n{title}");
                for s in subs.iter().filter(|s| s.group == *id && s.available()) {
                    b.push_str(&line(s));
                }
            }
            let ungrouped: Vec<&&Command<A>> = subs.iter().filter(|s| s.group.is_empty() && s.available()).collect();
            if is_root || !ungrouped.is_empty() {
                b.push_str("\n\nAdditional Commands:");
                let mut entries: Vec<(String, String)> =
                    ungrouped.iter().map(|s| (s.name().to_string(), line(s))).collect();
                if is_root {
                    entries.push(("help".into(), help_line));
                    entries.sort();
                }
                for (_, l) in entries {
                    b.push_str(&l);
                }
            }
        }
    }
    let mut local = c.flags.clone();
    local.extend(c.persistent.iter().cloned());
    local.push(help_flag(c.name()));
    if path.is_empty() && root.version.is_some() {
        local.push(version_flag(root.name()));
    }
    let _ = write!(b, "\n\nFlags:\n{}", trim_trailing(&flag_usages(&local)));
    let mut inherited = Vec::new();
    let mut p = root;
    for &i in path {
        inherited.extend(p.persistent.iter().cloned());
        p = &p.subs[i];
    }
    if !inherited.is_empty() {
        let _ = write!(b, "\n\nGlobal Flags:\n{}", trim_trailing(&flag_usages(&inherited)));
    }
    if has_subs {
        let _ = write!(b, "\n\nUse \"{cp} [command] --help\" for more information about a command.");
    }
    b.push('\n');
    b
}

/// cobra's help text for the command at `path`.
pub fn help<A>(root: &Command<A>, path: &[usize]) -> String {
    let c = at(root, path);
    let mut b = String::new();
    let text = if c.long.is_empty() { &c.short } else { &c.long };
    if !text.is_empty() {
        b.push_str(trim_trailing(text));
        b.push_str("\n\n");
    }
    b.push_str(&usage(root, path));
    b
}

/// The Markdown command reference (`vttctl docs`).
pub fn docs<A>(root: &Command<A>) -> String {
    let mut b = String::new();
    b.push_str("# vttctl command reference\n\n");
    b.push_str("Generated by `vttctl docs`; do not edit by hand.\n\n");
    b.push_str(&format!("Global flags:\n\n```\n{}```\n", flag_usages(&root.persistent)));
    fn walk<A>(root: &Command<A>, path: &mut Vec<usize>, b: &mut String) {
        let c = at(root, path);
        let mut order: Vec<usize> = (0..c.subs.len()).collect();
        order.sort_by(|&x, &y| c.subs[x].name().cmp(c.subs[y].name()));
        for k in order {
            let sub = &c.subs[k];
            if !sub.available() {
                continue;
            }
            path.push(k);
            let _ = write!(b, "\n## {}\n\n{}\n\n", command_path(root, path), sub.short);
            if !sub.long.is_empty() {
                b.push_str(&sub.long);
                b.push_str("\n\n");
            }
            let _ = write!(b, "```\n{}\n```\n", use_line(root, path, !sub.flags.is_empty()));
            if !sub.flags.is_empty() {
                let _ = write!(b, "\nFlags:\n\n```\n{}```\n", flag_usages(&sub.flags));
            }
            if !sub.example.is_empty() {
                let _ = write!(b, "\nExamples:\n\n```\n{}\n```\n", sub.example);
            }
            walk(root, path, b);
            path.pop();
        }
    }
    walk(root, &mut Vec::new(), &mut b);
    b
}

/// The command at `path`.
pub fn command_at<'c, A>(root: &'c Command<A>, path: &[usize]) -> &'c Command<A> {
    at(root, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    type C = Command<()>;

    fn noop(_: &mut (), _: &crate::ctx::Ctx, _: &Matches) -> Result<()> {
        Ok(())
    }

    fn tree() -> C {
        let mut root = C::new("vttctl", "Root").long("Root long.");
        root.version = Some("v1.2.3".into());
        root.persistent = vec![
            Flag::string("home", "", "vttctl home directory"),
            Flag::bool("yes", "answer yes").short('y'),
            Flag::bool("debug", "print debug messages"),
        ];
        root.groups = vec![("run", "Running:")];
        root.subs(vec![
            C::new("logs", "Show logs")
                .group("run")
                .flag(Flag::bool("follow", "follow").short('f'))
                .flag(Flag::string("tail", "all", "number of lines"))
                .run(noop),
            C::new("default [version]", "Set").group("run").args(Args::Max(1)).run(noop),
            C::new("dev", "Dev")
                .group("run")
                .subs(vec![C::new("import", "Import").flag(Flag::array("world", "copy only this world")).run(noop)]),
            C::new("docs", "Docs").hidden().run(noop),
        ])
    }

    fn argv(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    fn run(s: &str) -> Result<(String, Matches)> {
        let root = tree();
        match parse(&root, &argv(s))? {
            Parsed::Run(_, m) => Ok((m.path.clone(), m)),
            Parsed::Print(p) => Ok(("<print>".into(), Matches { args: vec![p], ..Matches::default() })),
        }
    }

    #[test]
    fn flags_and_args() {
        let (path, m) = run("--home /h logs -yf --tail=10").unwrap();
        assert_eq!(path, "logs");
        assert!(m.bool("follow") && m.bool("yes"));
        assert_eq!(m.str("tail"), "10");
        assert_eq!(m.str("home"), "/h");
        let (_, m) = run("logs").unwrap();
        assert_eq!(m.str("tail"), "all");
        assert!(!m.changed("tail"));
        let (path, m) = run("dev import --world a --world b").unwrap();
        assert_eq!(path, "dev import");
        assert_eq!(m.strings("world"), ["a", "b"]);
        let (_, m) = run("default 13.346").unwrap();
        assert_eq!(m.arg0(), "13.346");
        let (_, m) = run("logs --follow=false").unwrap();
        assert!(!m.bool("follow"));
    }

    #[test]
    fn errors() {
        let e = |s: &str| run(s).err().map(|e| e.to_string()).unwrap_or_default();
        assert_eq!(e("nope"), "unknown command \"nope\" for \"vttctl\"");
        assert_eq!(e("logs x"), "unknown command \"x\" for \"vttctl logs\"");
        assert_eq!(e("default a b"), "accepts at most 1 arg(s), received 2");
        assert_eq!(e("logs --nope"), "unknown flag: --nope");
        assert_eq!(e("logs -z"), "unknown shorthand flag: 'z' in -z");
        assert_eq!(e("logs --tail"), "flag needs an argument: --tail");
        assert!(!e("--follow logs").is_empty(), "a subcommand flag before the subcommand");
    }

    #[test]
    fn help_and_version() {
        let (p, m) = run("--version").unwrap();
        assert_eq!((p.as_str(), m.args[0].as_str()), ("<print>", "vttctl version v1.2.3\n"));
        let (_, m) = run("dev").unwrap();
        assert!(m.args[0].starts_with("Dev\n\nUsage:\n  vttctl dev [command]\n"), "{}", m.args[0]);
        let (_, m) = run("help logs").unwrap();
        let want = "Show logs\n\nUsage:\n  vttctl logs [flags]\n\nFlags:\n  -f, --follow        follow\n  -h, --help          help for logs\n      --tail string   number of lines (default \"all\")\n\nGlobal Flags:\n      --debug         print debug messages\n      --home string   vttctl home directory\n  -y, --yes           answer yes\n";
        assert_eq!(m.args[0], want);
        let (_, m) = run("-h").unwrap();
        assert!(m.args[0].contains("\nRunning:\n  default     Set\n  dev         Dev\n  logs        Show logs\n\nAdditional Commands:\n  help        Help about any command\n"), "{}", m.args[0]);
        assert!(!m.args[0].contains("docs"));
    }

    #[test]
    fn docs_format() {
        let d = docs(&tree());
        assert!(d.starts_with("# vttctl command reference\n\nGenerated by `vttctl docs`; do not edit by hand.\n\nGlobal flags:\n\n```\n      --debug         print debug messages\n"));
        assert!(d.contains("\n## vttctl default\n\nSet\n\n```\nvttctl default [version]\n```\n"));
        assert!(d.contains("\n## vttctl dev import\n\nImport\n\n```\nvttctl dev import [flags]\n```\n\nFlags:\n\n```\n      --world stringArray   copy only this world\n```\n"));
        assert!(!d.contains("## vttctl docs"));
    }
}
