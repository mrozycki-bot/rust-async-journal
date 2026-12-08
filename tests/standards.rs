//! Checks that the repository follows the code quality standards of CONTRIBUTING.md.
//!
//! This is the Rust part of `just check` (PLAN.md section 3.7, rules 4 to 12), plus the
//! parts of rules 1 and 8 that are about files, and two consistency checks (the pinned
//! toolchain and the lock file). Rules 1 to 3 that need a tool (rustfmt, the compiler,
//! clippy) are commands in the `_check` recipe of the justfile.
//!
//! The scan walks the repository with `std::fs`, skipping `target/` and `.git/` at the root,
//! so it needs no shell tools and no `git`. The rules that look at code (comments and
//! literals blanked out) scan this file too, so a missing comment or an `#[ignore]` here
//! is found like anywhere else; only the rule that reads string literals (12) skips it,
//! because this file names the variable it looks for.
//!
//! Every rule is a function from file contents to a list of violations. It has two tests
//! of its own: one runs it on the repository, and others run it on small samples that it
//! must reject and accept. The samples are strings, so no scan finds them.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------------------
// Repository access

#[derive(Debug, Clone)]
struct SourceFile {
    /// Path relative to the repository root, with `/` as separator.
    path: String,
    text: String,
}

fn source(path: &str, text: &str) -> SourceFile {
    SourceFile {
        path: path.to_owned(),
        text: text.to_owned(),
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn walk(dir: &Path, relative: &str, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = if relative.is_empty() {
            name.clone()
        } else {
            format!("{relative}/{name}")
        };
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            // Only the root's `target/` (Cargo's output) and `.git/` are skipped: a folder
            // of that name anywhere else would hide files from every rule.
            let skipped = relative.is_empty() && (name == "target" || name == ".git");
            if !skipped {
                walk(&entry.path(), &path, out);
            }
        } else {
            out.push(path);
        }
    }
}

/// Every file of the repository (not in `target/` or `.git/`), sorted.
fn repo_paths() -> Vec<String> {
    let mut paths = Vec::new();
    walk(&repo_root(), "", &mut paths);
    paths.sort();
    paths
}

fn read_repo_file(path: &str) -> Option<String> {
    fs::read_to_string(repo_root().join(path)).ok()
}

/// The repository's files with the given extension.
fn repo_files_with_extension(extension: &str) -> Vec<SourceFile> {
    repo_paths()
        .into_iter()
        .filter(|path| path.rsplit('.').next() == Some(extension))
        .filter_map(|path| read_repo_file(&path).map(|text| SourceFile { path, text }))
        .collect()
}

fn assert_clean(rule: &str, violations: Vec<String>) {
    assert!(
        violations.is_empty(),
        "{rule} is broken:\n  {}",
        violations.join("\n  ")
    );
}

// ---------------------------------------------------------------------------------------
// A small lexer: the rules look at code, not at comments and strings

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The source with comments blanked out, and, unless `keep_strings`, the contents of
/// string and character literals too. Everything blanked becomes spaces of the same byte
/// length, and newlines stay, so offsets and line numbers are the same as in the source.
fn lex(src: &str, keep_strings: bool) -> String {
    let chars: Vec<char> = src.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(src.len());
    let blank = |out: &mut String, c: char| {
        if c == '\n' || c == '\r' {
            out.push(c);
        } else {
            for _ in 0..c.len_utf8() {
                out.push(' ');
            }
        }
    };
    let string_char = |out: &mut String, c: char| {
        if keep_strings {
            out.push(c);
        } else {
            blank(out, c);
        }
    };
    let mut i = 0;
    while i < n {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        // Line comment (this includes doc comments).
        if c == '/' && next == Some('/') {
            while i < n && chars[i] != '\n' {
                blank(&mut out, chars[i]);
                i += 1;
            }
            continue;
        }
        // Block comment, which nests.
        if c == '/' && next == Some('*') {
            let mut depth = 0_usize;
            while i < n {
                if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                    depth += 1;
                    blank(&mut out, chars[i]);
                    blank(&mut out, chars[i + 1]);
                    i += 2;
                } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    blank(&mut out, chars[i]);
                    blank(&mut out, chars[i + 1]);
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    blank(&mut out, chars[i]);
                    i += 1;
                }
            }
            continue;
        }
        // Raw string: r"...", r#"..."#, br"..."
        let after_ident = i > 0 && is_ident(chars[i - 1]);
        if !after_ident && (c == 'r' || (c == 'b' && next == Some('r'))) {
            let mut j = i + if c == 'b' { 2 } else { 1 };
            let mut hashes = 0;
            while chars.get(j) == Some(&'#') {
                hashes += 1;
                j += 1;
            }
            if chars.get(j) == Some(&'"') {
                for &ch in &chars[i..=j] {
                    out.push(ch);
                }
                j += 1;
                while j < n {
                    if chars[j] == '"' && (0..hashes).all(|h| chars.get(j + 1 + h) == Some(&'#')) {
                        out.push('"');
                        for _ in 0..hashes {
                            out.push('#');
                        }
                        j += 1 + hashes;
                        break;
                    }
                    string_char(&mut out, chars[j]);
                    j += 1;
                }
                i = j;
                continue;
            }
        }
        // String (also b"..." and c"...", whose prefix was copied already).
        if c == '"' {
            out.push('"');
            i += 1;
            while i < n {
                let ch = chars[i];
                if ch == '\\' {
                    string_char(&mut out, ch);
                    i += 1;
                    if i < n {
                        string_char(&mut out, chars[i]);
                        i += 1;
                    }
                } else if ch == '"' {
                    out.push('"');
                    i += 1;
                    break;
                } else {
                    string_char(&mut out, ch);
                    i += 1;
                }
            }
            continue;
        }
        // Character literal or lifetime.
        if c == '\'' {
            if next == Some('\\') {
                out.push('\'');
                i += 1;
                // The backslash and the escaped character, then up to the closing quote
                // (for `\u{..}` and `\x..`).
                for _ in 0..2 {
                    if i < n {
                        string_char(&mut out, chars[i]);
                        i += 1;
                    }
                }
                while i < n && chars[i] != '\'' {
                    string_char(&mut out, chars[i]);
                    i += 1;
                }
                if i < n {
                    out.push('\'');
                    i += 1;
                }
                continue;
            }
            if chars.get(i + 2) == Some(&'\'') && next != Some('\'') {
                out.push('\'');
                string_char(&mut out, chars[i + 1]);
                out.push('\'');
                i += 3;
                continue;
            }
            out.push('\'');
            i += 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Code with comments and literal contents blanked out.
fn code_only(src: &str) -> String {
    lex(src, false)
}

/// Byte offsets of `word` in `code`, where it is not part of a longer identifier.
fn find_word(code: &str, word: &str) -> Vec<usize> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(position) = code.get(from..).and_then(|rest| rest.find(word)) {
        let start = from + position;
        let end = start + word.len();
        let before_ok = code
            .get(..start)
            .and_then(|s| s.chars().last())
            .map_or(true, |c| !is_ident(c));
        let after_ok = code
            .get(end..)
            .and_then(|s| s.chars().next())
            .map_or(true, |c| !is_ident(c));
        if before_ok && after_ok {
            found.push(start);
        }
        from = end;
    }
    found
}

fn has_word(code: &str, word: &str) -> bool {
    !find_word(code, word).is_empty()
}

/// 0-based line number of a byte offset.
fn line_at(text: &str, offset: usize) -> usize {
    text.as_bytes()
        .iter()
        .take(offset)
        .filter(|byte| **byte == b'\n')
        .count()
}

fn without_whitespace(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// The offset of the bracket that closes the one at `open`, in code without comments and
/// literals.
fn matching_bracket(code: &str, open: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    let (opening, closing) = match bytes.get(open)? {
        b'[' => (b'[', b']'),
        b'{' => (b'{', b'}'),
        b'(' => (b'(', b')'),
        _ => return None,
    };
    let mut depth = 0_usize;
    for (offset, byte) in bytes.iter().enumerate().skip(open) {
        if *byte == opening {
            depth += 1;
        } else if *byte == closing {
            depth -= 1;
            if depth == 0 {
                return Some(offset);
            }
        }
    }
    None
}

#[derive(Debug, Clone)]
struct Attribute {
    /// Offset of the `#`.
    start: usize,
    /// Offset just after the closing `]`.
    end: usize,
    /// `#![...]` rather than `#[...]`.
    inner: bool,
    first_line: usize,
    last_line: usize,
}

impl Attribute {
    fn text<'a>(&self, text: &'a str) -> &'a str {
        text.get(self.start..self.end).unwrap_or("")
    }

    /// The attribute without whitespace, from `code` (so without comments).
    fn normalized(&self, code: &str) -> String {
        without_whitespace(self.text(code))
    }
}

/// All attributes in code without comments and literals.
fn attributes(code: &str) -> Vec<Attribute> {
    let bytes = code.as_bytes();
    let mut found = Vec::new();
    for (start, byte) in bytes.iter().enumerate() {
        if *byte != b'#' {
            continue;
        }
        let inner = bytes.get(start + 1) == Some(&b'!');
        let open = start + if inner { 2 } else { 1 };
        if bytes.get(open) != Some(&b'[') {
            continue;
        }
        if let Some(close) = matching_bracket(code, open) {
            found.push(Attribute {
                start,
                end: close + 1,
                inner,
                first_line: line_at(code, start),
                last_line: line_at(code, close),
            });
        }
    }
    found
}

/// An attribute that allows (or, with `cfg_attr`, may allow) a lint.
fn is_allow(attribute: &Attribute, code: &str) -> bool {
    has_word(attribute.text(code), "allow")
}

/// The byte ranges of `#[cfg(test)] mod name { ... }` in code without comments.
fn test_module_ranges(code: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    for attribute in attributes(code) {
        if attribute.normalized(code) != "#[cfg(test)]" {
            continue;
        }
        // Skip further attributes, then expect `mod name {`.
        let mut position = attribute.end;
        loop {
            let rest = code.get(position..).unwrap_or("");
            let trimmed = rest.trim_start();
            position += rest.len() - trimmed.len();
            if trimmed.starts_with("#[") {
                let open = position + 1;
                match matching_bracket(code, open) {
                    Some(close) => position = close + 1,
                    None => break,
                }
            } else {
                break;
            }
        }
        let rest = code.get(position..).unwrap_or("");
        let rest_trimmed = rest.trim_start();
        let rest_trimmed = rest_trimmed
            .strip_prefix("pub ")
            .unwrap_or(rest_trimmed)
            .trim_start();
        if let Some(after_mod) = rest_trimmed.strip_prefix("mod ") {
            if let Some(brace) = after_mod.find(['{', ';']) {
                if after_mod.as_bytes().get(brace) == Some(&b'{') {
                    let open = code.len() - after_mod.len() + brace;
                    if let Some(close) = matching_bracket(code, open) {
                        ranges.push((open, close));
                    }
                }
            }
        }
    }
    ranges
}

// ---------------------------------------------------------------------------------------
// Rule 4: every `allow` has a comment directly above it

fn is_plain_comment(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with("//")
        && !line.starts_with("///")
        && !line.starts_with("//!")
        && !line.trim_start_matches('/').trim().is_empty()
}

fn rule_4_allow_comments(files: &[SourceFile]) -> Vec<String> {
    let mut violations = Vec::new();
    for file in files.iter().filter(|f| f.path.ends_with(".rs")) {
        let code = code_only(&file.text);
        let attrs = attributes(&code);
        let raw_lines: Vec<&str> = file.text.lines().collect();
        for attribute in attrs.iter().filter(|a| is_allow(a, &code)) {
            // Walk up over the attributes the allow is grouped with.
            let mut line = attribute.first_line;
            loop {
                if line == 0 {
                    break;
                }
                let above = line - 1;
                match attrs
                    .iter()
                    .find(|other| other.first_line <= above && above <= other.last_line)
                {
                    Some(other) => line = other.first_line,
                    None => break,
                }
            }
            let commented = line
                .checked_sub(1)
                .and_then(|above| raw_lines.get(above))
                .is_some_and(|text| is_plain_comment(text));
            if !commented {
                violations.push(format!(
                    "{}:{}: an `allow` attribute has no `//` comment directly above it",
                    file.path,
                    attribute.first_line + 1
                ));
            }
        }
    }
    violations
}

