use super::{DestructiveSqlKind, DestructiveSqlWarning, MAX_PREVIEW_CHARS};
use crate::databases::schema_crud::match_dollar_tag;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetaCommand {
    UseDatabase(String),
    ListDatabases,
}

/// Splits a SQL buffer into individual statements while respecting single quotes,
/// double quotes, backticks, line comments (`--`), block comments (`/* ... */`),
/// and PostgreSQL dollar-quoted strings (`$$...$$` and `$tag$...$tag$`).
///
/// Unterminated strings or comments terminate cleanly at EOF without panicking.
pub fn split_sql_statements(input: &str) -> Vec<String> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut statements = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];

        // Line comment: -- ... \n
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        // Block comment: /* ... */
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    break;
                }
                i += 1;
            }
            if i + 1 == len {
                i = len;
            }
            continue;
        }

        // Single-quoted string with '' escape
        if b == b'\'' {
            i += 1;
            while i < len {
                if bytes[i] == b'\'' {
                    if i + 1 < len && bytes[i + 1] == b'\'' {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }

        // Double-quoted identifier
        if b == b'"' {
            i += 1;
            while i < len {
                if bytes[i] == b'"' {
                    if i + 1 < len && bytes[i + 1] == b'"' {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            continue;
        }

        // Backtick-quoted identifier
        if b == b'`' {
            i += 1;
            while i < len {
                if bytes[i] == b'`' {
                    if i + 1 < len && bytes[i + 1] == b'`' {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            continue;
        }

        // Dollar-quoted string ($$...$$ or $tag$...$tag$)
        if let Some(end) = skip_dollar_quoted(input, i) {
            i = end;
            continue;
        }

        // Statement delimiter
        if b == b';' {
            if let Some(slice) = input.get(start..i) {
                let trimmed = slice.trim();
                if !trimmed.is_empty() && has_executable_tokens(trimmed) {
                    statements.push(trimmed.to_string());
                }
            }
            i += 1;
            start = i;
            continue;
        }

        i += 1;
    }

    if let Some(tail) = input.get(start..len) {
        let trimmed = tail.trim();
        if !trimmed.is_empty() && has_executable_tokens(trimmed) {
            statements.push(trimmed.to_string());
        }
    }

    statements
}

/// Returns the byte offset just past the dollar-quoted string that opens at `at`, or `None` when
/// no such string starts there (`$1` parameters and identifiers such as `a$b$c` do not count).
fn skip_dollar_quoted(sql: &str, at: usize) -> Option<usize> {
    let tag = dollar_tag_at(sql, at)?;
    let body = at + tag.len();
    let rest = sql.get(body..)?;
    Some(
        rest.find(tag)
            .map_or(sql.len(), |close| body + close + tag.len()),
    )
}

/// The opening dollar tag (`$$` or `$tag$`) that starts at byte `at`, if any.
pub(crate) fn dollar_tag_at(sql: &str, at: usize) -> Option<&str> {
    let bytes = sql.as_bytes();
    if bytes.get(at) != Some(&b'$') {
        return None;
    }
    let tag = match_dollar_tag(sql.get(at..)?)?;
    let inside_identifier = tag.len() > 2
        && at > 0
        && bytes
            .get(at - 1)
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'$');
    (!inside_identifier).then_some(tag)
}

pub(super) fn has_executable_tokens(stmt: &str) -> bool {
    !strip_leading_comments(stmt).trim().is_empty()
}

pub(super) fn strip_leading_comments(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if let Some(rest) = s.strip_prefix("--") {
            match rest.find('\n') {
                Some(nl) => {
                    s = rest.get(nl + 1..).unwrap_or("");
                }
                None => return "",
            }
            continue;
        }
        // MySQL executes the body of `/*!40014 ... */`, so it is a statement and not a comment.
        if s.starts_with("/*!") {
            return s;
        }
        if let Some(rest) = s.strip_prefix("/*") {
            match rest.find("*/") {
                Some(end) => {
                    s = rest.get(end + 2..).unwrap_or("");
                }
                None => return "",
            }
            continue;
        }
        return s;
    }
}

/// Parses `USE <db>`, `\c <db>`, `\connect <db>`, `SHOW DATABASES`, and `\l`.
pub fn parse_meta_command(statement: &str) -> Option<MetaCommand> {
    let cleaned = strip_leading_comments(statement)
        .trim()
        .trim_end_matches(';')
        .trim();
    if cleaned.is_empty() {
        return None;
    }

    // Postgres psql meta-commands: \l, \l+, \list, \c <db>, \connect <db>
    if cleaned.starts_with('\\') {
        let mut parts = cleaned.split_whitespace();
        let cmd = parts.next()?.to_ascii_lowercase();
        if cmd == "\\l" || cmd == "\\l+" || cmd == "\\list" {
            return Some(MetaCommand::ListDatabases);
        }
        if cmd == "\\c" || cmd == "\\connect" {
            let raw_target = parts.next()?;
            let db = unquote_identifier(raw_target);
            if !db.is_empty() {
                return Some(MetaCommand::UseDatabase(db));
            }
        }
        return None;
    }

    let words: Vec<&str> = cleaned.split_whitespace().collect();
    if words.len() == 2
        && words[0].eq_ignore_ascii_case("SHOW")
        && words[1].eq_ignore_ascii_case("DATABASES")
    {
        return Some(MetaCommand::ListDatabases);
    }

    if words.len() >= 2 && words[0].eq_ignore_ascii_case("USE") {
        let db = unquote_identifier(words[1]);
        if !db.is_empty() {
            return Some(MetaCommand::UseDatabase(db));
        }
    }

    None
}

pub(super) fn unquote_identifier(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches(';').trim();
    if trimmed.len() >= 2 {
        let first = trimmed.as_bytes()[0];
        let last = trimmed.as_bytes()[trimmed.len() - 1];
        if (first == b'`' && last == b'`')
            || (first == b'"' && last == b'"')
            || (first == b'\'' && last == b'\'')
        {
            return trimmed
                .get(1..trimmed.len() - 1)
                .unwrap_or("")
                .trim()
                .to_string();
        }
    }
    trimmed.to_string()
}

/// Tokenizes a SQL statement into uppercase word tokens while ignoring comments
/// and string literals, tracking parenthesis depth for each token.
pub(crate) fn extract_sql_words_with_depth(stmt: &str) -> Vec<(String, usize)> {
    let bytes = stmt.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut depth = 0usize;
    let mut tokens = Vec::new();

    while i < len {
        let b = bytes[i];

        // Skip line comment
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        // `/*!40014 ... */` runs on MySQL: read its body as SQL
        if stmt.get(i..).is_some_and(|rest| rest.starts_with("/*!")) {
            i += 3;
            while i < len && bytes[i].is_ascii_digit() {
                i += 1;
            }
            continue;
        }

        // Skip block comment
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    break;
                }
                i += 1;
            }
            if i + 1 == len {
                i = len;
            }
            continue;
        }

        // Skip single-quoted string
        if b == b'\'' {
            i += 1;
            while i < len {
                if bytes[i] == b'\'' {
                    if i + 1 < len && bytes[i + 1] == b'\'' {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }

        // Skip double-quoted or backtick identifier
        if b == b'"' || b == b'`' {
            let quote = b;
            i += 1;
            while i < len {
                if bytes[i] == quote {
                    if i + 1 < len && bytes[i + 1] == quote {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            continue;
        }

        // Skip dollar-quoted string
        if let Some(end) = skip_dollar_quoted(stmt, i) {
            i = end;
            continue;
        }

        if b == b'(' {
            depth = depth.saturating_add(1);
            i += 1;
            continue;
        }
        if b == b')' {
            depth = depth.saturating_sub(1);
            i += 1;
            continue;
        }

        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if let Some(word) = stmt.get(start..i) {
                tokens.push((word.to_ascii_uppercase(), depth));
            }
            continue;
        }

        i += 1;
    }

    tokens
}

pub(super) fn format_preview(stmt: &str) -> String {
    let trimmed = stmt.trim();
    if trimmed.chars().count() <= MAX_PREVIEW_CHARS {
        trimmed.to_string()
    } else {
        let truncated: String = trimmed.chars().take(MAX_PREVIEW_CHARS).collect();
        format!("{truncated}…")
    }
}

const DATA_VERBS: [&str; 6] = ["SELECT", "INSERT", "UPDATE", "DELETE", "DROP", "TRUNCATE"];

/// What `ALTER TABLE ... DROP` may be followed by without losing stored rows or values.
const HARMLESS_ALTER_DROPS: [&str; 10] = [
    "CONSTRAINT",
    "INDEX",
    "KEY",
    "PRIMARY",
    "FOREIGN",
    "CHECK",
    "DEFAULT",
    "NOT",
    "IDENTITY",
    "EXPRESSION",
];

/// Inspects a SQL payload for destructive statements:
/// - `DROP ...`
/// - `TRUNCATE ...`
/// - `ALTER TABLE ... DROP [COLUMN] ...` (and `DROP PARTITION`)
/// - `DELETE ...` without a `WHERE` clause, also inside a CTE
/// - `UPDATE ...` without a `WHERE` clause, also inside a CTE
///
/// Comments and string literals are ignored so `SELECT 'DROP TABLE foo'` is safe.
pub fn detect_destructive_sql(sql: &str) -> Option<DestructiveSqlWarning> {
    split_sql_statements(sql).iter().find_map(|stmt| {
        let (kind, reason) = classify_destructive_statement(stmt)?;
        Some(DestructiveSqlWarning {
            kind,
            reason: reason.to_string(),
            statement_preview: format_preview(stmt),
        })
    })
}

fn classify_destructive_statement(stmt: &str) -> Option<(DestructiveSqlKind, &'static str)> {
    let tokens = extract_sql_words_with_depth(stmt);
    let top_level: Vec<&str> = tokens
        .iter()
        .filter(|(_, depth)| *depth == 0)
        .map(|(word, _)| word.as_str())
        .collect();
    let first = top_level.first().copied()?;

    // `EXPLAIN ANALYZE` executes the statement it explains; plain `EXPLAIN` does not.
    let executes_inner =
        first == "WITH" || (first == "EXPLAIN" && tokens.iter().any(|(word, _)| word == "ANALYZE"));
    let primary_verb = if executes_inner {
        top_level
            .iter()
            .copied()
            .find(|word| DATA_VERBS.contains(word))
            .unwrap_or(first)
    } else {
        first
    };

    if first == "ALTER" && top_level.get(1) == Some(&"TABLE") && alter_drops_data(&top_level) {
        return Some((
            DestructiveSqlKind::Drop,
            "This ALTER TABLE statement drops a column or partition together with its data.",
        ));
    }
    if executes_inner {
        if let Some(verb) = unfiltered_cte_verb(&tokens) {
            return Some(unfiltered_warning(verb));
        }
    }

    match primary_verb {
        "DROP" => Some((
            DestructiveSqlKind::Drop,
            "This statement executes a DROP operation that permanently removes database objects.",
        )),
        "TRUNCATE" => Some((
            DestructiveSqlKind::Truncate,
            "This statement executes TRUNCATE and removes all rows from the target table.",
        )),
        "DELETE" | "UPDATE" if !top_level.contains(&"WHERE") => {
            Some(unfiltered_warning(primary_verb))
        }
        _ => None,
    }
}

fn unfiltered_warning(verb: &str) -> (DestructiveSqlKind, &'static str) {
    if verb == "DELETE" {
        (
            DestructiveSqlKind::UnfilteredDelete,
            "This DELETE statement has no WHERE clause and will delete every row in the table.",
        )
    } else {
        (
            DestructiveSqlKind::UnfilteredUpdate,
            "This UPDATE statement has no WHERE clause and will modify every row in the table.",
        )
    }
}

/// Finds a parenthesised `(DELETE ...)` or `(UPDATE ...)` CTE body that has no `WHERE` of its own.
fn unfiltered_cte_verb(tokens: &[(String, usize)]) -> Option<&str> {
    tokens.iter().enumerate().find_map(|(idx, (word, depth))| {
        let opens_group = idx
            .checked_sub(1)
            .and_then(|prev| tokens.get(prev))
            .is_some_and(|(_, prev_depth)| prev_depth < depth);
        if !opens_group || !matches!(word.as_str(), "DELETE" | "UPDATE") {
            return None;
        }
        let filtered = tokens
            .iter()
            .skip(idx)
            .take_while(|(_, inner)| inner >= depth)
            .any(|(inner_word, inner)| inner == depth && inner_word == "WHERE");
        (!filtered).then_some(word.as_str())
    })
}

fn alter_drops_data(top_level: &[&str]) -> bool {
    top_level.iter().enumerate().any(|(idx, word)| {
        *word == "DROP"
            && !top_level
                .get(idx + 1)
                .is_some_and(|next| HARMLESS_ALTER_DROPS.contains(next))
    })
}

// ============================================================================
// Database Listing & Per-Tab Pool Resolution
// ============================================================================
