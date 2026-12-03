// SPDX-License-Identifier: LicenseRef-JorisJonkers-Proprietary-1.0
//! The shell reading the gate needs: the simple commands of one command string,
//! and the heredoc bodies a shell would run.
//!
//! It is deliberately not a shell. It splits on what starts a new command
//! (`;`, `&`, `|`, `(`, `)`, backticks and unquoted newlines), keeps quoted text
//! inside one token, and drops a heredoc body unless that body is fed to a
//! shell. A quote that never closes falls back to splitting the text on
//! whitespace with its quote characters stripped: the call is worth reading even
//! when it no longer parses.

/// One command string, read: its simple commands and the heredoc bodies a shell
/// would run.
pub struct Scan {
    pub segments: Vec<Vec<String>>,
    pub bodies: Vec<String>,
}

/// The characters that end a bare word.
const SEPARATORS: [char; 6] = ['\n', ';', '&', '|', '(', ')'];

/// What ends a word when the quotes are stripped.
const QUOTES: [char; 2] = ['\'', '"'];

/// The simple commands of `command`, with the heredoc bodies a shell runs.
pub fn scan(command: &str) -> Scan {
    match strict(command) {
        Some(scan) => scan,
        None => Scan {
            segments: vec![flat(command)],
            bodies: Vec::new(),
        },
    }
}

/// The words of `command`, or `None` where a quote or a backslash runs off the end.
fn strict(command: &str) -> Option<Scan> {
    let chars: Vec<char> = command.chars().collect();
    let mut out = Scan {
        segments: Vec::new(),
        bodies: Vec::new(),
    };
    let mut cur: Vec<String> = Vec::new();
    let mut token = String::new();
    let mut reading = false;
    let mut heredocs: Vec<(String, bool)> = Vec::new();
    let mut line = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        match c {
            ' ' | '\t' | '\r' => flush(&mut token, &mut reading, &mut cur),
            ';' | '&' | '|' | '(' | ')' | '`' => {
                flush(&mut token, &mut reading, &mut cur);
                segment(&mut cur, &mut out.segments);
            }
            '\n' => {
                flush(&mut token, &mut reading, &mut cur);
                segment(&mut cur, &mut out.segments);
                // The bodies come after the line that names them, and a body a
                // shell runs is a command of its own.
                let fed = out.segments[line..].iter().any(|s| feeds_shell(s));
                for (delimiter, tabs) in std::mem::take(&mut heredocs) {
                    let text = body(&chars, &mut i, &delimiter, tabs);
                    if fed {
                        out.bodies.push(text);
                    }
                }
                line = out.segments.len();
            }
            '\'' | '"' => {
                reading = true;
                quoted(&chars, &mut i, c, &mut token)?;
            }
            '\\' => {
                let escaped = *chars.get(i)?;
                i += 1;
                token.push(escaped);
                reading = true;
            }
            '<' if chars.get(i) == Some(&'<') => heredoc(&chars, &mut i, &mut heredocs)?,
            _ => {
                token.push(c);
                reading = true;
            }
        }
    }
    flush(&mut token, &mut reading, &mut cur);
    segment(&mut cur, &mut out.segments);
    Some(out)
}

/// End the word being read, if any.
fn flush(token: &mut String, reading: &mut bool, cur: &mut Vec<String>) {
    if *reading {
        cur.push(std::mem::take(token));
        *reading = false;
    }
}

/// End the simple command being read, if any.
fn segment(cur: &mut Vec<String>, segments: &mut Vec<Vec<String>>) {
    if !cur.is_empty() {
        segments.push(std::mem::take(cur));
    }
}

/// One quoted run, its quotes removed, appended to `token`.
fn quoted(chars: &[char], i: &mut usize, quote: char, token: &mut String) -> Option<()> {
    loop {
        let c = *chars.get(*i)?;
        *i += 1;
        if c == quote {
            return Some(());
        }
        if quote == '"' && c == '\\' {
            let escaped = *chars.get(*i)?;
            *i += 1;
            if !matches!(escaped, '"' | '\\' | '$' | '`') {
                token.push('\\');
            }
            token.push(escaped);
        } else {
            token.push(c);
        }
    }
}

/// A `<<`, `<<-` or `<<<`: a heredoc's delimiter is recorded for the line's
/// bodies, a herestring's word is an ordinary word.
fn heredoc(chars: &[char], i: &mut usize, out: &mut Vec<(String, bool)>) -> Option<()> {
    *i += 1;
    if chars.get(*i) == Some(&'<') {
        *i += 1;
        return Some(());
    }
    let tabs = chars.get(*i) == Some(&'-');
    if tabs {
        *i += 1;
    }
    while matches!(chars.get(*i), Some(' ') | Some('\t')) {
        *i += 1;
    }
    let delimiter = word(chars, i)?;
    if !delimiter.is_empty() {
        out.push((delimiter, tabs));
    }
    Some(())
}

/// A heredoc delimiter: a bare word, or a quoted one whose quotes are dropped.
fn word(chars: &[char], i: &mut usize) -> Option<String> {
    let mut text = String::new();
    match chars.get(*i) {
        Some('"') | Some('\'') => {
            let quote = chars[*i];
            *i += 1;
            quoted(chars, i, quote, &mut text)?;
        }
        _ => {
            while let Some(&c) = chars.get(*i) {
                if c.is_whitespace() || SEPARATORS.contains(&c) || c == '<' || c == '>' {
                    break;
                }
                *i += 1;
                text.push(c);
            }
        }
    }
    Some(text)
}

/// A heredoc body, up to its terminator; an unterminated body runs to the end.
fn body(chars: &[char], i: &mut usize, delimiter: &str, tabs: bool) -> String {
    let mut text = String::new();
    while *i < chars.len() {
        let start = *i;
        let mut end = start;
        while end < chars.len() && chars[end] != '\n' {
            end += 1;
        }
        let line: String = chars[start..end].iter().collect();
        let terminator = if tabs { line.trim_start_matches('\t') } else { line.as_str() };
        *i = if end < chars.len() { end + 1 } else { end };
        if terminator == delimiter {
            break;
        }
        text.push_str(&line);
        text.push('\n');
    }
    text
}

/// True when the simple command runs its stdin as a script, so a heredoc fed to
/// it is a command too.
fn feeds_shell(segment: &[String]) -> bool {
    segment.first().is_some_and(|program| is_shell(program))
}

/// The fallback for a quote that never closes: the quote characters stripped and
/// the text split on whitespace.
fn flat(command: &str) -> Vec<String> {
    command
        .split(|c: char| c.is_whitespace() || QUOTES.contains(&c))
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

/// True for the shells whose heredoc body runs as a command.
pub fn is_shell(program: &str) -> bool {
    ["sh", "bash", "zsh"].contains(&basename(program))
}

/// The last path component of `word`.
pub fn basename(word: &str) -> &str {
    match word.rfind('/') {
        Some(at) => &word[at + 1..],
        None => word,
    }
}
