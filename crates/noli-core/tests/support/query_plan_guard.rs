//! The SQLite query-plan guard (PERFORMANCE.md section 5, `docs/query-plans.md`).
//!
//! Core (`crates/noli-core/tests/query_plans.rs`) and the Gateway
//! (`crates/noli-gateway/tests/query_plans.rs`) include this file with `#[path]`.
//!
//! Statements are discovered from production sources rather than kept in a
//! hand-written list, so a new statement is checked the moment it is written:
//! every string literal that starts with an upper-case `SELECT`, `INSERT`,
//! `UPDATE`, `DELETE`, `WITH` or `REPLACE`, plus the statements built by
//! `concat!` macros. Test code is skipped (`*_tests.rs`, `#[cfg(test)]` items
//! and the files of `#[cfg(test)] mod name;`). `format!` placeholders take the
//! value of a same-file `&str` const, or the values registered as an
//! [`Expansion`]; a placeholder with neither fails the guard, which is how a
//! composed statement is registered.
//!
//! Each statement is planned with `EXPLAIN QUERY PLAN` against a migrated
//! database. A full scan (`SCAN t`, `SCAN t USING INDEX i`) or a temporary
//! B-tree fails unless an [`Allow`] entry names exactly that statement and
//! those plan steps with a reason. Unused or stale entries fail too, so the
//! allowlist stays the reviewed list of exceptions. Noli never runs `ANALYZE`,
//! so plans depend only on the schema; the production-sized tests check that.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    path::{Path, PathBuf},
};

use rusqlite::{Connection, types::Value};

/// One discovered statement.
#[derive(Clone, Debug)]
pub struct Statement {
    /// Path relative to `crates/`, e.g. `noli-core/src/store.rs`.
    pub file: String,
    pub line: usize,
    /// The enclosing `fn` or `const`.
    pub site: String,
    /// Whitespace-normalized SQL.
    pub sql: String,
}

/// Values of a `format!` placeholder (`{filter}`, `{}`) in the statements
/// of `file` that start with `template`.
pub struct Expansion {
    pub file: &'static str,
    pub template: &'static str,
    pub placeholder: &'static str,
    pub values: &'static [&'static str],
}

/// A reviewed full scan or temporary B-tree.
pub struct Allow {
    pub file: &'static str,
    /// Prefix of the normalized statement. ` ... ` separates further
    /// fragments that must follow in order (for statements that differ
    /// only in their tail).
    pub sql: &'static str,
    /// Exactly the flagged plan steps, or [`UNPREPARED`].
    pub plan: &'static [&'static str],
    pub why: &'static str,
}

/// An [`Allow`] plan for a statement that does not prepare against the
/// migrated schema (a prefix completed elsewhere, or a temporary table).
pub const UNPREPARED: &str = "(does not prepare)";

/// A statement with its plan.
pub struct Checked {
    pub statement: Statement,
    pub plan: Result<Vec<String>, String>,
    pub flagged: Vec<String>,
    pub allowed: Option<usize>,
}

pub fn normalize(sql: &str) -> String {
    sql.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether `sql` matches an [`Allow::sql`] pattern.
fn matches(sql: &str, pattern: &str) -> bool {
    let mut parts = pattern.split(" ... ").map(normalize);
    let Some(rest) = parts.next().and_then(|prefix| sql.strip_prefix(prefix.as_str())) else { return false };
    let mut rest = rest;
    for part in parts {
        match rest.find(part.as_str()) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    true
}

/// Plan steps that read a whole table or index, or sort in a temporary
/// B-tree. Scans of a bound JSON array (`json_each`), a constant row or a
/// materialized subquery are proportional to their input, not to a table.
pub fn flagged(plan: &[String]) -> Vec<String> {
    plan.iter()
        .filter(|step| {
            (step.starts_with("SCAN ")
                && !step.starts_with("SCAN CONSTANT ROW")
                && !step.starts_with("SCAN (subquery")
                && !step.contains("VIRTUAL TABLE"))
                || step.contains("USE TEMP B-TREE")
        })
        .cloned()
        .collect()
}

/// `EXPLAIN QUERY PLAN` details, every parameter bound to NULL.
pub fn plan(conn: &Connection, sql: &str) -> Result<Vec<String>, String> {
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).map_err(|e| e.to_string())?;
    let nulls = vec![Value::Null; stmt.parameter_count()];
    stmt.query_map(rusqlite::params_from_iter(nulls), |row| row.get::<_, String>(3))
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())
}

