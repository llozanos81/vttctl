//! A small renderer for the subset of Go's `text/template` that the
//! embedded templates use, so they stay byte-identical to what the Go
//! implementation produced:
//!
//! - `.Field` (a missing field is an error, like `missingkey=error`);
//! - `if .Field`, `if ge|gt|le|lt|eq|ne .Field N`, `else`, `end`;
//! - `range .List` … `else` … `end` (fields inside refer to the item);
//! - `define "name"` … `end` and `template "name" .`;
//! - `-` trim markers on either delimiter.
//!
//! With [`Escape::Html`] every printed value is escaped like
//! `html/template` does in text and quoted attributes.

use std::collections::BTreeMap;

use anyhow::{Context, anyhow, bail};

/// A template value.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// A string.
    Str(String),
    /// An integer.
    Int(i64),
    /// A list of records, for `range`.
    List(Vec<Data>),
}

/// The fields a template sees.
pub type Data = BTreeMap<String, Value>;

impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::Str(s.to_string())
    }
}
impl From<String> for Value {
    fn from(s: String) -> Self {
        Value::Str(s)
    }
}
impl From<i64> for Value {
    fn from(n: i64) -> Self {
        Value::Int(n)
    }
}
impl From<Vec<Data>> for Value {
    fn from(l: Vec<Data>) -> Self {
        Value::List(l)
    }
}

/// Builds [`Data`] from `(name, value)` pairs.
pub fn data<const N: usize>(pairs: [(&str, Value); N]) -> Data {
    pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

/// How printed values are escaped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Escape {
    /// As is (`text/template`).
    None,
    /// HTML (`html/template` in text and quoted attributes).
    Html,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Ge,
    Gt,
    Le,
    Lt,
    Eq,
    Ne,
}

#[derive(Debug, Clone)]
enum Cond {
    Truthy(String),
    Cmp(Op, String, i64),
}

#[derive(Debug, Clone)]
enum Node {
    Text(String),
    Field(String),
    /// A field inside `href="…"` or `src="…"` (URL context).
    UrlField(String),
    If(Cond, Vec<Node>, Vec<Node>),
    Range(String, Vec<Node>, Vec<Node>),
    Call(String),
}

#[derive(Debug)]
enum Tok {
    Text(String),
    Action(String),
}

/// A parsed template.
#[derive(Debug, Clone)]
pub struct Template {
    root: Vec<Node>,
    defs: BTreeMap<String, Vec<Node>>,
    escape: Escape,
}

fn tokenize(src: &str, open: &str, close: &str) -> anyhow::Result<Vec<Tok>> {
    let mut toks = Vec::new();
    let mut rest = src;
    let mut trim_next = false;
    while let Some(i) = rest.find(open) {
        let mut text = &rest[..i];
        if trim_next {
            text = text.trim_start();
        }
        let after = &rest[i + open.len()..];
        let trim_prev = after.starts_with("- ") || after.starts_with("-\n") || after.starts_with("-\t");
        if trim_prev {
            text = text.trim_end();
        }
        if !text.is_empty() {
            toks.push(Tok::Text(text.to_string()));
        }
        let end = after.find(close).ok_or_else(|| anyhow!("unclosed action {open}"))?;
        let mut action = &after[..end];
        if trim_prev {
            action = &action[1..];
        }
        trim_next = action.ends_with(" -") || action.ends_with("\n-") || action.ends_with("\t-");
        if trim_next {
            action = &action[..action.len() - 1];
        }
        toks.push(Tok::Action(action.trim().to_string()));
        rest = &after[end + close.len()..];
    }
    let text = if trim_next { rest.trim_start() } else { rest };
    if !text.is_empty() {
        toks.push(Tok::Text(text.to_string()));
    }
    Ok(toks)
}

fn field_name(s: &str) -> anyhow::Result<String> {
    match s.strip_prefix('.') {
        Some(n) if !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') => Ok(n.to_string()),
        _ => bail!("unsupported template expression {s:?}"),
    }
}

fn parse_cond(s: &str) -> anyhow::Result<Cond> {
    let parts: Vec<&str> = s.split_whitespace().collect();
    match parts.as_slice() {
        [f] => Ok(Cond::Truthy(field_name(f)?)),
        [op, f, n] => {
            let op = match *op {
                "ge" => Op::Ge,
                "gt" => Op::Gt,
                "le" => Op::Le,
                "lt" => Op::Lt,
                "eq" => Op::Eq,
                "ne" => Op::Ne,
                _ => bail!("unsupported template function {op:?}"),
            };
            Ok(Cond::Cmp(op, field_name(f)?, n.parse().with_context(|| format!("number {n:?}"))?))
        }
        _ => bail!("unsupported condition {s:?}"),
    }
}