// ---------------------------------------------------------------------------------------
// Rule 5: unsafe only in src/sys/

fn rule_5_unsafe_placement(files: &[SourceFile]) -> Vec<String> {
    let mut violations = Vec::new();
    for file in files.iter().filter(|f| f.path.starts_with("src/")) {
        let code = code_only(&file.text);
        let in_sys = file.path.starts_with("src/sys/");
        if !in_sys {
            for offset in find_word(&code, "unsafe") {
                violations.push(format!(
                    "{}:{}: `unsafe` outside src/sys/",
                    file.path,
                    line_at(&code, offset) + 1
                ));
            }
        }
        let allows_unsafe_code = attributes(&code)
            .into_iter()
            .filter(|a| is_allow(a, &code) && has_word(a.text(&code), "unsafe_code"))
            .collect::<Vec<_>>();
        if file.path == "src/sys/mod.rs" {
            if !allows_unsafe_code.iter().any(|a| a.inner) {
                violations.push(format!("{}: has no `#![allow(unsafe_code)]`", file.path));
            }
        } else {
            for attribute in allows_unsafe_code {
                violations.push(format!(
                    "{}:{}: `allow(unsafe_code)` outside src/sys/mod.rs",
                    file.path,
                    attribute.first_line + 1
                ));
            }
        }
    }
    violations
}

// ---------------------------------------------------------------------------------------
// Rule 6: allow(clippy::panic) only on __private::new_static

fn rule_6_allow_panic(files: &[SourceFile]) -> Vec<String> {
    let mut violations = Vec::new();
    for file in files.iter().filter(|f| f.path.starts_with("src/")) {
        if file.path.ends_with("/tests.rs") || file.path == "src/tests.rs" {
            continue;
        }
        let code = code_only(&file.text);
        let test_ranges = test_module_ranges(&code);
        for attribute in attributes(&code) {
            if !is_allow(&attribute, &code) {
                continue;
            }
            let normalized = attribute.normalized(&code);
            let names_panic = normalized
                .match_indices("clippy::panic")
                .any(|(at, found)| {
                    !normalized
                        .get(at + found.len()..)
                        .and_then(|rest| rest.chars().next())
                        .is_some_and(is_ident)
                });
            if !names_panic {
                continue;
            }
            if test_ranges
                .iter()
                .any(|(open, close)| *open < attribute.start && attribute.start < *close)
            {
                continue;
            }
            // The item after the attribute (and the attributes grouped with it).
            let mut position = attribute.end;
            loop {
                let rest = code.get(position..).unwrap_or("");
                let trimmed = rest.trim_start();
                position += rest.len() - trimmed.len();
                if trimmed.starts_with("#[") {
                    match matching_bracket(&code, position + 1) {
                        Some(close) => position = close + 1,
                        None => break,
                    }
                } else {
                    break;
                }
            }
            let header: String = code
                .get(position..)
                .unwrap_or("")
                .chars()
                .take_while(|c| *c != '(' && *c != '{' && *c != ';')
                .collect();
            let on_new_static = has_word(&header, "fn") && has_word(&header, "new_static");
            let in_private_module = has_word(code.get(..position).unwrap_or(""), "__private");
            if !(on_new_static && in_private_module) {
                violations.push(format!(
                    "{}:{}: `allow(clippy::panic)` outside test modules is allowed only on `__private::new_static`",
                    file.path,
                    attribute.first_line + 1
                ));
            }
        }
    }
    violations
}

// ---------------------------------------------------------------------------------------
// Rule 7: #[ignore] has exactly one allowed form

const ALLOWED_IGNORE: &str = r#"#[ignore = "needs the test container; run just test"]"#;

fn rule_7_ignore(files: &[SourceFile]) -> Vec<String> {
    let mut violations = Vec::new();
    for file in files.iter().filter(|f| {
        f.path.ends_with(".rs") && (f.path.starts_with("src/") || f.path.starts_with("tests/"))
    }) {
        let code = code_only(&file.text);
        for attribute in attributes(&code) {
            if !has_word(attribute.text(&code), "ignore") {
                continue;
            }
            if attribute.text(&file.text) != ALLOWED_IGNORE {
                violations.push(format!(
                    "{}:{}: an `ignore` attribute that is not exactly `{ALLOWED_IGNORE}`",
                    file.path,
                    attribute.first_line + 1
                ));
            }
        }
    }
    violations
}

/// An `ignore` in the info string of a doc-test code fence skips the test like `#[ignore]`
/// does, so it is held to the same rule: there is no allowed form.
fn rule_7_doc_test_ignore(files: &[SourceFile]) -> Vec<String> {
    let mut violations = Vec::new();
    for file in files.iter().filter(|f| {
        f.path.ends_with(".rs")
            && (f.path.starts_with("src/")
                || f.path.starts_with("tests/")
                || f.path.starts_with("examples/"))
    }) {
        for (index, line) in file.text.lines().enumerate() {
            let trimmed = line.trim_start();
            let Some(doc) = trimmed
                .strip_prefix("///")
                .or_else(|| trimmed.strip_prefix("//!"))
            else {
                continue;
            };
            let doc = doc.trim_start();
            let Some(info) = doc.strip_prefix("```").or_else(|| doc.strip_prefix("~~~")) else {
                continue;
            };
            let ignored = info
                .split(|c: char| c == ',' || c.is_whitespace())
                .any(|token| token.starts_with("ignore"));
            if ignored {
                violations.push(format!(
                    "{}:{}: a doc test marked `ignore` is a skipped test",
                    file.path,
                    index + 1
                ));
            }
        }
    }
    violations
}

// ---------------------------------------------------------------------------------------
// Rule 1 (continued): nothing is excluded from rustfmt

/// `#[rustfmt::skip]` and `cfg_attr(rustfmt, ...)` would leave code unformatted without
/// `cargo fmt --check` noticing, so no attribute may mention rustfmt.
fn rule_1_rustfmt_skip(files: &[SourceFile]) -> Vec<String> {
    let mut violations = Vec::new();
    for file in files.iter().filter(|f| f.path.ends_with(".rs")) {
        let code = code_only(&file.text);
        for attribute in attributes(&code) {
            if has_word(attribute.text(&code), "rustfmt") {
                violations.push(format!(
                    "{}:{}: an attribute that mentions rustfmt: code is formatted with nothing skipped",
                    file.path,
                    attribute.first_line + 1
                ));
            }
        }
    }
    violations
}

// ---------------------------------------------------------------------------------------
// Rule 8: the lint configuration is exactly the one in CONTRIBUTING.md section 3

fn strip_toml_comment(line: &str) -> &str {
    let mut in_string = false;
    for (offset, c) in line.char_indices() {
        match c {
            '"' => in_string = !in_string,
            '#' if !in_string => return line.get(..offset).unwrap_or(line),
            _ => {}
        }
    }
    line
}

fn is_lint_section(section: &str) -> bool {
    section == "lints"
        || section.starts_with("lints.")
        || section == "workspace.lints"
        || section.starts_with("workspace.lints.")
}

/// The `[lints]` tables of a Cargo.toml (by section name, then key), and the lines that
/// configure lints in some other way.
fn lint_tables(cargo_toml: &str) -> (BTreeMap<String, BTreeMap<String, String>>, Vec<String>) {
    let mut tables: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut stray = Vec::new();
    let mut section = String::new();
    for line in cargo_toml.lines() {
        let line = strip_toml_comment(line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            section = line
                .trim_matches(|c| c == '[' || c == ']')
                .split_whitespace()
                .collect();
            if is_lint_section(&section) {
                tables.entry(section.clone()).or_default();
            }
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let key = key.trim();
            if is_lint_section(&section) {
                tables
                    .entry(section.clone())
                    .or_default()
                    .insert(key.to_owned(), without_whitespace(value));
            } else if key == "lints" || key.starts_with("lints.") {
                stray.push(line.to_owned());
            }
        }
    }
    (tables, stray)
}

fn expected_lint_tables() -> BTreeMap<String, BTreeMap<String, String>> {
    let table = |entries: &[&str]| -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|name| ((*name).to_owned(), "\"deny\"".to_owned()))
            .collect()
    };
    let mut expected = BTreeMap::new();
    expected.insert(
        "lints.rust".to_owned(),
        table(&["unsafe_code", "unsafe_op_in_unsafe_fn"]),
    );
    expected.insert(
        "lints.clippy".to_owned(),
        table(&[
            "undocumented_unsafe_blocks",
            "unwrap_used",
            "expect_used",
            "panic",
            "indexing_slicing",
            "unreachable",
            "todo",
            "unimplemented",
        ]),
    );
    expected
}

const CLIPPY_TOML_ENTRIES: [&str; 4] = [
    "allow-unwrap-in-tests=true",
    "allow-expect-in-tests=true",
    "allow-panic-in-tests=true",
    "allow-indexing-slicing-in-tests=true",
];

/// `cargo_toml`, `lib_rs` and `clippy_toml` are the contents of those files, if they
/// exist; `paths` are all files of the repository.
fn rule_8_lint_configuration(
    cargo_toml: Option<&str>,
    lib_rs: Option<&str>,
    clippy_toml: Option<&str>,
    paths: &[String],
) -> Vec<String> {
    let mut violations = Vec::new();
    match cargo_toml {
        None => violations.push("Cargo.toml is missing".to_owned()),
        Some(text) => {
            let (tables, stray) = lint_tables(text);
            if tables != expected_lint_tables() {
                violations.push(format!(
                    "Cargo.toml: the lint tables are not exactly the ones in CONTRIBUTING.md section 3 (found {tables:?})"
                ));
            }
            for line in stray {
                violations.push(format!(
                    "Cargo.toml: lints configured outside [lints]: {line}"
                ));
            }
        }
    }
    match lib_rs {
        None => violations.push("src/lib.rs is missing".to_owned()),
        Some(text) => {
            let code = code_only(text);
            let found: BTreeSet<String> = attributes(&code)
                .into_iter()
                .filter(|a| a.inner)
                .map(|a| a.normalized(&code))
                .collect();
            for required in [
                "#![deny(clippy::arithmetic_side_effects)]",
                "#![doc(test(attr(deny(warnings))))]",
            ] {
                if !found.contains(required) {
                    violations.push(format!("src/lib.rs: lacks {required}"));
                }
            }
        }
    }
    match clippy_toml {
        None => violations.push("clippy.toml is missing".to_owned()),
        Some(text) => {
            let entries: BTreeSet<String> = text
                .lines()
                .map(|line| without_whitespace(strip_toml_comment(line)))
                .filter(|line| !line.is_empty())
                .collect();
            let expected: BTreeSet<String> = CLIPPY_TOML_ENTRIES
                .iter()
                .map(|e| (*e).to_owned())
                .collect();
            if entries != expected {
                violations.push(format!(
                    "clippy.toml: must hold exactly the four test exemptions, found {entries:?}"
                ));
            }
        }
    }
    for path in paths {
        let name = path.rsplit('/').next().unwrap_or(path);
        let forbidden = matches!(name, ".clippy.toml" | "rustfmt.toml" | ".rustfmt.toml")
            || (name == "clippy.toml" && path != "clippy.toml")
            || path.starts_with(".cargo/")
            || path.contains("/.cargo/");
        if forbidden {
            violations.push(format!("{path}: this file must not exist"));
        }
    }
    violations
}

// ---------------------------------------------------------------------------------------
// Rule 9: the workflow rules of PLAN.md section 3.6

#[derive(Debug, Clone)]
struct YamlLine {
    number: usize,
    indent: usize,
    text: String,
}

fn strip_yaml_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut previous = ' ';
    for (offset, c) in line.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => {
                if c == '"' || c == '\'' {
                    quote = Some(c);
                } else if c == '#' && previous.is_whitespace() {
                    return line.get(..offset).unwrap_or(line);
                }
            }
        }
        previous = c;
    }
    line
}