/// Statements in the production sources under `roots` (relative to `crates`).
/// Panics on a placeholder without a value.
pub fn discover(crates: &Path, roots: &[&str], expansions: &[Expansion]) -> Vec<Statement> {
    let mut files = Vec::new();
    for root in roots {
        collect_rs(&crates.join(root), &mut files);
    }
    files.sort();
    let parsed: Vec<(PathBuf, Source)> = files
        .iter()
        .map(|path| (path.clone(), Source::parse(&std::fs::read_to_string(path).unwrap())))
        .collect();
    // Files of `#[cfg(test)] mod x;`, and every module declared by test files.
    let mut test_files: Vec<PathBuf> =
        parsed.iter().flat_map(|(path, source)| source.module_files(path, &source.test_mods)).collect();
    let is_test = |path: &Path, tests: &[PathBuf]| {
        path.file_name().unwrap().to_string_lossy().ends_with("_tests.rs") || tests.iter().any(|test| same_file(test, path))
    };
    loop {
        let more: Vec<PathBuf> = parsed
            .iter()
            .filter(|(path, _)| is_test(path, &test_files))
            .flat_map(|(path, source)| source.module_files(path, &source.mods))
            .filter(|module| module.exists() && !test_files.iter().any(|test| same_file(test, module)))
            .collect();
        if more.is_empty() {
            break;
        }
        test_files.extend(more);
    }
    let mut out = Vec::new();
    let mut missing = Vec::new();
    for (path, source) in &parsed {
        if is_test(path, &test_files) {
            continue;
        }
        let file = path.strip_prefix(crates).unwrap().to_string_lossy().replace('\\', "/");
        let (statements, errors) = source.discover(&file, expansions);
        out.extend(statements);
        missing.extend(errors);
    }
    assert!(
        missing.is_empty(),
        "composed statements must be complete literals, or register an Expansion for their placeholders:\n{}",
        missing.join("\n")
    );
    out
}

/// Statements of one production source `text` (named `file`), or the
/// composed statements the guard cannot reconstruct. For the guard's tests.
pub fn discover_text(file: &str, text: &str, expansions: &[Expansion]) -> (Vec<Statement>, Vec<String>) {
    Source::parse(text).discover(file, expansions)
}

/// Plans every statement and matches it against `allow`.
pub fn check<'a>(statements: &[Statement], db: impl Fn(&Statement) -> &'a Connection, allow: &[Allow]) -> Vec<Checked> {
    statements
        .iter()
        .map(|statement| {
            let plan = plan(db(statement), &statement.sql);
            let flagged = match &plan {
                Ok(plan) => flagged(plan),
                Err(_) => vec![UNPREPARED.to_owned()],
            };
            // Only a flagged statement takes an entry: the first matching
            // entry with exactly its steps, else the first matching entry
            // (reported as stale). An entry no statement takes is unused.
            let candidates = || allow.iter().enumerate().filter(|(_, e)| e.file == statement.file && matches(&statement.sql, e.sql));
            let allowed = if flagged.is_empty() {
                None
            } else {
                candidates().find(|(_, e)| e.plan == flagged.as_slice()).or_else(|| candidates().next()).map(|(i, _)| i)
            };
            Checked { statement: statement.clone(), plan, flagged, allowed }
        })
        .collect()
}

/// Fails on an unreviewed scan or sort, and on an unused or stale allowance.
pub fn assert_reviewed(checked: &[Checked], allow: &[Allow]) {
    let mut failures = Vec::new();
    let mut used = vec![false; allow.len()];
    for c in checked {
        let s = &c.statement;
        match c.allowed {
            Some(index) => {
                used[index] = true;
                let expected: Vec<&str> = allow[index].plan.to_vec();
                if c.flagged != expected {
                    failures.push(format!(
                        "{}:{} ({}): allowlisted steps {expected:?} but the plan flags {:?}\n  {}\n  plan: {:?}",
                        s.file, s.line, s.site, c.flagged, s.sql, c.plan
                    ));
                }
            }
            None if !c.flagged.is_empty() => failures.push(format!(
                "{}:{} ({}): {:?} is not on the reviewed allowlist; add an index, or an Allow entry with a measured reason\n  {}\n  plan: {:?}",
                s.file, s.line, s.site, c.flagged, s.sql, c.plan
            )),
            None => {}
        }
    }
    for (entry, used) in allow.iter().zip(used) {
        if !used {
            failures.push(format!("unused allowlist entry {}: `{}`", entry.file, entry.sql));
        }
    }
    assert!(failures.is_empty(), "query-plan guard:\n{}", failures.join("\n\n"));
}

