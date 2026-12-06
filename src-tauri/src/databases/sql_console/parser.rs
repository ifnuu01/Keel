use super::{DestructiveSqlKind, DestructiveSqlWarning, MAX_PREVIEW_CHARS};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetaCommand {
    UseDatabase(String),
    ListDatabases,
}

/// Splits a SQL buffer into individual statements while respecting single quotes,
/// double quotes, backticks, line comments (`--`), block comments (`/* ... */`),
/// and PostgreSQL dollar-quoted strings (`$$...$$`).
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

        // Dollar-quoted string ($$...$$)
        if b == b'$' && i + 1 < len && bytes[i + 1] == b'$' {
            i += 2;
            while i + 1 < len {
                if bytes[i] == b'$' && bytes[i + 1] == b'$' {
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
pub(super) fn extract_sql_words_with_depth(stmt: &str) -> Vec<(String, usize)> {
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

/// Inspects a SQL payload for destructive statements:
/// - `DROP ...`
/// - `TRUNCATE ...`
/// - `DELETE ...` without a top-level `WHERE` clause
/// - `UPDATE ...` without a top-level `WHERE` clause
///
/// Comments and string literals are ignored so `SELECT 'DROP TABLE foo'` is safe.
pub fn detect_destructive_sql(sql: &str) -> Option<DestructiveSqlWarning> {
    for stmt in split_sql_statements(sql) {
        let tokens = extract_sql_words_with_depth(&stmt);
        let top_level: Vec<&str> = tokens
            .iter()
            .filter(|(_, depth)| *depth == 0)
            .map(|(word, _)| word.as_str())
            .collect();

        let Some(first) = top_level.first().copied() else {
            continue;
        };

        // Determine the primary verb (skip leading WITH CTEs to find the outer verb)
        let primary_verb = if first == "WITH" {
            top_level
                .iter()
                .copied()
                .find(|w| {
                    matches!(
                        *w,
                        "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "DROP" | "TRUNCATE"
                    )
                })
                .unwrap_or("WITH")
        } else {
            first
        };

        match primary_verb {
            "DROP" => {
                return Some(DestructiveSqlWarning {
                    kind: DestructiveSqlKind::Drop,
                    reason: "This statement executes a DROP operation that permanently removes database objects.".to_string(),
                    statement_preview: format_preview(&stmt),
                });
            }
            "TRUNCATE" => {
                return Some(DestructiveSqlWarning {
                    kind: DestructiveSqlKind::Truncate,
                    reason: "This statement executes TRUNCATE and removes all rows from the target table.".to_string(),
                    statement_preview: format_preview(&stmt),
                });
            }
            "DELETE" => {
                let has_where = top_level.contains(&"WHERE");
                if !has_where {
                    return Some(DestructiveSqlWarning {
                        kind: DestructiveSqlKind::UnfilteredDelete,
                        reason: "This DELETE statement has no WHERE clause and will delete every row in the table.".to_string(),
                        statement_preview: format_preview(&stmt),
                    });
                }
            }
            "UPDATE" => {
                let has_where = top_level.contains(&"WHERE");
                if !has_where {
                    return Some(DestructiveSqlWarning {
                        kind: DestructiveSqlKind::UnfilteredUpdate,
                        reason: "This UPDATE statement has no WHERE clause and will modify every row in the table.".to_string(),
                        statement_preview: format_preview(&stmt),
                    });
                }
            }
            _ => {}
        }
    }

    None
}

// ============================================================================
// Database Listing & Per-Tab Pool Resolution
// ============================================================================