fn yaml_lines(text: &str) -> Vec<YamlLine> {
    text.lines()
        .enumerate()
        .filter_map(|(index, raw)| {
            let stripped = strip_yaml_comment(raw).trim_end();
            let content = stripped.trim_start();
            if content.is_empty() {
                return None;
            }
            Some(YamlLine {
                number: index + 1,
                indent: stripped.len() - content.len(),
                text: content.to_owned(),
            })
        })
        .collect()
}

/// The lines after `lines[index]` that are indented deeper than it.
fn yaml_block(lines: &[YamlLine], index: usize) -> &[YamlLine] {
    let indent = lines.get(index).map_or(0, |l| l.indent);
    let rest = lines.get(index + 1..).unwrap_or(&[]);
    let length = rest.iter().take_while(|l| l.indent > indent).count();
    rest.get(..length).unwrap_or(&[])
}

fn unquote(value: &str) -> &str {
    value.trim().trim_matches(|c| c == '"' || c == '\'')
}

/// The names in a `needs:` value: `[a, b]` or following `- a` lines.
fn yaml_needs(lines: &[YamlLine], index: usize) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let line = &lines[index];
    let value = line.text.trim_start_matches("needs:").trim();
    if let Some(list) = value.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
        for name in list.split(',') {
            names.insert(unquote(name).to_owned());
        }
    } else if !value.is_empty() {
        names.insert(unquote(value).to_owned());
    } else {
        for item in yaml_block(lines, index) {
            if let Some(name) = item.text.strip_prefix("- ") {
                names.insert(unquote(name).to_owned());
            }
        }
    }
    names
}

const ALLOWED_ACTIONS: [&str; 3] = [
    "actions/checkout",
    "actions/cache",
    "taiki-e/install-action",
];

fn rule_9_workflow(name: &str, text: &str, is_ci: bool) -> Vec<String> {
    let mut violations = Vec::new();
    let mut fail =
        |line: usize, message: &str| violations.push(format!("{name}:{line}: {message}"));
    let lines = yaml_lines(text);

    // permissions: contents: read, at the top level.
    match lines
        .iter()
        .position(|l| l.indent == 0 && l.text == "permissions:")
    {
        None => fail(1, "no top-level `permissions:`"),
        Some(index) => {
            let children: Vec<&str> = yaml_block(&lines, index)
                .iter()
                .map(|l| l.text.as_str())
                .collect();
            if children != ["contents: read"] {
                fail(
                    lines[index].number,
                    "`permissions:` must be exactly `contents: read`",
                );
            }
        }
    }

    // Every job has timeout-minutes.
    let mut job_names = Vec::new();
    match lines
        .iter()
        .position(|l| l.indent == 0 && l.text == "jobs:")
    {
        None => fail(1, "no `jobs:`"),
        Some(jobs_index) => {
            let jobs = yaml_block(&lines, jobs_index);
            let job_indent = jobs.first().map_or(2, |l| l.indent);
            for (offset, job) in jobs.iter().enumerate() {
                if job.indent != job_indent || !job.text.ends_with(':') {
                    continue;
                }
                job_names.push(job.text.trim_end_matches(':').to_owned());
                let body = yaml_block(jobs, offset);
                let has_timeout = body.iter().any(|l| {
                    l.indent == job_indent + 2
                        && l.text.strip_prefix("timeout-minutes:").is_some_and(|v| {
                            !v.trim().is_empty() && v.trim().chars().all(|c| c.is_ascii_digit())
                        })
                });
                if !has_timeout {
                    fail(
                        job.number,
                        &format!("job `{}` has no `timeout-minutes`", job.text),
                    );
                }
            }
        }
    }

    for (index, line) in lines.iter().enumerate() {
        let item = line.text.strip_prefix("- ").unwrap_or(&line.text);
        let item_indent = line.indent + (line.text.len() - item.len());
        if let Some(value) = item.strip_prefix("uses:") {
            let value = unquote(value);
            let (action, version) = value.split_once('@').unwrap_or((value, ""));
            let pinned = version.len() == 40 && version.chars().all(|c| c.is_ascii_hexdigit());
            let allowed = ALLOWED_ACTIONS
                .iter()
                .any(|a| action == *a || action.starts_with(&format!("{a}/")));
            if !pinned {
                fail(
                    line.number,
                    &format!("`uses: {value}` is not pinned to a 40-character commit SHA"),
                );
            }
            if !allowed {
                fail(
                    line.number,
                    &format!(
                        "`uses: {action}` is not checkout, the just installer or actions/cache"
                    ),
                );
            }
        }
        if let Some(value) = item.strip_prefix("run:") {
            let value = value.trim();
            if matches!(value, "|" | "|-" | ">" | ">-") {
                for body in lines
                    .get(index + 1..)
                    .unwrap_or(&[])
                    .iter()
                    .take_while(|l| l.indent > item_indent)
                {
                    if !body.text.starts_with("just ") {
                        fail(body.number, "a `run:` line does not start with `just `");
                    }
                }
            } else if !unquote(value).starts_with("just ") {
                fail(line.number, "a `run:` step does not start with `just `");
            }
        }
        if line.text.contains("continue-on-error") {
            fail(line.number, "`continue-on-error` is not allowed");
        }
        if line.text.contains("|| true") {
            fail(line.number, "`|| true` is not allowed");
        }
    }

    if is_ci {
        match lines.iter().position(|l| l.indent == 0 && l.text == "on:") {
            None => fail(1, "ci.yml has no `on:`"),
            Some(index) => {
                let triggers = yaml_block(&lines, index);
                for trigger in ["pull_request", "push", "merge_group", "workflow_dispatch"] {
                    let position = triggers.iter().position(|l| {
                        l.text == format!("{trigger}:")
                            || l.text.starts_with(&format!("{trigger}:"))
                    });
                    let Some(position) = position else {
                        fail(
                            lines[index].number,
                            &format!("ci.yml lacks the `{trigger}` trigger"),
                        );
                        continue;
                    };
                    if trigger == "pull_request" || trigger == "push" {
                        let body = yaml_block(triggers, position);
                        let on_main = body.iter().enumerate().any(|(i, l)| {
                            let compact = without_whitespace(&l.text);
                            compact == "branches:[main]"
                                || (compact == "branches:"
                                    && yaml_block(body, i).iter().any(|b| b.text == "- main"))
                        });
                        if !on_main {
                            fail(
                                triggers[position].number,
                                &format!("`{trigger}` must be limited to `branches: [main]`"),
                            );
                        }
                    }
                }
            }
        }
        match job_names.iter().position(|n| n == "ci-ok") {
            None => fail(1, "ci.yml has no `ci-ok` job"),
            Some(_) => {
                let jobs_index = lines
                    .iter()
                    .position(|l| l.indent == 0 && l.text == "jobs:")
                    .unwrap_or(0);
                let jobs = yaml_block(&lines, jobs_index);
                let ok_index = jobs.iter().position(|l| l.text == "ci-ok:").unwrap_or(0);
                let body = yaml_block(jobs, ok_index);
                let needs_index = body.iter().position(|l| l.text.starts_with("needs:"));
                match needs_index {
                    None => fail(jobs[ok_index].number, "`ci-ok` has no `needs:`"),
                    Some(i) => {
                        let needs = yaml_needs(body, i);
                        for other in job_names.iter().filter(|n| *n != "ci-ok") {
                            if !needs.contains(other) {
                                fail(body[i].number, &format!("`ci-ok` does not need `{other}`"));
                            }
                        }
                    }
                }
                if !body.iter().any(|l| l.text == "if: always()") {
                    fail(
                        jobs[ok_index].number,
                        "`ci-ok` must run with `if: always()`",
                    );
                }
            }
        }
    }
    violations
}

/// The jobs of `ci.yml` (PLAN.md 3.6) and the recipe each one runs. A job that a later phase
/// adds goes in here in the same change. Removing a job, or making it run something else,
/// needs the project owner's permission (CONTRIBUTING.md section 6); with `ci-ok` needing
/// "every other job", a deleted job would otherwise go unnoticed.
const CI_JOBS: [(&str, &str); 8] = [
    ("standards", "just check 255"),
    ("msrv", "just msrv"),
    ("test", "just test "),
    ("asan", "just asan"),
    ("valgrind", "just valgrind"),
    ("verify", "just verify"),
    ("workflows", "just ci-lint"),
    ("ci-ok", "just ci-ok "),
];

/// The jobs of `nightly.yml`: the newest dependencies, and the full corruption fuzz run
/// (PLAN.md 3.6, 20 000 cases) on every image.
const NIGHTLY_JOBS: [(&str, &str); 2] = [
    ("latest-deps", "just test-latest-deps"),
    ("fuzz-long", "just fuzz 20000 "),
];

/// The images the `test` job runs on.
const TEST_IMAGES: [&str; 3] = ["245", "255", "latest"];