/// Markdown rows for `docs/query-plans.md`: one per statement, grouped by file.
pub fn inventory(checked: &[Checked], allow: &[Allow]) -> String {
    let mut by_file: BTreeMap<&str, Vec<&Checked>> = BTreeMap::new();
    for c in checked {
        by_file.entry(&c.statement.file).or_default().push(c);
    }
    let mut out = String::new();
    for (file, rows) in by_file {
        let _ = writeln!(out, "\n#### `{file}`\n\n| Site | Statement | Plan |\n| --- | --- | --- |");
        for c in rows {
            let mut sql = c.statement.sql.clone();
            if sql.len() > 160 {
                let mut cut = 157;
                while !sql.is_char_boundary(cut) {
                    cut -= 1;
                }
                sql.truncate(cut);
                sql.push_str("...");
            }
            let plan = match &c.plan {
                Ok(plan) => plan
                    .iter()
                    .map(|step| if c.flagged.contains(step) { format!("**{step}**") } else { step.clone() })
                    .collect::<Vec<_>>()
                    .join("<br>"),
                Err(error) => format!("**{UNPREPARED}**: {error}"),
            };
            let plan = match c.allowed {
                Some(index) if !c.flagged.is_empty() => format!("{plan}<br>*Allowed:* {}", allow[index].why),
                _ => plan,
            };
            let _ = writeln!(out, "| `{}` | `{}` | {} |", c.statement.site, sql.replace('|', "\\|"), plan.replace('|', "\\|"));
        }
    }
    out
}

/// Replaces the text between `<!-- {marker}:begin -->` and `<!-- {marker}:end -->`.
pub fn replace_section(doc: &Path, marker: &str, body: &str) {
    let text = std::fs::read_to_string(doc).unwrap();
    let begin = format!("<!-- {marker}:begin -->");
    let end = format!("<!-- {marker}:end -->");
    let start = text.find(&begin).expect("begin marker") + begin.len();
    let stop = text.find(&end).expect("end marker");
    std::fs::write(doc, format!("{}\n{}\n{}", &text[..start], body.trim(), &text[stop..])).unwrap();
}

fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_rs(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Expands `format!` placeholders; `Err` names one without a value.
fn expand(sql: &str, consts: &BTreeMap<String, String>, file: &str, expansions: &[Expansion]) -> Result<Vec<String>, String> {
    // Literal text and placeholders, outside SQL quotes.
    let mut parts: Vec<Result<String, String>> = vec![Ok(String::new())];
    let chars: Vec<char> = sql.chars().collect();
    let mut quoted = false;
    let mut i = 0;
    let push = |parts: &mut Vec<Result<String, String>>, c: char| match parts.last_mut() {
        Some(Ok(text)) => text.push(c),
        _ => parts.push(Ok(c.to_string())),
    };
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            quoted = !quoted;
        } else if !quoted && c == '{' && chars.get(i + 1) == Some(&'{') {
            push(&mut parts, '{');
            i += 2;
            continue;
        } else if !quoted && c == '}' && chars.get(i + 1) == Some(&'}') {
            push(&mut parts, '}');
            i += 2;
            continue;
        } else if !quoted && c == '{' {
            let close = chars[i..].iter().position(|&c| c == '}').map(|n| i + n).ok_or_else(|| "unclosed {".to_owned())?;
            let name: String = chars[i + 1..close].iter().collect();
            parts.push(Err(format!("{{{name}}}")));
            i = close + 1;
            continue;
        }
        push(&mut parts, c);
        i += 1;
    }
    let mut out = vec![String::new()];
    for part in parts {
        let values: Vec<String> = match part {
            Ok(text) => vec![text],
            Err(placeholder) => {
                let name = placeholder.trim_matches(|c| c == '{' || c == '}');
                if let Some(value) = consts.get(name) {
                    vec![value.clone()]
                } else {
                    let values: Vec<String> = expansions
                        .iter()
                        .filter(|e| e.file == file && e.placeholder == placeholder && normalize(sql).starts_with(&normalize(e.template)))
                        .flat_map(|e| e.values.iter().map(|v| (*v).to_owned()))
                        .collect();
                    if values.is_empty() {
                        return Err(placeholder);
                    }
                    values
                }
            }
        };
        out = out.iter().flat_map(|prefix| values.iter().map(move |v| format!("{prefix}{v}"))).collect();
    }
    Ok(out)
}

