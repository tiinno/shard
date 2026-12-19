//! Streams statements out of a SQL script, line by line, so dumps of any size can be restored.
//! Knows quotes, `E'..'` escapes, `$tag$` bodies, nested block comments, `BEGIN ... END` bodies
//! (SQLite triggers, SQL-standard Postgres functions), `COPY ... FROM stdin` data blocks and
//! psql meta-commands (`\connect`, `\restrict`, ...), which are skipped.
//! In MySQL mode it follows the mysql client instead: `DELIMITER`, backslash escapes in both
//! quote kinds, backtick names, `#` comments and executable `/*! ... */` comments (kept).

use std::collections::VecDeque;
use std::io::BufRead;

use crate::driver::Result;

#[derive(Debug, PartialEq)]
pub struct Stmt {
    pub sql: String,
    /// 1-based line where the statement starts, for error messages.
    pub line: usize,
    /// `COPY ... FROM stdin`: read its rows with `Splitter::copy_line` next.
    pub copy: bool,
}

enum State {
    Normal,
    /// A string or quoted name ending at `q`; a doubled `q` stays inside.
    Quote { q: char, escape: bool },
    Bracket,
    /// MySQL `/*! ... */`: the server runs what is inside, so it stays in the statement.
    Kept,
    Dollar(String),
    Block(u32),
}

pub struct Splitter<R> {
    r: R,
    sqlite: bool,
    mysql: bool,
    /// MySQL `DELIMITER` other than `;`.
    delimiter: Option<String>,
    state: State,
    buf: String,
    start_line: usize,
    word: String,
    /// The statement's first words, upper-cased: enough to spot CREATE [OR REPLACE] FUNCTION.
    words: Vec<String>,
    depth: i32,
    queue: VecDeque<Stmt>,
    line: usize,
    pub bytes: u64,
    pub meta_skipped: usize,
}