/// Every job in `required` exists and has a step that runs its recipe. The `test` job (and
/// the nightly `fuzz-long`) also runs every image and does not stop at the first failing
/// one, and `ci.yml` cancels older runs of a pull request only (`is_ci`).
fn rule_9_required_jobs(
    name: &str,
    text: &str,
    required: &[(&str, &str)],
    is_ci: bool,
) -> Vec<String> {
    let mut violations = Vec::new();
    let lines = yaml_lines(text);
    let Some(jobs_index) = lines
        .iter()
        .position(|l| l.indent == 0 && l.text == "jobs:")
    else {
        return vec![format!("{name}: no `jobs:`")];
    };
    let jobs = yaml_block(&lines, jobs_index);
    let job_indent = jobs.first().map_or(2, |l| l.indent);
    for (job, recipe) in required {
        let header = format!("{job}:");
        let Some(offset) = jobs
            .iter()
            .position(|l| l.indent == job_indent && l.text == header)
        else {
            violations.push(format!("{name}: the job `{job}` is missing"));
            continue;
        };
        let body = yaml_block(jobs, offset);
        let runs_recipe = body.iter().any(|l| {
            let item = l.text.strip_prefix("- ").unwrap_or(&l.text);
            item.strip_prefix("run:")
                .is_some_and(|value| unquote(value).starts_with(recipe))
                // The lines of a `run: |` block.
                || item.starts_with(recipe)
        });
        if !runs_recipe {
            violations.push(format!(
                "{name}: the job `{job}` does not run `{}`",
                recipe.trim_end()
            ));
        }
        // The jobs that run on every image: `test` in ci.yml, `fuzz-long` in nightly.yml.
        if (*job == "test" && is_ci) || (*job == "fuzz-long" && !is_ci) {
            let compact = without_whitespace(
                &body
                    .iter()
                    .map(|l| l.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            for image in TEST_IMAGES {
                if !compact.contains(image) {
                    violations.push(format!(
                        "{name}: the job `{job}` does not run on image {image}"
                    ));
                }
            }
            if !compact.contains("fail-fast:false") {
                violations.push(format!(
                    "{name}: the job `{job}` must set `fail-fast: false`, so one image does not hide the others"
                ));
            }
        }
    }
    if is_ci {
        let cancels_only_prs = lines
            .iter()
            .any(|l| l.text.starts_with("cancel-in-progress:") && l.text.contains("pull_request"));
        if !cancels_only_prs {
            violations.push(format!(
                "{name}: `concurrency` must set `cancel-in-progress` for pull requests only (runs on main are never cancelled)"
            ));
        }
    }
    violations
}

fn rule_9_workflows(files: &[SourceFile]) -> Vec<String> {
    let mut violations = Vec::new();
    for required in [".github/workflows/ci.yml", ".github/workflows/nightly.yml"] {
        if !files.iter().any(|f| f.path == required) {
            violations.push(format!("{required} is missing"));
        }
    }
    for file in files.iter().filter(|f| {
        f.path.starts_with(".github/workflows/")
            && (f.path.ends_with(".yml") || f.path.ends_with(".yaml"))
    }) {
        let is_ci = file.path == ".github/workflows/ci.yml";
        violations.extend(rule_9_workflow(&file.path, &file.text, is_ci));
        if is_ci {
            violations.extend(rule_9_required_jobs(&file.path, &file.text, &CI_JOBS, true));
        } else if file.path == ".github/workflows/nightly.yml" {
            violations.extend(rule_9_required_jobs(
                &file.path,
                &file.text,
                &NIGHTLY_JOBS,
                false,
            ));
        }
    }
    violations
}

// ---------------------------------------------------------------------------------------
// Rule 10: no shell scripts

fn rule_10_no_shell_scripts(paths: &[String]) -> Vec<String> {
    paths
        .iter()
        .filter(|path| path.ends_with(".sh"))
        .map(|path| format!("{path}: shell scripts are not allowed; use a `just` recipe"))
        .collect()
}

// ---------------------------------------------------------------------------------------
// Rule 11: the known-crash list and the Valgrind suppressions match the approved ones

/// The approved entries of the list of known libsystemd crashes in `tests/corrupt.rs`
/// (`KNOWN_LIBSYSTEMD_CRASHES`), without whitespace. Adding an entry means changing both
/// the list and this constant, in a pull request the project owner approves. The one entry:
/// the SIGSEGV of systemd 245 with `data_hash_table_size` at `u64::MAX` (for-owner-review.md,
/// note 72), approved by the owner in chat.
const APPROVED_KNOWN_CRASHES: &str = r#"KnownCrash{case:"headerdata_hash_table_size=u64::MAX",systemd:245,signal:11,why:"systemd245readsawildaddressinsd_journal_nextwhenamatchissetandtheheaderfielddata_hash_table_sizehasitstopbitset;255andlaterdonotcrash(DESIGN.md6.20)",}"#;

/// The approved Valgrind suppressions (the non-comment lines of every `*.supp` file,
/// without whitespace). Changing this needs the project owner's approval.
const APPROVED_SUPPRESSIONS: &str = "";

fn known_crash_list(corrupt_rs: &str) -> Option<String> {
    let code = lex(corrupt_rs, true);
    let declaration = code.find("const KNOWN_LIBSYSTEMD_CRASHES")?;
    let equals = declaration + code.get(declaration..)?.find('=')?;
    let open = equals + code.get(equals..)?.find('[')?;
    let close = matching_bracket(&code, open)?;
    Some(without_whitespace(code.get(open + 1..close)?))
}

fn rule_11_approved_lists(
    corrupt_rs: Option<&str>,
    suppression_files: &[SourceFile],
) -> Vec<String> {
    let mut violations = Vec::new();
    if let Some(text) = corrupt_rs {
        match known_crash_list(text) {
            None => violations.push(
                "tests/corrupt.rs has no `const KNOWN_LIBSYSTEMD_CRASHES: ... = &[...]` list".to_owned(),
            ),
            Some(list) if list != APPROVED_KNOWN_CRASHES => violations.push(format!(
                "tests/corrupt.rs: KNOWN_LIBSYSTEMD_CRASHES differs from the approved list in tests/standards.rs (found `{list}`)"
            )),
            Some(_) => {}
        }
    }
    let mut suppressions = String::new();
    for file in suppression_files {
        for line in file.text.lines() {
            let line = line.trim();
            if !line.is_empty() && !line.starts_with('#') {
                suppressions.push_str(&without_whitespace(line));
            }
        }
    }
    if suppressions != APPROVED_SUPPRESSIONS {
        violations.push(
            "a Valgrind suppression file has entries that tests/standards.rs does not approve"
                .to_owned(),
        );
    }
    violations
}

// ---------------------------------------------------------------------------------------
// Rule 12: ASYNC_JOURNAL_CHILD is read only inside the child_only! macro

const CHILD_VARIABLE: &str = "ASYNC_JOURNAL_CHILD";

fn rule_12_child_variable(files: &[SourceFile]) -> Vec<String> {
    let mut violations = Vec::new();
    for file in files.iter().filter(|f| {
        f.path.ends_with(".rs")
            && (f.path.starts_with("src/") || f.path.starts_with("tests/"))
            // This file names the variable in the samples of this rule.
            && f.path != "tests/standards.rs"
    }) {
        let code = lex(&file.text, true);
        let mut macro_ranges = Vec::new();
        if let Some(at) = code.find("macro_rules! child_only") {
            if let Some(open) = code.get(at..).and_then(|rest| rest.find('{')) {
                if let Some(close) = matching_bracket(&code, at + open) {
                    macro_ranges.push((at + open, close));
                }
            }
        }
        for (offset, _) in code.match_indices(CHILD_VARIABLE) {
            let inside_macro = macro_ranges
                .iter()
                .any(|(open, close)| *open < offset && offset < *close);
            // Setting the variable for a child (`.env("ASYNC_JOURNAL_CHILD", ..)`) is not
            // reading it.
            let before = code.get(..offset).unwrap_or("").trim_end();
            let is_setting = before
                .strip_suffix('"')
                .is_some_and(|b| b.trim_end().ends_with(".env("));
            if !inside_macro && !is_setting {
                violations.push(format!(
                    "{}:{}: {CHILD_VARIABLE} is read outside the child_only! macro",
                    file.path,
                    line_at(&code, offset) + 1
                ));
            }
        }
    }
    violations
}

// ---------------------------------------------------------------------------------------
// Rule 14: the recipes and the CI files follow CONTRIBUTING.md sections 2, 3 and 6

/// A recipe of the justfile: its name, and its body as logical lines (a line that ends in
/// `\` is joined with the next), each with its line number. `{{ ... }}` interpolations
/// are replaced by `X`, so that `+{{ toolchain }}` is one word.
#[derive(Debug)]
struct Recipe {
    name: String,
    body: Vec<(usize, String)>,
}

fn justfile_recipes(text: &str) -> Vec<Recipe> {
    let mut recipes: Vec<Recipe> = Vec::new();
    let mut open = false;
    let mut pending: Option<(usize, String)> = None;
    for (index, raw) in text.lines().enumerate() {
        let number = index + 1;
        let indented = raw.starts_with(' ') || raw.starts_with('\t');
        if raw.trim().is_empty() {
            continue;
        }
        if !indented {
            open = false;
            pending = None;
            if raw.starts_with('#') || raw.contains(":=") || raw.starts_with("set ") {
                continue;
            }
            if let Some((head, _)) = raw.split_once(':') {
                let name = head
                    .trim_start_matches('@')
                    .split_whitespace()
                    .next()
                    .unwrap_or("");
                if !name.is_empty() {
                    recipes.push(Recipe {
                        name: name.to_owned(),
                        body: Vec::new(),
                    });
                    open = true;
                }
            }
            continue;
        }
        if !open {
            continue;
        }
        let mut line = raw.trim().to_owned();
        while let (Some(start), Some(end)) = (line.find("{{"), line.find("}}")) {
            if end < start {
                break;
            }
            line.replace_range(start..end + 2, "X");
        }
        let (number, mut text) = match pending.take() {
            Some((first, mut joined)) => {
                joined.push(' ');
                joined.push_str(&line);
                (first, joined)
            }
            None => (number, line),
        };
        if text.ends_with('\\') {
            text.pop();
            pending = Some((number, text));
            continue;
        }
        if let Some(recipe) = recipes.last_mut() {
            recipe.body.push((number, text));
        }
    }
    recipes
}

/// What `cargo` is asked to do on a line: the optional `+toolchain`, the subcommand, and
/// the words after it. `None` if the line runs no cargo command.
fn cargo_command(line: &str) -> Option<(String, Vec<&str>)> {
    if line.trim_start().starts_with('#') {
        return None;
    }
    let words: Vec<&str> = line.split_whitespace().collect();
    let at = words.iter().position(|w| *w == "cargo")?;
    let mut rest = words.get(at + 1..)?.iter().copied();
    let mut subcommand = rest.next()?;
    if subcommand.starts_with('+') {
        subcommand = rest.next()?;
    }
    Some((subcommand.to_owned(), rest.collect()))
}

/// Recipes that resolve dependencies, so their cargo commands do not use `--locked`
/// (PLAN.md 3.3).
const RESOLVING_RECIPES: [&str; 2] = ["_lock", "_test-latest-deps"];

/// Words on a cargo command line that would switch a lint or a warning off or down.
fn is_lint_switch(word: &str) -> bool {
    word.starts_with("--allow")
        || word.starts_with("--warn")
        || word.starts_with("--cap-lints")
        || (word.starts_with("-A") && word.len() > 2)
        || word == "-A"
        || (word.starts_with("-W") && word.len() > 2)
        || word == "-W"
}

/// The mentions of `RUSTFLAGS` and `RUSTDOCFLAGS` in `text`: (line, name, value). The value
/// is `None` where the name is not assigned with `=` (`unset RUSTFLAGS`, `RUSTFLAGS: ...`
/// in YAML). A name with a prefix (`CARGO_BUILD_RUSTFLAGS`) is reported with the whole name.
fn flag_assignments(text: &str) -> Vec<(usize, String, Option<String>)> {
    let mut found = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        for marker in ["RUSTFLAGS", "RUSTDOCFLAGS"] {
            for (at, _) in line.match_indices(marker) {
                let start = line.get(..at).map_or(0, |before| {
                    before.rfind(|c: char| !is_ident(c)).map_or(0, |p| p + 1)
                });
                let name = line.get(start..at + marker.len()).unwrap_or(marker);
                let after = line.get(at + marker.len()..).unwrap_or("");
                let value = after
                    .strip_prefix('=')
                    .map(|value| match value.chars().next() {
                        Some(quote @ ('"' | '\'')) => value
                            .get(1..)
                            .and_then(|v| v.split(quote).next())
                            .unwrap_or("")
                            .to_owned(),
                        _ => value.split_whitespace().next().unwrap_or("").to_owned(),
                    });
                found.push((index + 1, name.to_owned(), value));
            }
        }
    }
    found
}

/// The recipes and the files around them keep to CONTRIBUTING.md:
/// - every cargo command uses `--locked`, except in the recipes that resolve dependencies
///   (section 6);
/// - warnings are errors: a recipe that builds, tests or documents sets `RUSTFLAGS`
///   (and `RUSTDOCFLAGS` for `cargo doc`) to `-D warnings` (section 2);
/// - no lint is turned off or down on a command line, in `RUSTFLAGS` or in an environment
///   of CI or an image (sections 2 and 3);
/// - clippy runs on all targets, with `-D warnings` (section 3).
///
/// `justfile` is the text of the justfile; `other_files` are the workflows and the
/// Dockerfile, which may not set `RUSTFLAGS` at all.
fn rule_14_commands(justfile: &str, other_files: &[SourceFile]) -> Vec<String> {
    let mut violations = Vec::new();
    for recipe in justfile_recipes(justfile) {
        let resolves = RESOLVING_RECIPES.contains(&recipe.name.as_str());
        let mut needs_rustflags = false;
        let mut needs_rustdocflags = false;
        for (number, line) in &recipe.body {
            let Some((subcommand, words)) = cargo_command(line) else {
                continue;
            };
            let at =
                |message: &str| format!("justfile:{number}: recipe `{}`: {message}", recipe.name);
            let exempt = matches!(subcommand.as_str(), "fmt" | "--version" | "-V");
            if subcommand == "generate-lockfile" {
                if !resolves {
                    violations.push(at("`cargo generate-lockfile` changes Cargo.lock; only `_lock` and `_test-latest-deps` may run it"));
                }
            } else if !exempt && !resolves && !words.contains(&"--locked") {
                violations.push(at(&format!("`cargo {subcommand}` has no `--locked`")));
            }
            if matches!(
                subcommand.as_str(),
                "build" | "test" | "check" | "clippy" | "doc" | "run" | "bench"
            ) {
                needs_rustflags = true;
            }
            if subcommand == "doc" {
                needs_rustdocflags = true;
            }
            if subcommand == "clippy" {
                let all_targets = words.contains(&"--all-targets");
                let denies = words.windows(3).any(|w| w == ["--", "-D", "warnings"]);
                if !all_targets || !denies {
                    violations.push(at(
                        "clippy must run as `cargo clippy ... --all-targets -- -D warnings`",
                    ));
                }
            }
            for word in &words {
                if is_lint_switch(word) {
                    violations.push(at(&format!(
                        "`{word}` switches a lint off or down on a command line"
                    )));
                }
            }
        }
        let body: String = recipe
            .body
            .iter()
            .map(|(_, line)| line.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if needs_rustflags && !body.contains("RUSTFLAGS=\"-D warnings") {
            violations.push(format!(
                "justfile: recipe `{}` runs cargo without `RUSTFLAGS=\"-D warnings\"`",
                recipe.name
            ));
        }
        if needs_rustdocflags && !body.contains("RUSTDOCFLAGS=\"-D warnings\"") {
            violations.push(format!(
                "justfile: recipe `{}` documents without `RUSTDOCFLAGS=\"-D warnings\"`",
                recipe.name
            ));
        }
    }
    for (line, name, value) in flag_assignments(justfile) {
        let Some(value) = value else {
            violations.push(format!(
                "justfile:{line}: {name} is mentioned without being set to a value"
            ));
            continue;
        };
        // What is left once the allowed flags are taken out must be nothing.
        let allowed: &[&str] = match name.as_str() {
            "RUSTFLAGS" => &["-D warnings", "-Zsanitizer=address"],
            "RUSTDOCFLAGS" => &["-D warnings"],
            _ => &[],
        };
        let mut rest = value.split_whitespace().collect::<Vec<_>>().join(" ");
        for flag in allowed {
            rest = rest.replace(flag, "");
        }
        if !rest.trim().is_empty() || allowed.is_empty() {
            violations.push(format!(
                "justfile:{line}: {name} is set to `{value}`; only `-D warnings` (and `-Zsanitizer=address` for AddressSanitizer) are allowed"
            ));
        }
    }
    for file in other_files {
        for (line, name, _) in flag_assignments(&file.text) {
            violations.push(format!(
                "{}:{line}: {name} is set outside the justfile; the recipes own the compiler flags",
                file.path
            ));
        }
    }
    violations
}

// ---------------------------------------------------------------------------------------
// Consistency checks: the toolchain pins and the lock file

fn quoted_value(text: &str, key: &str) -> Option<String> {
    let line = text.lines().find(|l| l.trim_start().starts_with(key))?;
    let value = line.split_once('=')?.1.trim();
    Some(value.trim_matches('"').to_owned())
}

fn rule_13_pins(
    toolchain_toml: Option<&str>,
    dockerfile: Option<&str>,
    justfile: Option<&str>,
    cargo_toml: Option<&str>,
    cargo_lock: Option<&str>,
) -> Vec<String> {
    let mut violations = Vec::new();
    let (Some(toolchain_toml), Some(dockerfile), Some(justfile), Some(cargo_toml)) =
        (toolchain_toml, dockerfile, justfile, cargo_toml)
    else {
        return vec![
            "rust-toolchain.toml, docker/Dockerfile, justfile or Cargo.toml is missing".to_owned(),
        ];
    };
    match quoted_value(toolchain_toml, "channel") {
        None => violations.push("rust-toolchain.toml has no `channel`".to_owned()),
        Some(channel) => {
            if !dockerfile.contains(&format!("FROM rust:{channel}-")) {
                violations.push(format!(
                    "docker/Dockerfile does not copy the toolchain from `rust:{channel}-...` (the channel of rust-toolchain.toml)"
                ));
            }
            if !dockerfile.contains(&format!("--toolchain {channel}")) {
                violations.push(format!(
                    "docker/Dockerfile does not add rustfmt and clippy to toolchain {channel}"
                ));
            }
        }
    }
    let nightly = justfile
        .lines()
        .find(|l| l.starts_with("nightly_toolchain :="))
        .and_then(|l| l.split_once(":=").map(|(_, v)| unquote(v).to_owned()));
    match nightly {
        None => violations.push("justfile has no `nightly_toolchain`".to_owned()),
        Some(nightly) => {
            if !dockerfile.contains(&format!("toolchain install {nightly} ")) {
                violations.push(format!(
                    "docker/Dockerfile does not install toolchain {nightly} (the nightly_toolchain of the justfile)"
                ));
            }
        }
    }
    let msrv = justfile
        .lines()
        .find(|l| l.starts_with("msrv_toolchain :="))
        .and_then(|l| l.split_once(":=").map(|(_, v)| unquote(v).to_owned()));
    let rust_version = quoted_value(cargo_toml, "rust-version");
    match (msrv, rust_version) {
        (Some(msrv), Some(rust_version)) => {
            if !msrv.starts_with(&format!("{rust_version}.")) && msrv != rust_version {
                violations.push(format!(
                    "justfile msrv_toolchain {msrv} is not a {rust_version} release (Cargo.toml rust-version)"
                ));
            }
            if !dockerfile.contains(&format!("toolchain install {msrv} ")) {
                violations.push(format!(
                    "docker/Dockerfile does not install toolchain {msrv}"
                ));
            }
        }
        _ => violations
            .push("justfile msrv_toolchain or Cargo.toml rust-version is missing".to_owned()),
    }
    match cargo_lock {
        None => violations.push("Cargo.lock is missing: it is committed (`just lock`)".to_owned()),
        Some(lock) => {
            if !lock.lines().any(|l| l == "version = 3") {
                violations.push(
                    "Cargo.lock is not format version 3, which Cargo 1.74 reads (`just lock`)"
                        .to_owned(),
                );
            }
        }
    }
    violations
}

// ---------------------------------------------------------------------------------------
// The tests that run the rules on the repository

#[test]
fn repo_rule_1_has_no_rustfmt_configuration() {
    let forbidden: Vec<String> = repo_paths()
        .into_iter()
        .filter(|p| matches!(p.rsplit('/').next(), Some("rustfmt.toml" | ".rustfmt.toml")))
        .map(|p| format!("{p}: rustfmt runs on its default settings"))
        .collect();
    assert_clean("rule 1 (formatting)", forbidden);
}

#[test]
fn repo_rule_4_every_allow_has_a_comment() {
    assert_clean(
        "rule 4 (allow comments)",
        rule_4_allow_comments(&repo_files_with_extension("rs")),
    );
}

#[test]
fn repo_rule_5_unsafe_only_in_sys() {
    assert_clean(
        "rule 5 (unsafe)",
        rule_5_unsafe_placement(&repo_files_with_extension("rs")),
    );
}

#[test]
fn repo_rule_6_allow_panic_only_on_new_static() {
    assert_clean(
        "rule 6 (allow clippy::panic)",
        rule_6_allow_panic(&repo_files_with_extension("rs")),
    );
}

#[test]
fn repo_rule_7_ignore_has_the_one_allowed_form() {
    assert_clean(
        "rule 7 (#[ignore])",
        rule_7_ignore(&repo_files_with_extension("rs")),
    );
}

#[test]
fn repo_rule_1_nothing_is_skipped_by_rustfmt() {
    assert_clean(
        "rule 1 (rustfmt::skip)",
        rule_1_rustfmt_skip(&repo_files_with_extension("rs")),
    );
}

#[test]
fn repo_rule_7_no_doc_test_is_ignored() {
    assert_clean(
        "rule 7 (doc tests marked ignore)",
        rule_7_doc_test_ignore(&repo_files_with_extension("rs")),
    );
}

#[test]
fn repo_rule_8_lint_configuration() {
    let paths = repo_paths();
    assert_clean(
        "rule 8 (lint configuration)",
        rule_8_lint_configuration(
            read_repo_file("Cargo.toml").as_deref(),
            read_repo_file("src/lib.rs").as_deref(),
            read_repo_file("clippy.toml").as_deref(),
            &paths,
        ),
    );
}

#[test]
fn repo_rule_9_workflows() {
    let mut files = repo_files_with_extension("yml");
    files.extend(repo_files_with_extension("yaml"));
    assert_clean("rule 9 (workflows)", rule_9_workflows(&files));
}

#[test]
fn repo_rule_10_no_shell_scripts() {
    assert_clean(
        "rule 10 (no shell scripts)",
        rule_10_no_shell_scripts(&repo_paths()),
    );
}

#[test]
fn repo_rule_11_approved_lists() {
    let suppressions = repo_files_with_extension("supp");
    assert_clean(
        "rule 11 (approved lists)",
        rule_11_approved_lists(read_repo_file("tests/corrupt.rs").as_deref(), &suppressions),
    );
}

#[test]
fn repo_rule_12_child_variable() {
    assert_clean(
        "rule 12 (ASYNC_JOURNAL_CHILD)",
        rule_12_child_variable(&repo_files_with_extension("rs")),
    );
}

#[test]
fn repo_rule_14_commands() {
    let mut others = repo_files_with_extension("yml");
    others.extend(repo_files_with_extension("yaml"));
    others.extend(
        repo_paths()
            .into_iter()
            .filter(|p| {
                p.rsplit('/')
                    .next()
                    .is_some_and(|n| n.starts_with("Dockerfile"))
            })
            .filter_map(|path| read_repo_file(&path).map(|text| SourceFile { path, text })),
    );
    let justfile = read_repo_file("justfile").unwrap_or_default();
    assert!(!justfile.is_empty(), "the justfile is missing");
    assert_clean("rule 14 (commands)", rule_14_commands(&justfile, &others));
}

#[test]
fn repo_rule_13_pins_and_lock_file() {
    assert_clean(
        "rule 13 (pins)",
        rule_13_pins(
            read_repo_file("rust-toolchain.toml").as_deref(),
            read_repo_file("docker/Dockerfile").as_deref(),
            read_repo_file("justfile").as_deref(),
            read_repo_file("Cargo.toml").as_deref(),
            read_repo_file("Cargo.lock").as_deref(),
        ),
    );
}

// ---------------------------------------------------------------------------------------
// Tests of the lexer and of every rule, on samples

fn rs(path: &str, text: &str) -> Vec<SourceFile> {
    vec![source(path, text)]
}

#[test]
fn lexer_blanks_comments_and_literals_and_keeps_offsets() {
    let src = "let a = \"unsafe // x\"; // unsafe\n/* unsafe /* nested */ still */ let b = 'x'; let c = '\\'';\nlet r = r#\"unsafe \" # \"#; let l: &'static str = \"é\";\n";
    let code = code_only(src);
    assert_eq!(code.len(), src.len());
    assert_eq!(code.lines().count(), src.lines().count());
    assert!(!has_word(&code, "unsafe"), "{code}");
    assert!(code.contains("let a ="));
    assert!(code.contains("let b ="));
    assert!(code.contains("let l: &'static str"));
    // Lifetimes are not character literals.
    assert!(has_word(
        &code_only("fn f<'a>(x: &'a u8) { unsafe {} }"),
        "unsafe"
    ));
    assert!(has_word(&code_only("let c = 'u'; unsafe {}"), "unsafe"));
}

#[test]
fn lexer_keeps_strings_when_asked() {
    let code = lex("let a = \"keep\"; // gone", true);
    assert!(code.contains("\"keep\""));
    assert!(!code.contains("gone"));
}

#[test]
fn find_word_respects_identifier_boundaries() {
    assert_eq!(
        find_word("unsafe_code unsafe x_unsafe unsafe", "unsafe"),
        vec![12, 28]
    );
}

#[test]
fn rule_4_samples() {
    let bad = [
        "#[allow(dead_code)]\nfn f() {}\n",
        "#![allow(dead_code)]\nfn f() {}\n",
        "/// documented\n#[allow(dead_code)]\nfn f() {}\n",
        "//\n#[allow(dead_code)]\nfn f() {}\n",
        "// why\n\n#[allow(dead_code)]\nfn f() {}\n",
        "#[cfg_attr(test, allow(dead_code))]\nfn f() {}\n",
        "// why\nfn g() {}\n#[allow(\n    dead_code,\n    unused\n)]\nfn f() {}\n",
        "// why\n#[derive(Debug)]\nstruct S;\n#[allow(dead_code)]\nfn f() {}\n",
    ];
    for sample in bad {
        assert!(
            !rule_4_allow_comments(&rs("src/x.rs", sample)).is_empty(),
            "accepted:\n{sample}"
        );
    }
    let good = [
        "// why\n#[allow(dead_code)]\nfn f() {}\n",
        "//! docs\n\n// why\n#![allow(dead_code)]\nfn f() {}\n",
        "// why\n#[cfg(test)]\n#[allow(dead_code)]\nmod t {}\n",
        "// why\n#[cfg_attr(test, allow(dead_code))]\nfn f() {}\n",
        "// why\n#[allow(\n    dead_code,\n    unused\n)]\nfn f() {}\n",
        "fn f() { let s = \"#[allow(dead_code)]\"; }\n// #[allow(x)]\n",
        "// why\n#[allow(a)]\n#[allow(b)]\nfn f() {}\n",
    ];
    for sample in good {
        assert_eq!(
            rule_4_allow_comments(&rs("src/x.rs", sample)),
            Vec::<String>::new(),
            "rejected:\n{sample}"
        );
    }
}

#[test]
fn rule_5_samples() {
    let bad_files = [
        rs("src/lib.rs", "pub fn f() { unsafe { g() } }\n"),
        rs("src/entry.rs", "unsafe impl Send for X {}\n"),
        rs("src/entry.rs", "// why\n#![allow(unsafe_code)]\n"),
        rs(
            "src/sys/other.rs",
            "// why\n#[allow(unsafe_code)]\nfn f() {}\n",
        ),
        rs("src/sys/mod.rs", "mod ffi;\n"),
        rs(
            "src/sys/mod.rs",
            "// why\n#[allow(unsafe_code)]\nmod ffi;\n",
        ),
    ];
    for files in bad_files {
        assert!(
            !rule_5_unsafe_placement(&files).is_empty(),
            "accepted: {files:?}"
        );
    }
    let good = vec![
        source(
            "src/lib.rs",
            "// no unsafe here\nfn f() { let s = \"unsafe\"; }\n#![allow(unsafe_code_x)]\n",
        ),
        source(
            "src/sys/mod.rs",
            "// why\n#![allow(unsafe_code)]\nfn f() { unsafe { g() } }\n",
        ),
        source("src/sys/ffi.rs", "pub unsafe fn f() {}\n"),
        source(
            "tests/fork.rs",
            "// why\n#![allow(unsafe_code)]\nfn f() { unsafe { g() } }\n",
        ),
    ];
    assert_eq!(rule_5_unsafe_placement(&good), Vec::<String>::new());
}

#[test]
fn rule_6_samples() {
    let bad = [
        "// why\n#[allow(clippy::panic)]\nfn f() { panic!() }\n",
        "// why\n#[allow(clippy::panic)]\nfn new_static() {}\n",
        "mod __private {\n    // why\n    #[allow(clippy::panic)]\n    pub const fn other() {}\n}\n",
        "// why\n#[cfg_attr(test, allow(clippy::panic))]\nfn f() {}\n",
        "// why\n#![allow(clippy::panic, clippy::unwrap_used)]\n",
    ];
    for sample in bad {
        assert!(
            !rule_6_allow_panic(&rs("src/field_name.rs", sample)).is_empty(),
            "accepted:\n{sample}"
        );
    }
    let good = [
        "pub mod __private {\n    // why\n    #[allow(clippy::panic)]\n    pub const fn new_static(s: &str) {}\n}\n",
        "pub mod __private {\n    // why\n    #[allow(clippy::panic)]\n    #[doc(hidden)]\n    pub const fn new_static(s: &str) {}\n}\n",
        "#[cfg(test)]\nmod tests {\n    // why\n    #[allow(clippy::panic)]\n    fn f() {}\n}\n",
        "// why\n#[allow(clippy::panic_in_result_fn)]\nfn f() {}\n",
    ];
    for sample in good {
        assert_eq!(
            rule_6_allow_panic(&rs("src/field_name.rs", sample)),
            Vec::<String>::new(),
            "rejected:\n{sample}"
        );
    }
    // Test code outside src/ is not library code.
    assert_eq!(
        rule_6_allow_panic(&rs(
            "tests/x.rs",
            "// why\n#[allow(clippy::panic)]\nfn f() {}\n"
        )),
        Vec::<String>::new()
    );
}

#[test]
fn rule_7_samples() {
    let bad = [
        "#[test]\n#[ignore]\nfn t() {}\n",
        "#[test]\n#[ignore = \"slow\"]\nfn t() {}\n",
        "#[test]\n#[ignore = \"needs the test container\"]\nfn t() {}\n",
        "#[cfg_attr(not(feature = \"x\"), ignore)]\nfn t() {}\n",
        "#[ignore(\n    reason\n)]\nfn t() {}\n",
    ];
    for sample in bad {
        assert!(
            !rule_7_ignore(&rs("tests/x.rs", sample)).is_empty(),
            "accepted:\n{sample}"
        );
        assert!(
            !rule_7_ignore(&rs("src/x.rs", sample)).is_empty(),
            "accepted in src:\n{sample}"
        );
    }
    let good = [
        "#[test]\n#[ignore = \"needs the test container; run just test\"]\nfn t() {}\n",
        "// #[ignore]\nfn t() { let s = \"#[ignore]\"; }\n",
        "#[derive(Debug)]\nstruct Ignored;\n",
    ];
    for sample in good {
        assert_eq!(
            rule_7_ignore(&rs("tests/x.rs", sample)),
            Vec::<String>::new(),
            "rejected:\n{sample}"
        );
    }
}

#[test]
fn rule_7_doc_test_samples() {
    let bad = [
        "/// ```ignore\n/// x\n/// ```\nfn f() {}\n",
        "//! ```ignore\n",
        "    /// ```rust,ignore\n",
        "/// ```ignore-windows\n",
        "/// ``` no_run , ignore\n",
        "/// ~~~ignore\n",
    ];
    for sample in bad {
        assert!(
            !rule_7_doc_test_ignore(&rs("src/x.rs", sample)).is_empty(),
            "accepted:\n{sample}"
        );
        assert!(!rule_7_doc_test_ignore(&rs("tests/x.rs", sample)).is_empty());
    }
    let good = [
        "/// ```\n/// x\n/// ```\n",
        "/// ```no_run\n",
        "/// ```compile_fail\n",
        "/// ```text\n",
        "/// This is ignored, as in ```ignore``` in prose.\n",
        "fn f() { let s = \"/// ```ignore\"; }\n",
        "// ```ignore\n",
    ];
    for sample in good {
        assert_eq!(
            rule_7_doc_test_ignore(&rs("src/x.rs", sample)),
            Vec::<String>::new(),
            "rejected:\n{sample}"
        );
    }
}

#[test]
fn rule_1_rustfmt_skip_samples() {
    let bad = [
        "#[rustfmt::skip]\nfn f() {}\n",
        "#![rustfmt::skip]\n",
        "#[cfg_attr(rustfmt, rustfmt_skip)]\nfn f() {}\n",
        "#[cfg_attr(rustfmt, rustfmt::skip)]\nfn f() {}\n",
        "#[cfg(not(rustfmt))]\nfn f() {}\n",
    ];
    for sample in bad {
        assert!(
            !rule_1_rustfmt_skip(&rs("src/x.rs", sample)).is_empty(),
            "accepted:\n{sample}"
        );
        assert!(!rule_1_rustfmt_skip(&rs("tests/ui/x.rs", sample)).is_empty());
    }
    let good = [
        "// #[rustfmt::skip]\nfn f() {}\n",
        "fn f() { let s = \"#[rustfmt::skip]\"; }\n",
        "/// Formatted by rustfmt.\n#[derive(Debug)]\nstruct S;\n",
    ];
    for sample in good {
        assert_eq!(
            rule_1_rustfmt_skip(&rs("src/x.rs", sample)),
            Vec::<String>::new(),
            "rejected:\n{sample}"
        );
    }
}

const GOOD_CARGO_TOML: &str = r#"
[package]
name = "x"

[dependencies]
libc = "0.2"

# comment
[lints.rust]
unsafe_code = "deny"
unsafe_op_in_unsafe_fn = "deny"

[lints.clippy]
undocumented_unsafe_blocks = "deny"
unwrap_used = "deny"
expect_used = "deny"
panic = "deny"
indexing_slicing = "deny"
unreachable = "deny"
todo = "deny" # why not
unimplemented = "deny"
"#;
const GOOD_LIB_RS: &str = "#![cfg(target_os = \"linux\")]\n#![deny(clippy::arithmetic_side_effects)]\n#![doc(test(attr(deny(warnings))))]\n";
const GOOD_CLIPPY_TOML: &str = "allow-unwrap-in-tests = true\nallow-expect-in-tests = true\nallow-panic-in-tests = true\nallow-indexing-slicing-in-tests = true\n";

fn rule_8(cargo: &str, lib: &str, clippy: &str, extra_paths: &[&str]) -> Vec<String> {
    let paths: Vec<String> = extra_paths.iter().map(|p| (*p).to_owned()).collect();
    rule_8_lint_configuration(Some(cargo), Some(lib), Some(clippy), &paths)
}

#[test]
fn rule_8_accepts_the_exact_configuration() {
    assert_eq!(
        rule_8(
            GOOD_CARGO_TOML,
            GOOD_LIB_RS,
            GOOD_CLIPPY_TOML,
            &["Cargo.toml", "clippy.toml"]
        ),
        Vec::<String>::new()
    );
}

#[test]
fn rule_8_rejects_changes_to_cargo_toml() {
    let changed = [
        GOOD_CARGO_TOML.replace("unwrap_used = \"deny\"", "unwrap_used = \"warn\""),
        GOOD_CARGO_TOML.replace("unwrap_used = \"deny\"\n", ""),
        format!("{GOOD_CARGO_TOML}\n[lints.clippy.extra]\nx = \"allow\"\n"),
        format!("{GOOD_CARGO_TOML}pedantic = \"deny\"\n"),
        GOOD_CARGO_TOML.replace("[lints.rust]", "[lints.rust]\nwarnings = \"allow\""),
        GOOD_CARGO_TOML.replace(
            "[lints.clippy]",
            "[lints]\nclippy.all = \"allow\"\n\n[lints.clippy]",
        ),
        format!("{GOOD_CARGO_TOML}\n[workspace.lints.clippy]\nall = \"allow\"\n"),
        GOOD_CARGO_TOML.replace(
            "[dependencies]",
            "[dependencies]\nlints.clippy.all = \"allow\"",
        ),
        GOOD_CARGO_TOML.replace("\"deny\"", "{ level = \"allow\" }"),
        GOOD_CARGO_TOML.replace("panic = \"deny\"", "panic = \"forbid\""),
    ];
    for cargo in changed {
        assert!(
            !rule_8(&cargo, GOOD_LIB_RS, GOOD_CLIPPY_TOML, &[]).is_empty(),
            "accepted:\n{cargo}"
        );
    }
    assert!(
        !rule_8_lint_configuration(None, Some(GOOD_LIB_RS), Some(GOOD_CLIPPY_TOML), &[]).is_empty()
    );
}

#[test]
fn rule_8_rejects_changes_to_lib_rs_and_clippy_toml_and_extra_files() {
    for lib in [
        "#![doc(test(attr(deny(warnings))))]\n",
        "#![deny(clippy::arithmetic_side_effects)]\n",
        "// #![deny(clippy::arithmetic_side_effects)]\n#![doc(test(attr(deny(warnings))))]\n",
        "#![warn(clippy::arithmetic_side_effects)]\n#![doc(test(attr(deny(warnings))))]\n",
        "#[deny(clippy::arithmetic_side_effects)]\n#![doc(test(attr(deny(warnings))))]\n",
    ] {
        assert!(
            !rule_8(GOOD_CARGO_TOML, lib, GOOD_CLIPPY_TOML, &[]).is_empty(),
            "accepted:\n{lib}"
        );
    }
    let spaced_lib =
        "#![deny( clippy::arithmetic_side_effects )]\n#![doc(test(attr(deny(warnings))))]\n";
    assert_eq!(
        rule_8(GOOD_CARGO_TOML, spaced_lib, GOOD_CLIPPY_TOML, &[]),
        Vec::<String>::new()
    );
    for clippy in [
        "allow-unwrap-in-tests = true\n",
        &format!("{GOOD_CLIPPY_TOML}msrv = \"1.74\"\n"),
        &GOOD_CLIPPY_TOML.replace(
            "allow-panic-in-tests = true",
            "allow-panic-in-tests = false",
        ),
        "",
    ] {
        assert!(
            !rule_8(GOOD_CARGO_TOML, GOOD_LIB_RS, clippy, &[]).is_empty(),
            "accepted:\n{clippy}"
        );
    }
    for extra in [
        ".clippy.toml",
        "rustfmt.toml",
        ".rustfmt.toml",
        ".cargo/config.toml",
        ".cargo/config",
        "sub/clippy.toml",
        "sub/.cargo/config.toml",
    ] {
        assert!(
            !rule_8(GOOD_CARGO_TOML, GOOD_LIB_RS, GOOD_CLIPPY_TOML, &[extra]).is_empty(),
            "accepted {extra}"
        );
    }
}

const GOOD_CI: &str = r#"
name: ci
on:
  pull_request:
    branches: [main]
  push:
    branches:
      - main
  merge_group:
  workflow_dispatch:
permissions:
  contents: read
jobs:
  standards:
    runs-on: ubuntu-24.04
    timeout-minutes: 30
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
      - uses: taiki-e/install-action@ba5e746c23a7afe3397118297613968c6e2d46e6 # v2.90.16
        with:
          tool: just@1.59.0
      - run: just ci-host-setup
      - run: just check 255
  msrv:
    runs-on: ubuntu-24.04
    timeout-minutes: 30
    steps:
      - run: |
          just ci-host-setup
          just msrv
  ci-ok:
    needs: [standards, msrv]
    if: always()
    runs-on: ubuntu-24.04
    timeout-minutes: 5
    steps:
      - run: just ci-ok "$NEEDS"
"#;

#[test]
fn rule_9_accepts_a_good_workflow() {
    assert_eq!(
        rule_9_workflow("ci.yml", GOOD_CI, true),
        Vec::<String>::new()
    );
    // The same, with ci-ok's needs as a block list.
    let block = GOOD_CI.replace(
        "needs: [standards, msrv]",
        "needs:\n      - standards\n      - msrv",
    );
    assert_eq!(
        rule_9_workflow("ci.yml", &block, true),
        Vec::<String>::new()
    );
}

#[test]
fn rule_9_rejects_broken_workflows() {
    let broken: Vec<(&str, String)> = vec![
        (
            "no permissions",
            GOOD_CI.replace("permissions:\n  contents: read\n", ""),
        ),
        (
            "write permission",
            GOOD_CI.replace("contents: read", "contents: write"),
        ),
        (
            "extra permission",
            GOOD_CI.replace("contents: read", "contents: read\n  packages: write"),
        ),
        (
            "no timeout",
            GOOD_CI.replacen("    timeout-minutes: 30\n", "", 1),
        ),
        (
            "tag instead of sha",
            GOOD_CI.replace(
                "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1",
                "actions/checkout@v7",
            ),
        ),
        (
            "short sha",
            GOOD_CI.replace(
                "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1",
                "actions/checkout@3d3c42e",
            ),
        ),
        (
            "other action",
            GOOD_CI.replace("actions/checkout@3d3c", "someone/else@3d3c"),
        ),
        (
            "run without just",
            GOOD_CI.replace("run: just check 255", "run: cargo test"),
        ),
        (
            "run block without just",
            GOOD_CI.replace("          just msrv", "          cargo check"),
        ),
        (
            "continue-on-error",
            GOOD_CI.replace(
                "    steps:\n      - uses",
                "    continue-on-error: true\n    steps:\n      - uses",
            ),
        ),
        (
            "or true",
            GOOD_CI.replace("run: just check 255", "run: just check 255 || true"),
        ),
        (
            "no pull_request",
            GOOD_CI.replace("  pull_request:\n    branches: [main]\n", ""),
        ),
        (
            "pull_request any branch",
            GOOD_CI.replace("pull_request:\n    branches: [main]", "pull_request:"),
        ),
        (
            "push other branch",
            GOOD_CI.replace("      - main", "      - dev"),
        ),
        ("no merge_group", GOOD_CI.replace("  merge_group:\n", "")),
        (
            "no workflow_dispatch",
            GOOD_CI.replace("  workflow_dispatch:\n", ""),
        ),
        (
            "ci-ok misses a job",
            GOOD_CI.replace("needs: [standards, msrv]", "needs: [standards]"),
        ),
        (
            "ci-ok without always",
            GOOD_CI.replace("    if: always()\n", ""),
        ),
        ("no ci-ok", GOOD_CI.replace("ci-ok:", "other:")),
    ];
    for (what, text) in broken {
        assert!(
            !rule_9_workflow("ci.yml", &text, true).is_empty(),
            "accepted ({what}):\n{text}"
        );
    }
}

/// `GOOD_CI` with every job that `CI_JOBS` requires, and the `concurrency` setting.
fn complete_ci() -> String {
    let extra_jobs = ["test", "asan", "valgrind", "verify", "workflows"]
        .iter()
        .map(|job| {
            let run = match *job {
                "test" => "just test 255",
                "asan" => "just asan",
                "valgrind" => "just valgrind",
                "verify" => "just verify",
                _ => "just ci-lint",
            };
            let strategy = if *job == "test" {
                "    strategy:\n      fail-fast: false\n      matrix:\n        image: [\"245\", \"255\", latest]\n"
            } else {
                ""
            };
            format!(
                "  {job}:\n    runs-on: ubuntu-24.04\n    timeout-minutes: 30\n{strategy}    steps:\n      - run: {run}\n"
            )
        })
        .collect::<String>();
    GOOD_CI
        .replace("  ci-ok:\n", &format!("{extra_jobs}  ci-ok:\n"))
        .replace(
            "needs: [standards, msrv]",
            "needs: [standards, msrv, test, asan, valgrind, verify, workflows]",
        )
        .replace(
            "jobs:\n",
            "concurrency:\n  cancel-in-progress: ${{ github.event_name == 'pull_request' }}\njobs:\n",
        )
}

/// A nightly workflow with every job that `NIGHTLY_JOBS` requires.
const GOOD_NIGHTLY: &str = "name: nightly\non:\n  schedule:\n    - cron: '0 3 * * *'\npermissions:\n  contents: read\njobs:\n  latest-deps:\n    timeout-minutes: 60\n    steps:\n      - run: just test-latest-deps\n  fuzz-long:\n    timeout-minutes: 180\n    strategy:\n      fail-fast: false\n      matrix:\n        image: [\"245\", \"255\", latest]\n    steps:\n      - run: just fuzz 20000 ${{ matrix.image }}\n";

#[test]
fn rule_9_needs_both_workflow_files() {
    let ci = complete_ci();
    let only_ci = vec![source(".github/workflows/ci.yml", &ci)];
    assert!(!rule_9_workflows(&only_ci).is_empty());
    let nightly = GOOD_NIGHTLY;
    let both = vec![
        source(".github/workflows/ci.yml", &ci),
        source(".github/workflows/nightly.yml", nightly),
    ];
    assert_eq!(rule_9_workflows(&both), Vec::<String>::new());
    // A job that is gone, or that runs another recipe, is found even when `ci-ok` still
    // needs every job that is left.
    let without_verify = ci
        .replace(
            "  verify:\n    runs-on: ubuntu-24.04\n    timeout-minutes: 30\n    steps:\n      - run: just verify\n",
            "",
        )
        .replace("test, verify, workflows", "test, workflows");
    assert!(!without_verify.contains("just verify"));
    let files = vec![
        source(".github/workflows/ci.yml", &without_verify),
        source(".github/workflows/nightly.yml", nightly),
    ];
    assert!(!rule_9_workflows(&files).is_empty());
    let other_recipe = nightly.replace("just test-latest-deps", "just fmt");
    let files = vec![
        source(".github/workflows/ci.yml", &ci),
        source(".github/workflows/nightly.yml", &other_recipe),
    ];
    assert!(!rule_9_workflows(&files).is_empty());
    // The nightly fuzz run: it must exist, run the full 20 000 cases, run on every image and
    // not stop at the first failing one.
    let broken_nightlies = [
        (
            "no fuzz-long job",
            nightly.replace("fuzz-long:", "fuzz-short:"),
        ),
        (
            "fewer cases",
            nightly.replace("just fuzz 20000", "just fuzz 200"),
        ),
        (
            "another recipe",
            nightly.replace("just fuzz 20000 ${{ matrix.image }}", "just fmt"),
        ),
        ("an image missing", nightly.replace("\"245\", ", "")),
        (
            "fail-fast",
            nightly.replace("fail-fast: false", "fail-fast: true"),
        ),
    ];
    for (what, text) in broken_nightlies {
        let files = vec![
            source(".github/workflows/ci.yml", &ci),
            source(".github/workflows/nightly.yml", &text),
        ];
        assert!(
            !rule_9_workflows(&files).is_empty(),
            "accepted ({what}):\n{text}"
        );
    }
}

#[test]
fn rule_10_samples() {
    let bad = vec!["justfile".to_owned(), "scripts/run.sh".to_owned()];
    assert_eq!(rule_10_no_shell_scripts(&bad).len(), 1);
    let good = vec![
        "justfile".to_owned(),
        "src/sh.rs".to_owned(),
        "docs/sh".to_owned(),
    ];
    assert!(rule_10_no_shell_scripts(&good).is_empty());
}

#[test]
fn rule_11_samples() {
    // The approved list has one entry, so an empty list or any other list is a violation.
    let empty_list = "const KNOWN_LIBSYSTEMD_CRASHES: &[(&str, &str)] = &[\n    // none\n];\n";
    assert!(!rule_11_approved_lists(Some(empty_list), &[]).is_empty());
    assert!(rule_11_approved_lists(None, &[]).is_empty());
    let with_entry = "const KNOWN_LIBSYSTEMD_CRASHES: &[(&str, &str)] = &[\n    (\"case\", \"SIGSEGV on 245\"),\n];\n";
    assert!(!rule_11_approved_lists(Some(with_entry), &[]).is_empty());
    assert!(!rule_11_approved_lists(Some("fn main() {}\n"), &[]).is_empty());
    // The shape of the real list: a struct type, with brackets in the type before the `=`.
    let real_empty = "const KNOWN_LIBSYSTEMD_CRASHES: &[KnownCrash] = &[];\n";
    assert!(!rule_11_approved_lists(Some(real_empty), &[]).is_empty());
    // The approved entry itself (whitespace and comments do not matter) is accepted.
    let approved = "// comment\nconst KNOWN_LIBSYSTEMD_CRASHES: &[KnownCrash] = &[KnownCrash {\n    case: \"header data_hash_table_size = u64::MAX\",\n    systemd: 245,\n    signal: 11,\n    why: \"systemd 245 reads a wild address in sd_journal_next when a match is set and the header field data_hash_table_size has its top bit set; 255 and later do not crash (DESIGN.md 6.20)\",\n}];\n";
    assert!(rule_11_approved_lists(Some(approved), &[]).is_empty());
    // A second entry, another version, another signal, another case: all rejected.
    let second = approved.replace("}];", "}, KnownCrash {\n    case: \"fuzz seed 1\",\n    systemd: 245,\n    signal: 11,\n    why: \"x\",\n}];");
    assert!(!rule_11_approved_lists(Some(&second), &[]).is_empty());
    for changed in [
        approved.replace("systemd: 245", "systemd: 255"),
        approved.replace("signal: 11", "signal: 6"),
        approved.replace("= u64::MAX", "= 0"),
    ] {
        assert!(!rule_11_approved_lists(Some(&changed), &[]).is_empty());
    }
    let comments_only = source("valgrind.supp", "# nothing\n\n# still nothing\n");
    assert!(rule_11_approved_lists(None, &[comments_only]).is_empty());
    let entry = source(
        "valgrind.supp",
        "{\n   libsystemd-leak\n   Memcheck:Leak\n}\n",
    );
    assert!(!rule_11_approved_lists(None, &[entry]).is_empty());
}

#[test]
fn rule_12_samples() {
    let macro_definition = "macro_rules! child_only {\n    () => {\n        if std::env::var_os(\"ASYNC_JOURNAL_CHILD\").is_none() {\n            return;\n        }\n    };\n}\n";
    assert!(rule_12_child_variable(&rs("tests/common/mod.rs", macro_definition)).is_empty());
    let setting = "fn f(c: &mut Command) { c.env(\"ASYNC_JOURNAL_CHILD\", \"1\"); }\n";
    assert!(rule_12_child_variable(&rs("tests/common/mod.rs", setting)).is_empty());
    let multiline_setting = "fn f(c: &mut Command) { c\n    .env(\n        \"ASYNC_JOURNAL_CHILD\",\n        \"1\",\n    ); }\n";
    assert!(rule_12_child_variable(&rs("tests/common/mod.rs", multiline_setting)).is_empty());
    let comment = "// ASYNC_JOURNAL_CHILD is set by run_child\nfn f() {}\n";
    assert!(rule_12_child_variable(&rs("tests/x.rs", comment)).is_empty());
    let reading = "fn f() -> bool { std::env::var_os(\"ASYNC_JOURNAL_CHILD\").is_some() }\n";
    assert!(!rule_12_child_variable(&rs("tests/x.rs", reading)).is_empty());
    let reading_in_src = "fn f() -> bool { std::env::var(\"ASYNC_JOURNAL_CHILD\").is_ok() }\n";
    assert!(!rule_12_child_variable(&rs("src/x.rs", reading_in_src)).is_empty());
    let after_macro = format!("{macro_definition}{reading}");
    assert!(!rule_12_child_variable(&rs("tests/common/mod.rs", &after_macro)).is_empty());
}

#[test]
fn rule_13_samples() {
    let toolchain = "[toolchain]\nchannel = \"1.100.1\"\n";
    let dockerfile = "FROM rust:1.100.1-slim AS toolchain\nRUN rustup component add rustfmt clippy --toolchain 1.100.1 \\\n && rustup toolchain install 1.74.1 --profile minimal \\\n && rustup toolchain install nightly-2026-12-07 --profile minimal\n";
    let justfile = "msrv_toolchain := \"1.74.1\"\nnightly_toolchain := \"nightly-2026-12-07\"\n";
    let cargo = "[package]\nrust-version = \"1.74\"\n";
    let lock = "version = 3\n";
    let rule = |t, d, j, c, l| rule_13_pins(Some(t), Some(d), Some(j), Some(c), l);
    assert!(rule(toolchain, dockerfile, justfile, cargo, Some(lock)).is_empty());
    assert!(!rule(
        "[toolchain]\nchannel = \"1.101.0\"\n",
        dockerfile,
        justfile,
        cargo,
        Some(lock)
    )
    .is_empty());
    assert!(!rule(
        toolchain,
        dockerfile,
        "msrv_toolchain := \"1.75.0\"\n",
        cargo,
        Some(lock)
    )
    .is_empty());
    let wrong_msrv_image = dockerfile.replace("install 1.74.1", "install 1.74.0");
    assert!(!rule(toolchain, &wrong_msrv_image, justfile, cargo, Some(lock)).is_empty());
    let wrong_nightly_image = dockerfile.replace("nightly-2026-12-07", "nightly-2026-12-06");
    assert!(!rule(toolchain, &wrong_nightly_image, justfile, cargo, Some(lock)).is_empty());
    assert!(!rule(
        toolchain,
        dockerfile,
        "msrv_toolchain := \"1.74.1\"\n",
        cargo,
        Some(lock)
    )
    .is_empty());
    assert!(!rule(toolchain, dockerfile, justfile, cargo, None).is_empty());
    assert!(!rule(
        toolchain,
        dockerfile,
        justfile,
        cargo,
        Some("version = 4\n")
    )
    .is_empty());
}

const GOOD_JUSTFILE: &str = r#"
msrv_toolchain := "1.74.1"

# Check it.
check version="255":
    just _docker "{{ version }}" ro _check

_check:
    #!/usr/bin/env bash
    set -euo pipefail
    export RUSTFLAGS="-D warnings" RUSTDOCFLAGS="-D warnings"
    cargo fmt --all --check
    cargo build --locked --all-targets
    cargo doc --locked --no-deps
    cargo clippy --locked --all-targets -- -D warnings
    # cargo build is not run here

_msrv:
    export RUSTFLAGS="-D warnings" CARGO_TARGET_DIR=/target/msrv
    cargo +{{ msrv_toolchain }} --version
    cargo +{{ msrv_toolchain }} check --locked --all-targets

_continued:
    export RUSTFLAGS="-D warnings"
    cargo test \
        --locked

_asan:
    RUSTFLAGS="-D warnings -Zsanitizer=address" cargo +nightly test --locked --target x

_lock:
    rm -f Cargo.lock
    cargo generate-lockfile

_test-latest-deps:
    export RUSTFLAGS="-D warnings" RUSTDOCFLAGS="-D warnings"
    cargo test --all-targets
"#;

#[test]
fn rule_14_accepts_a_good_justfile() {
    assert_eq!(rule_14_commands(GOOD_JUSTFILE, &[]), Vec::<String>::new());
    let recipes = justfile_recipes(GOOD_JUSTFILE);
    let names: Vec<&str> = recipes.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "check",
            "_check",
            "_msrv",
            "_continued",
            "_asan",
            "_lock",
            "_test-latest-deps"
        ]
    );
}