/// What ended a block: `end`, `else`, or the end of input.
enum Stop {
    End,
    Else,
    Eof,
}

struct Parser {
    toks: std::vec::IntoIter<Tok>,
    defs: BTreeMap<String, Vec<Node>>,
}

impl Parser {
    fn block(&mut self) -> anyhow::Result<(Vec<Node>, Stop)> {
        let mut out = Vec::new();
        while let Some(t) = self.toks.next() {
            let a = match t {
                Tok::Text(s) => {
                    out.push(Node::Text(s));
                    continue;
                }
                Tok::Action(a) => a,
            };
            let (word, rest) = a.split_once(char::is_whitespace).map_or((a.as_str(), ""), |(w, r)| (w, r.trim()));
            match word {
                "end" => return Ok((out, Stop::End)),
                "else" => return Ok((out, Stop::Else)),
                "if" | "range" => {
                    let (body, stop) = self.block()?;
                    let alt = match stop {
                        Stop::Else => self.closed()?,
                        Stop::End => Vec::new(),
                        Stop::Eof => bail!("unterminated {word}"),
                    };
                    out.push(if word == "if" {
                        Node::If(parse_cond(rest)?, body, alt)
                    } else {
                        Node::Range(field_name(rest)?, body, alt)
                    });
                }
                "define" => {
                    let name = rest.trim_matches('"').to_string();
                    let body = self.closed()?;
                    self.defs.insert(name, body);
                }
                "template" => {
                    let (name, arg) = rest.rsplit_once(char::is_whitespace).unwrap_or((rest, "."));
                    if arg.trim() != "." {
                        bail!("template {name} must be called with .");
                    }
                    out.push(Node::Call(name.trim().trim_matches('"').to_string()));
                }
                _ => {
                    let in_url =
                        matches!(out.last(), Some(Node::Text(t)) if t.ends_with("href=\"") || t.ends_with("src=\""));
                    let f = field_name(&a)?;
                    out.push(if in_url { Node::UrlField(f) } else { Node::Field(f) });
                }
            }
        }
        Ok((out, Stop::Eof))
    }

    fn closed(&mut self) -> anyhow::Result<Vec<Node>> {
        match self.block()? {
            (body, Stop::End) => Ok(body),
            _ => bail!("missing end"),
        }
    }
}

/// HTML-escapes like Go's `html/template` (`&#34;` and `&#39;` for quotes,
/// `&#43;` for `+`).
pub fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&#34;"),
            '\'' => out.push_str("&#39;"),
            '+' => out.push_str("&#43;"),
            '\0' => out.push('\u{FFFD}'),
            _ => out.push(c),
        }
    }
    out
}

/// Go's `html/template` URL filter and normalizer for an attribute
/// value: schemes other than http, https and mailto become `#ZgotmplZ`;
/// bytes outside RFC 3986 are percent-encoded.
pub fn url_escape(s: &str) -> String {
    if let Some(i) = s.find(':')
        && !s[..i].contains('/')
    {
        let scheme = s[..i].to_ascii_lowercase();
        if !matches!(scheme.as_str(), "http" | "https" | "mailto") {
            return "#ZgotmplZ".into();
        }
    }
    let mut out = String::with_capacity(s.len());
    for &c in s.as_bytes() {
        if c.is_ascii_alphanumeric() || b"!#$&*+,/:;=?@[]-._~%".contains(&c) {
            out.push(c as char);
        } else {
            out.push_str(&format!("%{c:02x}"));
        }
    }
    out
}

impl Template {
    /// Parses `src` with the given delimiters (`"{{"`, `"}}"` or `"[["`,
    /// `"]]"`).
    pub fn parse(src: &str, open: &str, close: &str, escape: Escape) -> anyhow::Result<Self> {
        let mut p = Parser { toks: tokenize(src, open, close)?.into_iter(), defs: BTreeMap::new() };
        let root = match p.block()? {
            (root, Stop::Eof) => root,
            _ => bail!("unexpected end or else"),
        };
        Ok(Template { root, defs: p.defs, escape })
    }

    /// Renders with `d`.
    pub fn render(&self, d: &Data) -> anyhow::Result<String> {
        let mut out = String::new();
        self.nodes(&self.root, d, &mut out, 0)?;
        Ok(out)
    }