fn ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl<R: BufRead> Splitter<R> {
    pub fn new(r: R, sqlite: bool) -> Self {
        Self {
            r,
            sqlite,
            mysql: false,
            delimiter: None,
            state: State::Normal,
            buf: String::new(),
            start_line: 0,
            word: String::new(),
            words: Vec::new(),
            depth: 0,
            queue: VecDeque::new(),
            line: 0,
            bytes: 0,
            meta_skipped: 0,
        }
    }

    pub fn mysql(r: R) -> Self {
        Self { mysql: true, ..Self::new(r, false) }
    }

    fn read_line(&mut self) -> Result<Option<String>> {
        let mut line = String::new();
        let n = self.r.read_line(&mut line).map_err(|e| format!("line {}: {e} (is the file UTF-8 text?)", self.line + 1))?;
        if n == 0 {
            return Ok(None);
        }
        self.bytes += n as u64;
        self.line += 1;
        Ok(Some(line))
    }

    pub fn next(&mut self) -> Result<Option<Stmt>> {
        while self.queue.is_empty() {
            let Some(line) = self.read_line()? else {
                self.end_statement();
                break;
            };
            if matches!(self.state, State::Normal) && self.buf.trim().is_empty() && line.trim_start().starts_with('\\') {
                self.meta_skipped += 1;
                continue;
            }
            if self.mysql && matches!(self.state, State::Normal) && self.buf.trim().is_empty() {
                let t = line.trim();
                // Bytes, not a str slice: byte 10 may fall inside a multi-byte character.
                if t.len() > 10 && t.as_bytes()[..10].eq_ignore_ascii_case(b"DELIMITER ") {
                    let d = t[10..].trim();
                    self.delimiter = (d != ";").then(|| d.to_owned());
                    continue;
                }
            }
            self.feed(&line);
        }
        Ok(self.queue.pop_front())
    }

    /// One data line of the COPY just returned, newline included; `None` at its `\.` end.
    pub fn copy_line(&mut self) -> Result<Option<String>> {
        let Some(line) = self.read_line()? else { return Err("COPY data has no terminating \\. line".into()) };
        Ok(if line.trim_end_matches(['\n', '\r']) == "\\." { None } else { Some(line) })
    }

    fn push(&mut self, c: char) {
        if self.buf.trim().is_empty() && !c.is_whitespace() {
            self.buf.clear();
            self.start_line = self.line;
        }
        self.buf.push(c);
    }

    fn end_word(&mut self) {
        if self.word.is_empty() {
            return;
        }
        let w = std::mem::take(&mut self.word).to_uppercase();
        if self.words.len() < 5 {
            self.words.push(w.clone());
        }
        if self.has_body() {
            match w.as_str() {
                "BEGIN" | "CASE" => self.depth += 1,
                "END" => self.depth -= 1,
                _ => {}
            }
        }
    }

    /// CREATE [OR REPLACE] [TEMP] TRIGGER/FUNCTION/PROCEDURE may hold `;` inside BEGIN ... END.
    fn has_body(&self) -> bool {
        // MySQL bodies close IF/LOOP/WHILE with END too; dumps wrap them in DELIMITER instead.
        if self.mysql {
            return false;
        }
        let mut w = self.words.iter().map(String::as_str);
        if w.next() != Some("CREATE") {
            return false;
        }
        w.find(|x| !matches!(*x, "OR" | "REPLACE" | "TEMP" | "TEMPORARY"))
            .is_some_and(|x| matches!(x, "TRIGGER" | "FUNCTION" | "PROCEDURE"))
    }

    fn end_statement(&mut self) {
        self.end_word();
        let sql = self.buf.trim().to_owned();
        if !sql.is_empty() {
            let upper = sql.to_uppercase();
            let copy = upper.starts_with("COPY ") && upper.contains(" FROM STDIN");
            self.queue.push_back(Stmt { sql, line: self.start_line, copy });
        }
        self.buf.clear();
        self.words.clear();
        self.depth = 0;
    }

    fn feed(&mut self, line: &str) {
        let ch: Vec<char> = line.chars().collect();
        let at = |i: usize| ch.get(i).copied().unwrap_or('\0');
        let mut i = 0;
        while i < ch.len() {
            let c = ch[i];
            match &mut self.state {
                State::Quote { q, escape } => {
                    let (q, escape) = (*q, *escape);
                    self.buf.push(c);
                    if escape && c == '\\' && i + 1 < ch.len() {
                        self.buf.push(ch[i + 1]);
                        i += 1;
                    } else if c == q {
                        if at(i + 1) == q {
                            self.buf.push(q);
                            i += 1;
                        } else {
                            self.state = State::Normal;
                        }
                    }
                }
                State::Kept => {
                    self.buf.push(c);
                    if c == '*' && at(i + 1) == '/' {
                        self.buf.push('/');
                        i += 1;
                        self.state = State::Normal;
                    }
                }
                State::Bracket => {
                    self.buf.push(c);
                    if c == ']' {
                        self.state = State::Normal;
                    }
                }
                State::Dollar(tag) => {
                    let tag = tag.clone();
                    if c == '$' && ch[i..].iter().take(tag.chars().count()).copied().eq(tag.chars()) {
                        self.buf.push_str(&tag);
                        i += tag.chars().count() - 1;
                        self.state = State::Normal;
                    } else {
                        self.buf.push(c);
                    }
                }
                State::Block(depth) => {
                    if c == '*' && at(i + 1) == '/' {
                        *depth -= 1;
                        i += 1;
                        if *depth == 0 {
                            self.state = State::Normal;
                            self.buf.push(' ');
                        }
                    } else if c == '/' && at(i + 1) == '*' {
                        *depth += 1;
                        i += 1;
                    }
                }
                State::Normal => {
                    if ident(c) {
                        self.word.push(c);
                        self.push(c);
                        i += 1;
                        continue;
                    }
                    let prev_ident = self.buf.chars().last().is_some_and(|p| ident(p) || p == '$');
                    let word_before = self.word.clone();
                    self.end_word();
                    if let Some(d) = &self.delimiter {
                        if ch[i..].iter().take(d.chars().count()).copied().eq(d.chars()) {
                            i += d.chars().count();
                            self.end_statement();
                            continue;
                        }
                    }
                    match c {
                        '-' if at(i + 1) == '-' => break,
                        '#' if self.mysql => break,
                        '/' if self.mysql && at(i + 1) == '*' && (at(i + 2) == '!' || (at(i + 2) == 'M' && at(i + 3) == '!')) => {
                            self.push(c);
                            self.state = State::Kept;
                        }
                        '/' if at(i + 1) == '*' => {
                            self.state = State::Block(1);
                            i += 1;
                        }
                        '\'' => {
                            // E'..' (but not, say, `type'..'`) takes backslash escapes.
                            let escape = self.mysql || word_before.eq_ignore_ascii_case("e");
                            self.push(c);
                            self.state = State::Quote { q: c, escape };
                        }
                        '"' => {
                            self.push(c);
                            self.state = State::Quote { q: c, escape: self.mysql };
                        }
                        '`' if self.mysql => {
                            self.push(c);
                            self.state = State::Quote { q: c, escape: false };
                        }
                        '[' if self.sqlite => {
                            self.push(c);
                            self.state = State::Bracket;
                        }
                        '$' if !prev_ident && !self.mysql => {
                            let mut j = i + 1;
                            while j < ch.len() && ident(ch[j]) {
                                j += 1;
                            }
                            if at(j) == '$' && !at(i + 1).is_ascii_digit() {
                                let tag: String = ch[i..=j].iter().collect();
                                self.buf.push_str(&tag);
                                i = j;
                                self.state = State::Dollar(tag);
                            } else {
                                self.push(c);
                            }
                        }
                        ';' if self.depth <= 0 && self.delimiter.is_none() => self.end_statement(),
                        _ => self.push(c),
                    }
                }
            }
            i += 1;
        }
        if matches!(self.state, State::Normal) {
            self.end_word();
            if !self.buf.is_empty() && !self.buf.ends_with('\n') {
                self.buf.push('\n');
            }
        }
    }
}