#[test]
fn rule_14_rejects_broken_justfiles() {
    let broken: Vec<(&str, String)> = vec![
        (
            "build without --locked",
            GOOD_JUSTFILE.replace("cargo build --locked", "cargo build"),
        ),
        (
            "check on a toolchain without --locked",
            GOOD_JUSTFILE.replace("check --locked --all-targets", "check --all-targets"),
        ),
        (
            "continued line without --locked",
            GOOD_JUSTFILE.replace(
                "cargo test \\\n        --locked",
                "cargo test \\\n        --all-targets",
            ),
        ),
        (
            "doc without --locked",
            GOOD_JUSTFILE.replace("cargo doc --locked", "cargo doc"),
        ),
        (
            "generate-lockfile outside the resolving recipes",
            GOOD_JUSTFILE.replace(
                "    cargo clippy --locked",
                "    cargo generate-lockfile\n    cargo clippy --locked",
            ),
        ),
        (
            "no RUSTFLAGS in a recipe that builds",
            GOOD_JUSTFILE.replacen(
                "    export RUSTFLAGS=\"-D warnings\" RUSTDOCFLAGS=\"-D warnings\"\n    cargo fmt",
                "    cargo fmt",
                1,
            ),
        ),
        (
            "no RUSTDOCFLAGS in a recipe that documents",
            GOOD_JUSTFILE.replacen(
                " RUSTDOCFLAGS=\"-D warnings\"\n    cargo fmt",
                "\n    cargo fmt",
                1,
            ),
        ),
        (
            "RUSTFLAGS allows warnings",
            GOOD_JUSTFILE.replacen("RUSTFLAGS=\"-D warnings\"", "RUSTFLAGS=\"-A warnings\"", 1),
        ),
        (
            "RUSTFLAGS with an extra flag",
            GOOD_JUSTFILE.replace(
                "RUSTFLAGS=\"-D warnings -Zsanitizer=address\"",
                "RUSTFLAGS=\"-D warnings -A dead_code\"",
            ),
        ),
        (
            "a prefixed RUSTFLAGS variable",
            GOOD_JUSTFILE.replace(
                "    cargo fmt --all --check",
                "    export CARGO_BUILD_RUSTFLAGS=\"-D warnings\"\n    cargo fmt --all --check",
            ),
        ),
        (
            "RUSTFLAGS without a value",
            GOOD_JUSTFILE.replace(
                "    cargo fmt --all --check",
                "    unset RUSTFLAGS\n    cargo fmt --all --check",
            ),
        ),
        (
            "clippy lint switched off",
            GOOD_JUSTFILE.replace("-- -D warnings", "-- -D warnings -A clippy::unwrap_used"),
        ),
        (
            "clippy lint switched to warn",
            GOOD_JUSTFILE.replace("-- -D warnings", "-- -D warnings -Wclippy::all"),
        ),
        (
            "cap-lints",
            GOOD_JUSTFILE.replace(
                "cargo build --locked",
                "cargo build --locked --cap-lints allow",
            ),
        ),
        (
            "clippy without -D warnings",
            GOOD_JUSTFILE.replace(
                "cargo clippy --locked --all-targets -- -D warnings",
                "cargo clippy --locked --all-targets",
            ),
        ),
        (
            "clippy without --all-targets",
            GOOD_JUSTFILE.replace(
                "cargo clippy --locked --all-targets",
                "cargo clippy --locked",
            ),
        ),
    ];
    for (what, text) in broken {
        assert!(
            !rule_14_commands(&text, &[]).is_empty(),
            "accepted ({what}):\n{text}"
        );
    }
}