    fn get<'a>(d: &'a Data, name: &str) -> anyhow::Result<&'a Value> {
        d.get(name).ok_or_else(|| anyhow!("map has no entry for key {name:?}"))
    }

    fn nodes(&self, nodes: &[Node], d: &Data, out: &mut String, depth: usize) -> anyhow::Result<()> {
        if depth > 16 {
            bail!("template recursion too deep");
        }
        for n in nodes {
            match n {
                Node::Text(s) => out.push_str(s),
                Node::Field(f) => {
                    let s = match Self::get(d, f)? {
                        Value::Str(s) => s.clone(),
                        Value::Int(n) => n.to_string(),
                        Value::List(_) => bail!("cannot print list {f}"),
                    };
                    match self.escape {
                        Escape::None => out.push_str(&s),
                        Escape::Html => out.push_str(&html_escape(&s)),
                    }
                }
                Node::UrlField(f) => {
                    let s = match Self::get(d, f)? {
                        Value::Str(s) => s.clone(),
                        Value::Int(n) => n.to_string(),
                        Value::List(_) => bail!("cannot print list {f}"),
                    };
                    match self.escape {
                        Escape::None => out.push_str(&s),
                        Escape::Html => out.push_str(&html_escape(&url_escape(&s))),
                    }
                }
                Node::If(c, body, alt) => {
                    let yes = match c {
                        Cond::Truthy(f) => match Self::get(d, f)? {
                            Value::Str(s) => !s.is_empty(),
                            Value::Int(n) => *n != 0,
                            Value::List(l) => !l.is_empty(),
                        },
                        Cond::Cmp(op, f, n) => {
                            let Value::Int(v) = Self::get(d, f)? else { bail!("{f} is not a number") };
                            match op {
                                Op::Ge => v >= n,
                                Op::Gt => v > n,
                                Op::Le => v <= n,
                                Op::Lt => v < n,
                                Op::Eq => v == n,
                                Op::Ne => v != n,
                            }
                        }
                    };
                    self.nodes(if yes { body } else { alt }, d, out, depth)?;
                }
                Node::Range(f, body, alt) => {
                    let Value::List(items) = Self::get(d, f)? else { bail!("{f} is not a list") };
                    if items.is_empty() {
                        self.nodes(alt, d, out, depth)?;
                    }
                    for item in items {
                        self.nodes(body, item, out, depth)?;
                    }
                }
                Node::Call(name) => {
                    let body = self.defs.get(name).ok_or_else(|| anyhow!("no such template {name:?}"))?;
                    self.nodes(body, d, out, depth + 1)?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subset() {
        let t = Template::parse(
            "a [[ .X ]][[ if ge .N 3 ]] big[[ else ]] small[[ end ]]\n  [[- if lt .N 3 ]]\nlow[[- end ]]\n",
            "[[",
            "]]",
            Escape::None,
        )
        .unwrap();
        assert_eq!(t.render(&data([("X", "x".into()), ("N", 5.into())])).unwrap(), "a x big\n");
        assert_eq!(t.render(&data([("X", "x".into()), ("N", 1.into())])).unwrap(), "a x small\nlow\n");
        assert!(t.render(&data([("N", 1.into())])).is_err(), "missing key");
    }

    #[test]
    fn range_define_escape() {
        let t = Template::parse(
            "{{define \"row\" -}} <{{.F}}> {{- end}}[{{- range .Rows}}{{template \"row\" .}}{{- else}}none{{- end}}]",
            "{{",
            "}}",
            Escape::Html,
        )
        .unwrap();
        let rows = vec![data([("F", "a&b".into())]), data([("F", "'+\"".into())])];
        assert_eq!(t.render(&data([("Rows", rows.into())])).unwrap(), "[<a&amp;b><&#39;&#43;&#34;>]");
        assert_eq!(t.render(&data([("Rows", Vec::<Data>::new().into())])).unwrap(), "[none]");
        let t = Template::parse("<a href=\"{{.U}}\">{{.U}}</a>", "{{", "}}", Escape::Html).unwrap();
        assert_eq!(
            t.render(&data([("U", "a b&c.tar".into())])).unwrap(),
            "<a href=\"a%20b&amp;c.tar\">a b&amp;c.tar</a>"
        );
        assert_eq!(t.render(&data([("U", "javascript:x".into())])).unwrap(), "<a href=\"#ZgotmplZ\">javascript:x</a>");
    }
}