/// Splits a batch on `;` outside SQL quotes.
fn split(sql: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for c in sql.chars() {
        match c {
            '\'' => {
                quoted = !quoted;
                current.push(c);
            }
            ';' if !quoted => out.push(std::mem::take(&mut current)),
            _ => current.push(c),
        }
    }
    out.push(current);
    out.into_iter().filter(|part| !part.trim().is_empty()).collect()
}

fn is_sql(text: &str) -> bool {
    let text = text.trim_start();
    ["SELECT", "INSERT", "UPDATE", "DELETE", "WITH", "REPLACE"]
        .iter()
        .any(|keyword| text.strip_prefix(keyword).is_some_and(|rest| rest.starts_with(char::is_whitespace)))
}

/// Whether composed text looks like SQL without starting a statement: an
/// upper-case keyword anywhere, or a leading upper-case word that begins one
/// (`"SEL"`). Such compositions must reconstruct, or the guard fails.
fn mentions_sql(text: &str) -> bool {
    const KEYWORDS: [&str; 10] = ["SELECT", "INSERT", "UPDATE", "DELETE", "REPLACE", "WITH", "FROM", "WHERE", "JOIN", "VALUES"];
    let words: Vec<&str> = text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).filter(|w| !w.is_empty()).collect();
    words.iter().any(|w| KEYWORDS.contains(w))
        || words.first().is_some_and(|w| w.len() >= 3 && w.bytes().all(|b| b.is_ascii_uppercase()) && KEYWORDS.iter().any(|k| k.starts_with(w)))
}