#[test]
fn rule_14_keeps_compiler_flags_out_of_ci_and_the_images() {
    for (path, text) in [
        (
            ".github/workflows/ci.yml",
            "jobs:\n  a:\n    env:\n      RUSTFLAGS: -A warnings\n",
        ),
        (
            ".github/workflows/ci.yml",
            "      - run: just msrv\n        env:\n          RUSTDOCFLAGS: \"\"\n",
        ),
        ("docker/Dockerfile", "ENV RUSTFLAGS=\"-D warnings\"\n"),
    ] {
        assert!(
            !rule_14_commands(GOOD_JUSTFILE, &[source(path, text)]).is_empty(),
            "accepted {path}: {text}"
        );
    }
    let fine = source(
        "docker/Dockerfile",
        "# RUSTFLAGS is set by the justfile\nRUN echo ok\n",
    );
    assert!(rule_14_commands(GOOD_JUSTFILE, &[fine]).is_empty());
}

const MINIMAL_CI: &str = r#"
jobs:
  standards:
    steps:
      - run: just check 255
  test:
    strategy:
      fail-fast: false
      matrix:
        image: ["245", "255", latest]
    steps:
      - run: just test ${{ matrix.image }}
  ci-ok:
    steps:
      - run: |
          just ci-ok "$NEEDS"