/// BEGIN / COMMIT / ROLLBACK and friends: the restore runs its own transaction around the file.
pub fn is_transaction_control(sql: &str) -> bool {
    let upper = sql.trim_start().to_uppercase();
    let mut w = upper.split(|c: char| c.is_whitespace() || c == ';').filter(|w| !w.is_empty());
    match w.next() {
        Some("BEGIN" | "COMMIT" | "END" | "ABORT") => true,
        Some("START") => w.next() == Some("TRANSACTION"),
        Some("ROLLBACK") => w.next() != Some("TO"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(sql: &str, sqlite: bool) -> Vec<String> {
        let mut s = Splitter::new(sql.as_bytes(), sqlite);
        let mut out = Vec::new();
        while let Some(st) = s.next().unwrap() {
            out.push(st.sql.clone());
            if st.copy {
                while let Some(l) = s.copy_line().unwrap() {
                    out.push(format!("data:{}", l.trim_end()));
                }
            }
        }
        out
    }

    #[test]
    fn splits_quotes_comments_and_bodies() {
        let got = split(
            "SET a = 1; SET b = 'x;y''z';\n\
             -- comment; here\n\
             /* block /* nested; */ still */ SELECT \"semi;colon\" FROM t;\n\
             CREATE FUNCTION f() RETURNS int AS $body$ SELECT 1; $body$ LANGUAGE sql;\n\
             SELECT E'it\\'s; fine', $1;\n\
             SELECT $$a;b$$, 'no-escape\\';\n",
            false,
        );
        assert_eq!(
            got,
            [
                "SET a = 1",
                "SET b = 'x;y''z'",
                "SELECT \"semi;colon\" FROM t",
                "CREATE FUNCTION f() RETURNS int AS $body$ SELECT 1; $body$ LANGUAGE sql",
                "SELECT E'it\\'s; fine', $1",
                "SELECT $$a;b$$, 'no-escape\\'",
            ]
        );
    }

    #[test]
    fn copy_blocks_and_meta_commands() {
        let got = split(
            "\\restrict abc\nCOPY public.t (a, b) FROM stdin;\n1\tx;y\n2\t\\N\n\\.\nSELECT 1;\n\\unrestrict abc\n",
            false,
        );
        assert_eq!(got, ["COPY public.t (a, b) FROM stdin", "data:1\tx;y", "data:2\t\\N", "SELECT 1"]);
    }

    #[test]
    fn begin_end_bodies() {
        let got = split(
            "CREATE TRIGGER tr AFTER INSERT ON t BEGIN\n  UPDATE u SET n = CASE WHEN 1 THEN 2 END;\n  DELETE FROM v;\nEND;\nINSERT INTO [odd;name] VALUES (1);\n",
            true,
        );
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got[0].ends_with("END"));
        let got = split("CREATE OR REPLACE FUNCTION f() RETURNS int LANGUAGE sql\nBEGIN ATOMIC\n SELECT 1;\nEND;\nSELECT 2;", false);
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[1], "SELECT 2");
    }

    fn split_mysql(sql: &str) -> Vec<String> {
        let mut s = Splitter::mysql(sql.as_bytes());
        std::iter::from_fn(|| s.next().unwrap().map(|st| st.sql)).collect()
    }

    #[test]
    fn mysql_scripts() {
        let got = split_mysql(
            "-- ข้อมูลลูกค้า\n\
             USE `ร้าน`;\n\
             /*!40101 SET NAMES utf8mb4 */;\n\
             # hash comment; here\n\
             INSERT INTO `odd;name` VALUES ('it\\'s; ok', \"dq \\\" ;\", 'back\\\\');\n\
             DELIMITER ;;\n\
             CREATE TRIGGER tr BEFORE INSERT ON t FOR EACH ROW BEGIN\n  IF NEW.a < 0 THEN SET NEW.a = 0; END IF;\nEND ;;\n\
             DELIMITER ;\n\
             SELECT $1, 2;\n",
        );
        assert_eq!(
            got,
            [
                "USE `ร้าน`",
                "/*!40101 SET NAMES utf8mb4 */",
                "INSERT INTO `odd;name` VALUES ('it\\'s; ok', \"dq \\\" ;\", 'back\\\\')",
                "CREATE TRIGGER tr BEFORE INSERT ON t FOR EACH ROW BEGIN\n  IF NEW.a < 0 THEN SET NEW.a = 0; END IF;\nEND",
                "SELECT $1, 2",
            ]
        );
    }

    #[test]
    fn transaction_control() {
        for yes in ["BEGIN", "begin transaction;", "COMMIT", "END", "ROLLBACK", "START TRANSACTION"] {
            assert!(is_transaction_control(yes), "{yes}");
        }
        for no in ["ROLLBACK TO SAVEPOINT a", "SELECT 1", "BEGINNING", "START"] {
            assert!(!is_transaction_control(no), "{no}");
        }
    }
}