fn is_ident(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// A macro whose body is `concat!` of literals and its `$literal` parameters.
struct SqlMacro {
    params: Vec<String>,
    parts: Vec<Result<String, String>>,
}

/// A Rust file: its text, the same text with comments and string contents
/// blanked (`code`), and its string literals.
struct Source {
    text: String,
    code: Vec<u8>,
    strings: Vec<(usize, usize, String)>,
    skipped: Vec<(usize, usize)>,
    test_mods: Vec<String>,
    mods: Vec<String>,
    macros: BTreeMap<String, (usize, usize, SqlMacro)>,
    consts: BTreeMap<String, String>,
}

impl Source {
    fn parse(text: &str) -> Self {
        let bytes = text.as_bytes();
        let mut code = bytes.to_vec();
        let mut strings = Vec::new();
        let blank = |code: &mut Vec<u8>, from: usize, to: usize| {
            for b in &mut code[from..to] {
                if *b != b'\n' {
                    *b = b' ';
                }
            }
        };
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            let prev_ident = i > 0 && is_ident(bytes[i - 1]);
            if bytes[i..].starts_with(b"//") {
                let end = bytes[i..].iter().position(|&b| b == b'\n').map_or(bytes.len(), |n| i + n);
                blank(&mut code, i, end);
                i = end;
            } else if bytes[i..].starts_with(b"/*") {
                let (mut depth, mut j) = (1, i + 2);
                while j < bytes.len() && depth > 0 {
                    if bytes[j..].starts_with(b"/*") {
                        depth += 1;
                        j += 2;
                    } else if bytes[j..].starts_with(b"*/") {
                        depth -= 1;
                        j += 2;
                    } else {
                        j += 1;
                    }
                }
                blank(&mut code, i, j);
                i = j;
            } else if !prev_ident && (b == b'r' || (b == b'b' && bytes.get(i + 1) == Some(&b'r')))
                && {
                    let start = if b == b'b' { i + 2 } else { i + 1 };
                    let hashes = bytes[start..].iter().take_while(|&&b| b == b'#').count();
                    bytes.get(start + hashes) == Some(&b'"')
                }
            {
                let start = if b == b'b' { i + 2 } else { i + 1 };
                let hashes = bytes[start..].iter().take_while(|&&b| b == b'#').count();
                let open = start + hashes + 1;
                let mut close = open;
                loop {
                    if bytes[close] == b'"' && bytes[close + 1..].iter().take(hashes).filter(|&&b| b == b'#').count() == hashes {
                        break;
                    }
                    close += 1;
                }
                strings.push((i, close + 1 + hashes, text[open..close].to_owned()));
                blank(&mut code, i, close + 1 + hashes);
                i = close + 1 + hashes;
            } else if b == b'"' {
                let mut value = String::new();
                let mut j = i + 1;
                while bytes[j] != b'"' {
                    if bytes[j] == b'\\' {
                        match bytes[j + 1] {
                            b'\n' | b'\r' => {
                                j += 1;
                                while bytes[j].is_ascii_whitespace() {
                                    j += 1;
                                }
                                continue;
                            }
                            b'n' => value.push('\n'),
                            b't' => value.push('\t'),
                            b'r' => value.push('\r'),
                            b'0' => value.push('\0'),
                            b'u' => {
                                let close = j + bytes[j..].iter().position(|&b| b == b'}').unwrap();
                                let hex = &text[j + 3..close];
                                value.push(char::from_u32(u32::from_str_radix(hex, 16).unwrap()).unwrap());
                                j = close + 1;
                                continue;
                            }
                            b'x' => {
                                value.push(u8::from_str_radix(&text[j + 2..j + 4], 16).unwrap() as char);
                                j += 4;
                                continue;
                            }
                            other => value.push(other as char),
                        }
                        j += 2;
                    } else {
                        let len = text[j..].chars().next().unwrap().len_utf8();
                        value.push_str(&text[j..j + len]);
                        j += len;
                    }
                }
                let start = if prev_ident && bytes[i - 1] == b'b' { i - 1 } else { i };
                strings.push((start, j + 1, value));
                blank(&mut code, i, j + 1);
                i = j + 1;
            } else if b == b'\'' {
                // A char literal ('x', '\n', '"', 'é'), or a lifetime.
                let end = if bytes.get(i + 1) == Some(&b'\\') {
                    bytes[i + 2..].iter().position(|&b| b == b'\'').map(|n| i + 3 + n)
                } else {
                    let len = text[i + 1..].chars().next().map_or(1, char::len_utf8);
                    (bytes.get(i + 1 + len) == Some(&b'\'')).then_some(i + 2 + len)
                };
                match end {
                    Some(end) => {
                        blank(&mut code, i, end);
                        i = end;
                    }
                    None => i += 1,
                }
            } else {
                i += 1;
            }
        }
        let mut source = Source {
            text: text.to_owned(),
            code,
            strings,
            skipped: Vec::new(),
            test_mods: Vec::new(),
            mods: Vec::new(),
            macros: BTreeMap::new(),
            consts: BTreeMap::new(),
        };
        source.find_test_items();
        source.find_macros();
        source.find_consts();
        source.find_mods();
        source
    }

    fn code_str(&self) -> &str {
        std::str::from_utf8(&self.code).unwrap()
    }

    /// The position after the bracket matching the opener at `open`.
    fn matching(&self, open: usize) -> usize {
        let mut depth = 0i32;
        for (i, &b) in self.code.iter().enumerate().skip(open) {
            match b {
                b'{' | b'(' | b'[' => depth += 1,
                b'}' | b')' | b']' => {
                    depth -= 1;
                    if depth == 0 {
                        return i + 1;
                    }
                }
                _ => {}
            }
        }
        self.code.len()
    }

    fn skip_space(&self, mut i: usize) -> usize {
        while i < self.code.len() && self.code[i].is_ascii_whitespace() {
            i += 1;
        }
        i
    }

    fn find_test_items(&mut self) {
        let code = self.code_str().to_owned();
        let mut from = 0;
        while let Some(found) = code[from..].find("#[cfg(test)]") {
            let start = from + found;
            let mut i = self.skip_space(start + "#[cfg(test)]".len());
            let mut path_attr = None;
            while self.code.get(i) == Some(&b'#') {
                let end = self.matching(i + 1);
                if code[i..end].starts_with("#[path") {
                    path_attr = self.strings.iter().find(|(s, _, _)| *s > i && *s < end).map(|(_, _, v)| v.clone());
                }
                i = self.skip_space(end);
            }
            // The item ends at its first `;` or its brace block.
            let mut j = i;
            while j < self.code.len() && self.code[j] != b';' && self.code[j] != b'{' {
                if matches!(self.code[j], b'(' | b'[') {
                    j = self.matching(j);
                } else {
                    j += 1;
                }
            }
            let end = if self.code.get(j) == Some(&b'{') { self.matching(j) } else { j + 1 };
            let item = code[i..j].trim();
            if let Some(name) = item.strip_prefix("pub(crate) mod ").or_else(|| item.strip_prefix("mod ")) {
                if self.code.get(j) == Some(&b';') {
                    self.test_mods.push(path_attr.unwrap_or_else(|| format!("{}.rs", name.trim())));
                }
            }
            self.skipped.push((start, end));
            from = end.max(start + 1);
        }
    }

    fn find_macros(&mut self) {
        let code = self.code_str().to_owned();
        let mut from = 0;
        while let Some(found) = code[from..].find("macro_rules!") {
            let start = from + found;
            let after = start + "macro_rules!".len();
            let open = after + code[after..].find('{').unwrap();
            let name = code[after..open].trim().to_owned();
            let end = self.matching(open);
            from = end;
            let body = &code[open..end];
            let Some(&(_, concat_open, concat_end)) = self.macro_calls("concat", open, end).first() else { continue };
            let params: Vec<String> = body
                .split("=>")
                .next()
                .unwrap()
                .split('$')
                .skip(1)
                .map(|p| p.split(':').next().unwrap().trim().to_owned())
                .collect();
            let mut parts = Vec::new();
            let mut i = concat_open + 1;
            while i < concat_end - 1 {
                if let Some((_, e, value)) = self.strings.iter().find(|(s, _, _)| *s == i) {
                    parts.push(Ok(value.clone()));
                    i = *e;
                } else if self.code[i] == b'$' {
                    let len = self.code[i + 1..].iter().take_while(|&&b| is_ident(b)).count();
                    parts.push(Err(code[i + 1..i + 1 + len].to_owned()));
                    i += 1 + len;
                } else {
                    i += 1;
                }
            }
            // Only SQL macros are expanded at their calls; other macro bodies
            // are scanned like any code.
            if parts.iter().any(|p| matches!(p, Ok(text) if is_sql(text))) {
                self.skipped.push((start, end));
                self.macros.insert(name, (start, end, SqlMacro { params, parts }));
            }
        }
    }

    fn find_consts(&mut self) {
        let code = self.code_str().to_owned();
        let mut from = 0;
        while let Some(found) = code[from..].find("const ") {
            let start = from + found;
            from = start + 6;
            if start > 0 && is_ident(self.code[start - 1]) {
                continue;
            }
            let rest = &code[start + 6..];
            let Some(colon) = rest.find(':') else { continue };
            let name = rest[..colon].trim();
            if !name.bytes().all(is_ident) {
                continue;
            }
            let Some(semi) = rest.find(';') else { continue };
            let decl = &rest[colon + 1..semi];
            let Some(eq) = decl.find('=') else { continue };
            if !matches!(decl[..eq].trim(), "&str" | "&'static str") || !decl[eq + 1..].trim().is_empty() {
                continue;
            }
            let lo = start + 6 + colon + 1 + eq;
            let hi = start + 6 + semi;
            let literals: Vec<_> = self.strings.iter().filter(|(s, _, _)| *s > lo && *s < hi).collect();
            if let [(_, _, value)] = literals.as_slice() {
                self.consts.insert(name.to_owned(), value.clone());
            }
        }
    }

    /// Candidate files of the modules `names` declared in `path`.
    fn module_files(&self, path: &Path, names: &[String]) -> Vec<PathBuf> {
        let dir = path.parent().unwrap();
        let stem = path.file_stem().unwrap().to_string_lossy();
        let nested = if matches!(stem.as_ref(), "lib" | "main" | "mod") { dir.to_path_buf() } else { dir.join(stem.as_ref()) };
        names
            .iter()
            .flat_map(|name| {
                let name = Path::new(name);
                [dir.join(name), nested.join(name), nested.join(name.with_extension("")).join("mod.rs")]
            })
            .collect()
    }

    /// Every `mod name;` declaration, as `name.rs` or its `#[path]`.
    fn find_mods(&mut self) {
        let code = self.code_str().to_owned();
        let mut from = 0;
        while let Some(found) = code[from..].find("mod ") {
            let at = from + found;
            from = at + 4;
            if at > 0 && is_ident(self.code[at - 1]) {
                continue;
            }
            let name: String = code[at + 4..].chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            if name.is_empty() || !code[at + 4 + name.len()..].trim_start().starts_with(';') {
                continue;
            }
            // A `#[path = "..."]` among the attributes just before the item.
            let before = code[..at].trim_end();
            let before = before.strip_suffix("pub(crate)").or_else(|| before.strip_suffix("pub")).unwrap_or(before).trim_end();
            let mut file = format!("{name}.rs");
            if before.ends_with(']') {
                if let Some(attr) = before.rfind("#[path") {
                    if let Some((_, _, value)) = self.strings.iter().find(|(s, _, _)| *s > attr && *s < before.len()) {
                        file = value.clone();
                    }
                }
            }
            self.mods.push(file);
        }
    }

    fn skipped(&self, offset: usize) -> bool {
        self.skipped.iter().any(|&(start, end)| offset >= start && offset < end)
    }

    /// Statements of this file, or descriptions of composed statements the
    /// guard cannot reconstruct: it fails closed rather than plan a fragment.
    fn discover(&self, file: &str, expansions: &[Expansion]) -> (Vec<Statement>, Vec<String>) {
        let mut out = Vec::new();
        let mut errors = Vec::new();
        for (offset, template) in self.statements(file, expansions) {
            let line = self.text[..offset].matches('\n').count() + 1;
            let site = self.site(offset);
            let at = format!("{file}:{line} ({site})");
            let template = match template {
                Ok(template) => template,
                Err(error) => {
                    errors.push(format!("{at}: {error}"));
                    continue;
                }
            };
            match expand(&template, &self.consts, file, expansions) {
                Ok(all) => {
                    for sql in all {
                        if !is_sql(&sql) {
                            errors.push(format!("{at}: `{}` does not expand to a statement", normalize(&template)));
                            continue;
                        }
                        for part in split(&sql) {
                            out.push(Statement { file: file.to_owned(), line, site: site.clone(), sql: normalize(&part) });
                        }
                    }
                }
                Err(placeholder) => errors.push(format!("{at}: {placeholder} in `{}`", normalize(&template))),
            }
        }
        (out, errors)
    }

    /// A literal that completes a statement after a leading placeholder
    /// (`"{SELECT} WHERE ..."`, `"{} FROM t"`): its placeholder is a SQL
    /// const, a registered expansion, or the rest reads as SQL. Such a
    /// literal must then expand, or the guard fails.
    fn leads_with_placeholder(&self, value: &str, file: &str, expansions: &[Expansion]) -> bool {
        let Some((name, rest)) = value.trim_start().strip_prefix('{').and_then(|rest| rest.split_once('}')) else { return false };
        if name.starts_with('{') {
            return false;
        }
        let placeholder = format!("{{{name}}}");
        self.consts.get(name).is_some_and(|sql| is_sql(sql))
            || expansions.iter().any(|e| e.file == file && e.placeholder == placeholder && normalize(value).starts_with(&normalize(e.template)))
            || rest
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .any(|word| matches!(word, "FROM" | "WHERE" | "SET" | "VALUES" | "INTO" | "JOIN" | "ORDER" | "GROUP" | "LIMIT"))
    }

    /// Invocations of macro `name` in `lo..hi` as (name offset, opening
    /// delimiter, end): `name!(…)`, `name![…]` or `name!{…}`, with any
    /// whitespace or comments around `!`.
    fn macro_calls(&self, name: &str, lo: usize, hi: usize) -> Vec<(usize, usize, usize)> {
        let code = &self.code_str()[..hi];
        let mut out = Vec::new();
        let mut from = lo;
        while let Some(found) = code[from..].find(name) {
            let at = from + found;
            from = at + name.len();
            if (at > 0 && is_ident(self.code[at - 1])) || self.code.get(from).is_some_and(|&b| is_ident(b)) {
                continue;
            }
            let bang = self.skip_space(from);
            if self.code.get(bang) != Some(&b'!') {
                continue;
            }
            let open = self.skip_space(bang + 1);
            if open < hi && matches!(self.code[open], b'(' | b'[' | b'{') {
                out.push((at, open, self.matching(open)));
            }
        }
        out
    }

    /// Statement templates with their offsets: SQL literals, literals that
    /// lead with a placeholder, direct `concat!` calls and SQL macro calls.
    fn statements(&self, file: &str, expansions: &[Expansion]) -> Vec<(usize, Result<String, String>)> {
        let code = self.code_str();
        let is_statement = |value: &str| is_sql(value) || self.leads_with_placeholder(value, file, expansions);
        let mut out = Vec::new();
        // A direct `concat!` is one statement: its literal arguments are
        // concatenated first, then classified, so a keyword split across
        // arguments is still found. A SQL-looking composition with any
        // non-literal argument fails.
        let mut consumed = Vec::new();
        for (at, open, end) in self.macro_calls("concat", 0, self.code.len()) {
            if self.skipped(at) {
                continue;
            }
            let args: Vec<&String> = self.strings.iter().filter(|(s, _, _)| *s > open && *s < end).map(|(_, _, v)| v).collect();
            let joined: String = args.iter().map(|v| v.as_str()).collect();
            if !(is_statement(&joined) || mentions_sql(&joined) || args.iter().any(|v| is_statement(v) || mentions_sql(v))) {
                continue;
            }
            consumed.push((open, end));
            let non_literal = code[open + 1..end - 1].bytes().any(|b| !b.is_ascii_whitespace() && b != b',');
            out.push((
                at,
                if non_literal {
                    Err("`concat!` with a non-literal argument; compose the statement from literals".to_owned())
                } else {
                    Ok(joined)
                },
            ));
        }
        for (start, _, value) in &self.strings {
            if !self.skipped(*start) && !consumed.iter().any(|&(open, end)| *start > open && *start < end) && is_statement(value) {
                out.push((*start, Ok(value.clone())));
            }
        }
        for (name, (def_start, def_end, mac)) in &self.macros {
            for (at, _, end) in self.macro_calls(name, 0, self.code.len()) {
                if (at >= *def_start && at < *def_end) || self.skipped(at) {
                    continue;
                }
                let args: Vec<&String> = self.strings.iter().filter(|(s, _, _)| *s > at && *s < end).map(|(_, _, v)| v).collect();
                let sql: Result<String, String> = mac
                    .parts
                    .iter()
                    .map(|part| match part {
                        Ok(text) => Ok(text.clone()),
                        Err(param) => mac
                            .params
                            .iter()
                            .position(|p| p == param)
                            .and_then(|index| args.get(index).map(|arg| (*arg).clone()))
                            .ok_or_else(|| format!("`{name}!` argument `${param}` is not a literal")),
                    })
                    .collect();
                out.push((at, sql));
            }
        }
        out.sort_by_key(|(offset, _)| *offset);
        out
    }

    /// The `fn` or `const` that encloses `offset`.
    fn site(&self, offset: usize) -> String {
        let code = &self.code_str()[..offset];
        let last = |keyword: &str| {
            let mut best = None;
            let mut from = 0;
            while let Some(found) = code[from..].find(keyword) {
                let at = from + found;
                from = at + keyword.len();
                if at == 0 || !is_ident(self.code[at - 1]) {
                    let name: String = code[at + keyword.len()..].chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                    if !name.is_empty() {
                        best = Some((at, name));
                    }
                }
            }
            best
        };
        match (last("fn "), last("const ")) {
            (Some(f), Some(c)) => if f.0 > c.0 { f.1 } else { c.1 },
            (Some(f), None) => f.1,
            (None, Some(c)) => c.1,
            (None, None) => String::new(),
        }
    }
}