concurrency:
  cancel-in-progress: ${{ github.event_name == 'pull_request' }}
"#;

#[test]
fn rule_9_required_jobs_samples() {
    let required = [
        ("standards", "just check 255"),
        ("test", "just test "),
        ("ci-ok", "just ci-ok "),
    ];
    assert_eq!(
        rule_9_required_jobs("ci.yml", MINIMAL_CI, &required, true),
        Vec::<String>::new()
    );
    let broken: Vec<(&str, String)> = vec![
        (
            "a job is missing",
            MINIMAL_CI.replace("  standards:", "  other:"),
        ),
        (
            "a job runs another recipe",
            MINIMAL_CI.replace("just check 255", "just check 245"),
        ),
        ("an image is missing", MINIMAL_CI.replace("\"245\", ", "")),
        (
            "fail-fast is not off",
            MINIMAL_CI.replace("fail-fast: false", "fail-fast: true"),
        ),
        (
            "main runs are cancelled",
            MINIMAL_CI.replace(" == 'pull_request'", ""),
        ),
        (
            "no concurrency",
            MINIMAL_CI.replace(
                "concurrency:\n  cancel-in-progress: ${{ github.event_name == 'pull_request' }}\n",
                "",
            ),
        ),
    ];
    for (what, text) in broken {
        assert!(
            !rule_9_required_jobs("ci.yml", &text, &required, true).is_empty(),
            "accepted ({what}):\n{text}"
        );
    }
    // The shape of a nightly workflow: no concurrency, and no `test` job.
    let nightly = &GOOD_NIGHTLY[GOOD_NIGHTLY.find("jobs:").unwrap()..];
    assert!(rule_9_required_jobs("nightly.yml", nightly, &NIGHTLY_JOBS, false).is_empty());
    assert!(!rule_9_required_jobs("nightly.yml", "jobs:\n  x:\n", &NIGHTLY_JOBS, false).is_empty());
}

#[test]
fn test_module_ranges_find_cfg_test_modules() {
    let code = code_only("fn a() {}\n#[cfg(test)]\n// c\n#[allow(x)]\nmod tests {\n    fn b() { { } }\n}\nfn c() {}\n");
    let ranges = test_module_ranges(&code);
    assert_eq!(ranges.len(), 1);
    let (open, close) = ranges[0];
    assert_eq!(code.as_bytes()[open], b'{');
    assert_eq!(code.as_bytes()[close], b'}');
    assert!(code[close..].contains("fn c()"));
    // A module in its own file (`mod tests;`) has no range here.
    assert!(test_module_ranges(&code_only("#[cfg(test)]\nmod tests;\n")).is_empty());
}
