import type { DbCellValue, DbColumnDef, DbEngine, DestructiveSqlWarning } from '$lib/ipc/contracts';
import { escapeCsvField } from '$lib/stores/databases.svelte';

/** Above this character count (~200 KB), syntax highlighting is disabled for smooth editing. */
export const SQL_HIGHLIGHT_MAX_CHARS = 200_000;
/** Above this character count (~40 KB), syntax highlighting is debounced while typing. */
export const SQL_HIGHLIGHT_DEBOUNCE_CHARS = 40_000;

/**
 * Counts lines in O(n) without allocating an intermediate array of every line.
 */
export function countLines(text: string): number {
	let count = 1;
	for (let i = 0; i < text.length; i += 1) {
		if (text.charCodeAt(i) === 10) count += 1;
	}
	return count;
}

const SQL_KEYWORDS = new Set([
	'ADD',
	'ALL',
	'ALTER',
	'ANALYZE',
	'AND',
	'AS',
	'ASC',
	'BEGIN',
	'BETWEEN',
	'BY',
	'CASCADE',
	'CASE',
	'CHECK',
	'COLUMN',
	'COMMIT',
	'CONFLICT',
	'CONSTRAINT',
	'CREATE',
	'CROSS',
	'DATABASE',
	'DATABASES',
	'DEFAULT',
	'DELETE',
	'DESC',
	'DESCRIBE',
	'DISTINCT',
	'DO',
	'DROP',
	'ELSE',
	'END',
	'EXCEPT',
	'EXISTS',
	'EXPLAIN',
	'FALSE',
	'FETCH',
	'FOR',
	'FOREIGN',
	'FROM',
	'FULL',
	'GRANT',
	'GROUP',
	'HAVING',
	'IF',
	'ILIKE',
	'IN',
	'INDEX',
	'INNER',
	'INSERT',
	'INTERSECT',
	'INTO',
	'IS',
	'JOIN',
	'KEY',
	'LEFT',
	'LIKE',
	'LIMIT',
	'NATURAL',
	'NOT',
	'NULL',
	'OFFSET',
	'ON',
	'ONLY',
	'OR',
	'ORDER',
	'OUTER',
	'OVER',
	'PARTITION',
	'PRAGMA',
	'PRIMARY',
	'REFERENCES',
	'RENAME',
	'REPLACE',
	'RETURNING',
	'REVOKE',
	'RIGHT',
	'ROLLBACK',
	'SCHEMA',
	'SELECT',
	'SET',
	'SHOW',
	'TABLE',
	'TABLES',
	'TEMP',
	'TEMPORARY',
	'THEN',
	'TO',
	'TRANSACTION',
	'TRIGGER',
	'TRUE',
	'TRUNCATE',
	'UNION',
	'UNIQUE',
	'UPDATE',
	'USE',
	'USING',
	'VALUES',
	'VIEW',
	'WHEN',
	'WHERE',
	'WITH'
]);

const SQL_FUNCTIONS = new Set([
	'ABS',
	'ARRAY_AGG',
	'AVG',
	'CAST',
	'CEIL',
	'CEILING',
	'COALESCE',
	'CONCAT',
	'COUNT',
	'CURRENT_DATE',
	'CURRENT_TIME',
	'CURRENT_TIMESTAMP',
	'DATE_PART',
	'DATE_TRUNC',
	'DENSE_RANK',
	'EXTRACT',
	'FIRST_VALUE',
	'FLOOR',
	'GEN_RANDOM_UUID',
	'GREATEST',
	'GROUP_CONCAT',
	'IFNULL',
	'JSON_AGG',
	'JSON_BUILD_OBJECT',
	'JSONB_BUILD_OBJECT',
	'LAG',
	'LAST_VALUE',
	'LEAD',
	'LEAST',
	'LEFT',
	'LENGTH',
	'LOWER',
	'LTRIM',
	'MAX',
	'MIN',
	'NOW',
	'NULLIF',
	'POWER',
	'RANK',
	'REPLACE',
	'RIGHT',
	'ROUND',
	'ROW_NUMBER',
	'RTRIM',
	'SQRT',
	'STRING_AGG',
	'SUBSTR',
	'SUBSTRING',
	'SUM',
	'TO_CHAR',
	'TO_DATE',
	'TO_TIMESTAMP',
	'TRIM',
	'UPPER',
	'UUID'
]);

/**
 * 100% HTML entity escaping for safe rendering inside `{@html ...}` overlays.
 */
export function escapeHtml(raw: string): string {
	let out = '';
	for (let i = 0; i < raw.length; i += 1) {
		const ch = raw[i];
		if (ch === '&') out += '&amp;';
		else if (ch === '<') out += '&lt;';
		else if (ch === '>') out += '&gt;';
		else if (ch === '"') out += '&quot;';
		else if (ch === "'") out += '&#39;';
		else out += ch;
	}
	return out;
}

function isIdentStart(ch: string): boolean {
	const c = ch.charCodeAt(0);
	return (c >= 65 && c <= 90) || (c >= 97 && c <= 122) || c === 95;
}

function isIdentPart(ch: string): boolean {
	const c = ch.charCodeAt(0);
	return (
		(c >= 65 && c <= 90) ||
		(c >= 97 && c <= 122) ||
		(c >= 48 && c <= 57) ||
		c === 95 ||
		c === 36
	);
}

function isDigit(ch: string): boolean {
	const c = ch.charCodeAt(0);
	return c >= 48 && c <= 57;
}

function wrapToken(cls: string, raw: string): string {
	return `<span class="${cls}">${escapeHtml(raw)}</span>`;
}

/**
 * Tokenizes SQL into syntax-highlighted HTML using Keel's `--k-sql-*` classes.
 *
 * - 100% HTML-escaped (zero XSS via comments, strings, or identifiers).
 * - Handles unterminated `'...'` strings and `/* ...` block comments gracefully.
 * - Preserves every character 1:1 with the backing `<textarea>` for exact caret alignment.
 */
export function highlightSql(source: string): string {
	if (source.length === 0) return '';
	if (source.length > SQL_HIGHLIGHT_MAX_CHARS) {
		const escaped = escapeHtml(source);
		return source.endsWith('\n') ? `${escaped}\n` : escaped;
	}

	const len = source.length;
	let i = 0;
	let html = '';

	while (i < len) {
		const ch = source[i]!;
		const next = i + 1 < len ? source[i + 1]! : '';

		// Line comment: -- ... \n
		if (ch === '-' && next === '-') {
			const start = i;
			i += 2;
			while (i < len && source[i] !== '\n') {
				i += 1;
			}
			html += wrapToken('k-sql-cmt', source.slice(start, i));
			continue;
		}

		// Block comment: /* ... */ (unterminated runs safely to EOF)
		if (ch === '/' && next === '*') {
			const start = i;
			i += 2;
			while (i < len) {
				if (source[i] === '*' && i + 1 < len && source[i + 1] === '/') {
					i += 2;
					break;
				}
				i += 1;
			}
			html += wrapToken('k-sql-cmt', source.slice(start, i));
			continue;
		}

		// Single-quoted string literal (handles '' escapes and unterminated EOF)
		if (ch === "'") {
			const start = i;
			i += 1;
			while (i < len) {
				if (source[i] === "'") {
					if (i + 1 < len && source[i + 1] === "'") {
						i += 2;
					} else {
						i += 1;
						break;
					}
				} else if (source[i] === '\\' && i + 1 < len) {
					i += 2;
				} else {
					i += 1;
				}
			}
			html += wrapToken('k-sql-str', source.slice(start, i));
			continue;
		}

		// Double-quoted or backtick identifier
		if (ch === '"' || ch === '`') {
			const quote = ch;
			const start = i;
			i += 1;
			while (i < len) {
				if (source[i] === quote) {
					if (i + 1 < len && source[i + 1] === quote) {
						i += 2;
					} else {
						i += 1;
						break;
					}
				} else {
					i += 1;
				}
			}
			html += escapeHtml(source.slice(start, i));
			continue;
		}

		// Postgres psql meta-commands (\c, \l, \dt, etc.)
		if (ch === '\\' && i + 1 < len && isIdentStart(next)) {
			const start = i;
			i += 2;
			while (i < len && (isIdentPart(source[i]!) || source[i] === '+')) {
				i += 1;
			}
			html += wrapToken('k-sql-kw', source.slice(start, i));
			continue;
		}

		// Numeric literal (int, float, scientific, hex)
		if (isDigit(ch)) {
			const start = i;
			i += 1;
			if (ch === '0' && i < len && (source[i] === 'x' || source[i] === 'X')) {
				i += 1;
				while (i < len && /[0-9a-fA-F]/.test(source[i]!)) {
					i += 1;
				}
			} else {
				while (i < len && isDigit(source[i]!)) {
					i += 1;
				}
				if (i < len && source[i] === '.' && i + 1 < len && isDigit(source[i + 1]!)) {
					i += 1;
					while (i < len && isDigit(source[i]!)) {
						i += 1;
					}
				}
				if (i < len && (source[i] === 'e' || source[i] === 'E')) {
					let expIdx = i + 1;
					if (expIdx < len && (source[expIdx] === '+' || source[expIdx] === '-')) {
						expIdx += 1;
					}
					if (expIdx < len && isDigit(source[expIdx]!)) {
						i = expIdx + 1;
						while (i < len && isDigit(source[i]!)) {
							i += 1;
						}
					}
				}
			}
			html += wrapToken('k-sql-num', source.slice(start, i));
			continue;
		}

		// Identifiers, keywords, and functions
		if (isIdentStart(ch)) {
			const start = i;
			i += 1;
			while (i < len && isIdentPart(source[i]!)) {
				i += 1;
			}
			const word = source.slice(start, i);
			const upper = word.toUpperCase();

			// Peek ahead past spaces to see if invoked as function call `foo(`
			let peek = i;
			while (peek < len && (source[peek] === ' ' || source[peek] === '\t')) {
				peek += 1;
			}
			const followedByParen = peek < len && source[peek] === '(';

			if (followedByParen && (SQL_FUNCTIONS.has(upper) || !SQL_KEYWORDS.has(upper))) {
				html += wrapToken('k-sql-fn', word);
			} else if (SQL_KEYWORDS.has(upper)) {
				html += wrapToken('k-sql-kw', word);
			} else if (SQL_FUNCTIONS.has(upper)) {
				html += wrapToken('k-sql-fn', word);
			} else {
				html += escapeHtml(word);
			}
			continue;
		}

		// Multi-char & single-char SQL operators
		if ('=<>!+-*/%|:,;().'.includes(ch)) {
			const start = i;
			if (
				(ch === '!' && next === '=') ||
				(ch === '<' && (next === '>' || next === '=')) ||
				(ch === '>' && next === '=') ||
				(ch === '|' && next === '|') ||
				(ch === ':' && next === ':') ||
				(ch === '-' && next === '>')
			) {
				i += 2;
				if (ch === '-' && next === '>' && i < len && source[i] === '>') {
					i += 1;
				}
			} else {
				i += 1;
			}
			html += wrapToken('k-sql-op', source.slice(start, i));
			continue;
		}

		// Whitespace / newlines / other characters
		html += escapeHtml(ch);
		i += 1;
	}

	// Trailing newline guard so `<pre>` height matches `<textarea>` when cursor is on an empty final line
	if (source.endsWith('\n')) {
		html += '\n';
	}

	return html;
}

const MAJOR_CLAUSES = [
	'LEFT OUTER JOIN',
	'RIGHT OUTER JOIN',
	'FULL OUTER JOIN',
	'INNER JOIN',
	'LEFT JOIN',
	'RIGHT JOIN',
	'CROSS JOIN',
	'FULL JOIN',
	'GROUP BY',
	'ORDER BY',
	'INSERT INTO',
	'DELETE FROM',
	'UNION ALL',
	'SELECT',
	'FROM',
	'WHERE',
	'HAVING',
	'LIMIT',
	'OFFSET',
	'JOIN',
	'VALUES',
	'UPDATE',
	'SET',
	'RETURNING',
	'UNION'
];

/**
 * Lightweight SQL formatter that uppercases keywords and places major clauses
 * on clean lines while preserving strings, comments, and `\c`/`\l` meta-commands.
 */
export function formatSql(source: string): string {
	const trimmed = source.trim();
	if (!trimmed) return source;
	if (trimmed.startsWith('\\')) return trimmed;

	// Tokenize into protected segments (comments/strings) vs raw SQL text
	const segments: { protected: boolean; text: string }[] = [];
	const len = trimmed.length;
	let i = 0;
	let buf = '';

	const flushBuf = () => {
		if (buf) {
			segments.push({ protected: false, text: buf });
			buf = '';
		}
	};

	while (i < len) {
		const ch = trimmed[i]!;
		const next = i + 1 < len ? trimmed[i + 1]! : '';

		if (ch === '-' && next === '-') {
			flushBuf();
			const start = i;
			i += 2;
			while (i < len && trimmed[i] !== '\n') i += 1;
			segments.push({ protected: true, text: trimmed.slice(start, i) });
			continue;
		}
		if (ch === '/' && next === '*') {
			flushBuf();
			const start = i;
			i += 2;
			while (i < len) {
				if (trimmed[i] === '*' && i + 1 < len && trimmed[i + 1] === '/') {
					i += 2;
					break;
				}
				i += 1;
			}
			segments.push({ protected: true, text: trimmed.slice(start, i) });
			continue;
		}
		if (ch === "'" || ch === '"' || ch === '`') {
			flushBuf();
			const quote = ch;
			const start = i;
			i += 1;
			while (i < len) {
				if (trimmed[i] === quote) {
					if (i + 1 < len && trimmed[i + 1] === quote) {
						i += 2;
					} else {
						i += 1;
						break;
					}
				} else if (quote === "'" && trimmed[i] === '\\' && i + 1 < len) {
					i += 2;
				} else {
					i += 1;
				}
			}
			segments.push({ protected: true, text: trimmed.slice(start, i) });
			continue;
		}

		buf += ch;
		i += 1;
	}
	flushBuf();

	// Format unprotected SQL text
	let formatted = '';
	for (const seg of segments) {
		if (seg.protected) {
			if (seg.text.startsWith('--')) {
				formatted += `${seg.text}\n`;
			} else {
				formatted += seg.text;
			}
			continue;
		}

		let chunk = seg.text
			.replace(/[ \t\r\n]+/g, ' ')
			.replace(/\s*,\s*/g, ', ')
			.replace(/\s*;\s*/g, ';\n\n');

		// Uppercase SQL keywords
		chunk = chunk.replace(/\b([a-zA-Z_][a-zA-Z0-9_]*)\b/g, (word) => {
			const upper = word.toUpperCase();
			return SQL_KEYWORDS.has(upper) ? upper : word;
		});

		// Put major clauses on new lines
		for (const clause of MAJOR_CLAUSES) {
			const re = new RegExp(`(?<!^)\\s+\\b${clause.replace(/ /g, '\\s+')}\\b`, 'g');
			chunk = chunk.replace(re, `\n${clause}`);
		}

		// Indent AND / OR inside WHERE/ON clauses
		chunk = chunk.replace(/\s+\b(AND|OR)\b/g, '\n  $1');

		formatted += chunk;
	}

	return formatted
		.split('\n')
		.map((line) => line.trimEnd())
		.join('\n')
		.replace(/\n{3,}/g, '\n\n')
		.trim();
}

/**
 * Computes 1-based line and column for a cursor offset in a string.
 */
export function computeCursorPosition(text: string, offset: number): { line: number; col: number } {
	const clamped = Math.max(0, Math.min(offset, text.length));
	let line = 1;
	let lastNewline = -1;
	for (let i = 0; i < clamped; i += 1) {
		if (text[i] === '\n') {
			line += 1;
			lastNewline = i;
		}
	}
	return {
		line,
		col: clamped - lastNewline
	};
}

/**
 * Splits SQL into individual statements respecting quotes and comments.
 */
export function splitSqlStatementsClient(input: string): string[] {
	const len = input.length;
	const statements: string[] = [];
	let start = 0;
	let i = 0;

	while (i < len) {
		const ch = input[i]!;
		const next = i + 1 < len ? input[i + 1]! : '';

		if (ch === '-' && next === '-') {
			i += 2;
			while (i < len && input[i] !== '\n') i += 1;
			continue;
		}
		if (ch === '/' && next === '*') {
			i += 2;
			while (i < len) {
				if (input[i] === '*' && i + 1 < len && input[i + 1] === '/') {
					i += 2;
					break;
				}
				i += 1;
			}
			continue;
		}
		if (ch === "'" || ch === '"' || ch === '`') {
			const quote = ch;
			i += 1;
			while (i < len) {
				if (input[i] === quote) {
					if (i + 1 < len && input[i + 1] === quote) i += 2;
					else {
						i += 1;
						break;
					}
				} else if (quote === "'" && input[i] === '\\' && i + 1 < len) {
					i += 2;
				} else {
					i += 1;
				}
			}
			continue;
		}
		if (ch === ';') {
			const slice = input.slice(start, i).trim();
			if (slice) statements.push(slice);
			i += 1;
			start = i;
			continue;
		}
		i += 1;
	}

	const tail = input.slice(start).trim();
	if (tail) statements.push(tail);
	return statements;
}

function extractTopLevelWords(stmt: string): string[] {
	const len = stmt.length;
	let i = 0;
	let depth = 0;
	const words: string[] = [];

	while (i < len) {
		const ch = stmt[i]!;
		const next = i + 1 < len ? stmt[i + 1]! : '';

		if (ch === '-' && next === '-') {
			i += 2;
			while (i < len && stmt[i] !== '\n') i += 1;
			continue;
		}
		if (ch === '/' && next === '*') {
			i += 2;
			while (i < len) {
				if (stmt[i] === '*' && i + 1 < len && stmt[i + 1] === '/') {
					i += 2;
					break;
				}
				i += 1;
			}
			continue;
		}
		if (ch === "'" || ch === '"' || ch === '`') {
			const quote = ch;
			i += 1;
			while (i < len) {
				if (stmt[i] === quote) {
					if (i + 1 < len && stmt[i + 1] === quote) i += 2;
					else {
						i += 1;
						break;
					}
				} else if (quote === "'" && stmt[i] === '\\' && i + 1 < len) {
					i += 2;
				} else {
					i += 1;
				}
			}
			continue;
		}
		if (ch === '(') {
			depth += 1;
			i += 1;
			continue;
		}
		if (ch === ')') {
			depth = Math.max(0, depth - 1);
			i += 1;
			continue;
		}
		if (isIdentStart(ch)) {
			const start = i;
			i += 1;
			while (i < len && isIdentPart(stmt[i]!)) i += 1;
			if (depth === 0) {
				words.push(stmt.slice(start, i).toUpperCase());
			}
			continue;
		}
		i += 1;
	}
	return words;
}

/**
 * Client-side mirror of backend destructive SQL detection.
 * Flags DROP, TRUNCATE, DELETE without WHERE, and UPDATE without WHERE.
 */
export function detectDestructiveSql(sql: string): DestructiveSqlWarning | null {
	for (const stmt of splitSqlStatementsClient(sql)) {
		const topLevel = extractTopLevelWords(stmt);
		const first = topLevel[0];
		if (!first) continue;

		const verb =
			first === 'WITH'
				? (topLevel.find((w) =>
						['SELECT', 'INSERT', 'UPDATE', 'DELETE', 'DROP', 'TRUNCATE'].includes(w)
					) ?? 'WITH')
				: first;

		const preview = stmt.length > 280 ? `${stmt.slice(0, 280)}…` : stmt;

		if (verb === 'DROP') {
			return {
				kind: 'drop',
				reason:
					'This statement executes a DROP operation that permanently removes database objects.',
				statementPreview: preview
			};
		}
		if (verb === 'TRUNCATE') {
			return {
				kind: 'truncate',
				reason:
					'This statement executes TRUNCATE and removes all rows from the target table.',
				statementPreview: preview
			};
		}
		if (verb === 'DELETE' && !topLevel.includes('WHERE')) {
			return {
				kind: 'unfilteredDelete',
				reason:
					'This DELETE statement has no WHERE clause and will delete every row in the table.',
				statementPreview: preview
			};
		}
		if (verb === 'UPDATE' && !topLevel.includes('WHERE')) {
			return {
				kind: 'unfilteredUpdate',
				reason:
					'This UPDATE statement has no WHERE clause and will modify every row in the table.',
				statementPreview: preview
			};
		}
	}
	return null;
}

/**
 * Formats an arbitrary SQL query result into RFC 4180 CSV (exports ALL rows, not just rendered cap).
 */
export function formatSqlResultCsv(
	columns: readonly string[],
	rows: readonly DbCellValue[][]
): string {
	const header = columns.map((c) => escapeCsvField(c)).join(',');
	const lines = [header];
	for (const row of rows) {
		const line = columns
			.map((_, idx) => {
				const v = row[idx];
				if (v === null || v === undefined) return '';
				return escapeCsvField(String(v));
			})
			.join(',');
		lines.push(line);
	}
	return lines.join('\r\n');
}

/**
 * Formats a single grid row as pretty-printed JSON ordered by table columns.
 */
export function formatRowAsJson(
	columns: readonly DbColumnDef[],
	row: Record<string, DbCellValue>
): string {
	const ordered: Record<string, DbCellValue> = {};
	const seen = new Set<string>();
	for (const col of columns) {
		seen.add(col.name);
		ordered[col.name] = row[col.name] ?? null;
	}
	for (const key of Object.keys(row)) {
		if (!seen.has(key)) {
			ordered[key] = row[key] ?? null;
		}
	}
	return JSON.stringify(ordered, null, 2);
}

/**
 * Formats a single cell value as a valid SQL literal, escaping single quotes (`''`) and `NULL`.
 * For MySQL / MariaDB, backslashes (`\`) are also escaped to `\\`.
 */
export function formatSqlLiteral(val: DbCellValue | undefined, engine?: DbEngine): string {
	if (val === null || val === undefined) return 'NULL';
	if (typeof val === 'boolean') return val ? 'TRUE' : 'FALSE';
	if (typeof val === 'number') {
		return Number.isFinite(val) ? String(val) : 'NULL';
	}
	let raw = String(val);
	if (engine === 'mysql' || engine === 'mariadb') {
		raw = raw.replaceAll('\\', '\\\\');
	}
	const escaped = raw.replaceAll("'", "''");
	return `'${escaped}'`;
}

/**
 * Quotes a SQL identifier according to the active database engine.
 */
export function quoteSqlIdent(ident: string, engine?: DbEngine): string {
	if (engine === 'mysql' || engine === 'mariadb') {
		return `\`${ident.replaceAll('`', '``')}\``;
	}
	return `"${ident.replaceAll('"', '""')}"`;
}

/**
 * Formats a row as an executable `INSERT INTO ... VALUES (...);` statement.
 */
export function formatRowAsInsertSql(params: {
	schema?: string;
	table: string;
	columns: readonly DbColumnDef[];
	row: Record<string, DbCellValue>;
	engine?: DbEngine;
}): string {
	const { schema, table, columns, row, engine } = params;
	const colNames =
		columns.length > 0 ? columns.map((c) => c.name) : Object.keys(row);
	const includeSchema = Boolean(
		schema && schema.trim() && !((engine === 'sqlite' || engine === 'libsql') && schema === 'main')
	);
	const target = includeSchema
		? `${quoteSqlIdent(schema!.trim(), engine)}.${quoteSqlIdent(table, engine)}`
		: quoteSqlIdent(table, engine);
	const quotedCols = colNames.map((name) => quoteSqlIdent(name, engine)).join(', ');
	const values = colNames.map((name) => formatSqlLiteral(row[name], engine)).join(', ');
	return `INSERT INTO ${target} (${quotedCols}) VALUES (${values});`;
}

// ============================================================================
// Lightweight Context-Aware SQL Autocomplete Ranking
// ============================================================================

export type SqlSuggestionKind = 'keyword' | 'function' | 'table' | 'column';

export interface SqlSuggestion {
	label: string;
	insertText: string;
	kind: SqlSuggestionKind;
	detail?: string;
	score: number;
}

export interface AutocompleteTableInfo {
	schema: string;
	name: string;
	columns?: readonly string[];
}

export interface AutocompleteResult {
	replaceStart: number;
	replaceEnd: number;
	items: SqlSuggestion[];
}

function isCursorInsideCommentOrString(sql: string, cursorOffset: number): boolean {
	let i = 0;
	const limit = Math.min(cursorOffset, sql.length);
	while (i < limit) {
		const ch = sql[i]!;
		const next = i + 1 < limit ? sql[i + 1]! : '';
		if (ch === '-' && next === '-') {
			i += 2;
			while (i < limit && sql[i] !== '\n') i += 1;
			if (i >= limit) return true;
			i += 1;
			continue;
		}
		if (ch === '/' && next === '*') {
			i += 2;
			let closed = false;
			while (i < limit) {
				if (sql[i] === '*' && i + 1 < limit && sql[i + 1] === '/') {
					i += 2;
					closed = true;
					break;
				}
				i += 1;
			}
			if (!closed) return true;
			continue;
		}
		if (ch === "'" || ch === '"' || ch === '`') {
			const quote = ch;
			i += 1;
			let closed = false;
			while (i < limit) {
				if (sql[i] === quote) {
					if (i + 1 < limit && sql[i + 1] === quote) {
						i += 2;
					} else {
						i += 1;
						closed = true;
						break;
					}
				} else if (quote === "'" && sql[i] === '\\' && i + 1 < limit) {
					i += 2;
				} else {
					i += 1;
				}
			}
			if (!closed) return true;
			continue;
		}
		i += 1;
	}
	return false;
}

function extractTableAliases(sql: string): Map<string, string> {
	const aliases = new Map<string, string>();
	const re =
		/\b(?:FROM|JOIN|UPDATE|INTO)\s+(?:[A-Za-z_][A-Za-z0-9_$]*\.)?([A-Za-z_][A-Za-z0-9_$]*)(?:\s+(?:AS\s+)?([A-Za-z_][A-Za-z0-9_$]*))?/gi;
	let match: RegExpExecArray | null;
	while ((match = re.exec(sql)) !== null) {
		const tableName = match[1];
		const maybeAlias = match[2];
		if (!tableName) continue;
		const tableLower = tableName.toLowerCase();
		aliases.set(tableLower, tableName);
		if (maybeAlias && !SQL_KEYWORDS.has(maybeAlias.toUpperCase())) {
			aliases.set(maybeAlias.toLowerCase(), tableName);
		}
	}
	return aliases;
}

function previousSqlWord(sql: string, beforeOffset: number): string {
	let i = beforeOffset - 1;
	while (i >= 0 && /\s/.test(sql[i]!)) i -= 1;
	const end = i + 1;
	while (i >= 0 && isIdentPart(sql[i]!)) i -= 1;
	return sql.slice(i + 1, end).toUpperCase();
}

function scoreMatch(candidate: string, prefixLower: string): number {
	if (!prefixLower) return 10;
	const lower = candidate.toLowerCase();
	if (lower === prefixLower) return 140;
	if (lower.startsWith(prefixLower)) return 100 - Math.min(20, candidate.length - prefixLower.length);
	const idx = lower.indexOf(prefixLower);
	if (idx > 0) return 50 - Math.min(20, idx);
	return 0;
}

const TABLE_CLAUSE_TRIGGERS = new Set(['FROM', 'JOIN', 'INTO', 'UPDATE', 'TABLE', 'TRUNCATE']);
const COLUMN_CLAUSE_TRIGGERS = new Set([
	'SELECT',
	'WHERE',
	'ON',
	'SET',
	'AND',
	'OR',
	'BY',
	'HAVING',
	'RETURNING'
]);

/**
 * Computes ranked schema-aware SQL autocomplete suggestions at `cursorOffset`.
 */
export function rankSqlSuggestions(params: {
	sql: string;
	cursorOffset: number;
	tables: readonly AutocompleteTableInfo[];
	columnsByTable?: Readonly<Record<string, readonly string[]>>;
	force?: boolean;
	limit?: number;
}): AutocompleteResult | null {
	const { sql, cursorOffset, tables, columnsByTable = {}, force = false, limit = 14 } = params;
	const clamped = Math.max(0, Math.min(cursorOffset, sql.length));

	if (isCursorInsideCommentOrString(sql, clamped)) {
		return null;
	}

	let tokenStart = clamped;
	while (tokenStart > 0) {
		const ch = sql[tokenStart - 1]!;
		if (isIdentPart(ch) || ch === '.') {
			tokenStart -= 1;
		} else {
			break;
		}
	}

	const rawToken = sql.slice(tokenStart, clamped);
	const dotIdx = rawToken.lastIndexOf('.');
	const hasQualifier = dotIdx >= 0;
	const qualifier = hasQualifier ? rawToken.slice(0, dotIdx) : '';
	const prefix = hasQualifier ? rawToken.slice(dotIdx + 1) : rawToken;
	const replaceStart = hasQualifier ? tokenStart + dotIdx + 1 : tokenStart;

	if (!force && !hasQualifier && prefix.length === 0) {
		return null;
	}

	const prefixLower = prefix.toLowerCase();
	const prevWord = previousSqlWord(sql, tokenStart);
	const aliases = extractTableAliases(sql);
	const suggestions: SqlSuggestion[] = [];
	const seen = new Set<string>();

	const addSuggestion = (item: SqlSuggestion) => {
		const key = `${item.kind}:${item.label.toLowerCase()}`;
		if (seen.has(key)) return;
		seen.add(key);
		suggestions.push(item);
	};

	const lookupColumns = (tbl: AutocompleteTableInfo): readonly string[] => {
		if (tbl.columns && tbl.columns.length > 0) return tbl.columns;
		const fqKey = `${tbl.schema}.${tbl.name}`;
		return columnsByTable[fqKey] ?? columnsByTable[tbl.name] ?? [];
	};

	if (hasQualifier) {
		const qLower = qualifier.toLowerCase();
		const aliasedTable = aliases.get(qLower)?.toLowerCase() ?? qLower;

		// Match schema.table
		for (const tbl of tables) {
			if (tbl.schema.toLowerCase() === qLower) {
				const matchScore = scoreMatch(tbl.name, prefixLower);
				if (matchScore > 0) {
					addSuggestion({
						label: tbl.name,
						insertText: tbl.name,
						kind: 'table',
						detail: tbl.schema,
						score: matchScore + 40
					});
				}
			}
		}

		// Match table.column or alias.column
		for (const tbl of tables) {
			const fq = `${tbl.schema}.${tbl.name}`.toLowerCase();
			if (tbl.name.toLowerCase() === aliasedTable || fq === qLower) {
				for (const col of lookupColumns(tbl)) {
					const matchScore = scoreMatch(col, prefixLower);
					if (matchScore > 0) {
						addSuggestion({
							label: col,
							insertText: col,
							kind: 'column',
							detail: tbl.name,
							score: matchScore + 50
						});
					}
				}
			}
		}
	} else {
		const tableBoost = TABLE_CLAUSE_TRIGGERS.has(prevWord) ? 35 : 0;
		const colBoost = COLUMN_CLAUSE_TRIGGERS.has(prevWord) ? 30 : 0;

		for (const tbl of tables) {
			const matchScore = scoreMatch(tbl.name, prefixLower);
			if (matchScore > 0) {
				addSuggestion({
					label: tbl.name,
					insertText: tbl.name,
					kind: 'table',
					detail: tbl.schema,
					score: matchScore + 15 + tableBoost
				});
			}

			// Prioritize columns from tables referenced in query
			const isReferenced = aliases.has(tbl.name.toLowerCase());
			for (const col of lookupColumns(tbl)) {
				const colScore = scoreMatch(col, prefixLower);
				if (colScore > 0) {
					addSuggestion({
						label: col,
						insertText: col,
						kind: 'column',
						detail: tbl.name,
						score: colScore + 10 + colBoost + (isReferenced ? 20 : 0)
					});
				}
			}
		}

		for (const kw of SQL_KEYWORDS) {
			const matchScore = scoreMatch(kw, prefixLower);
			if (matchScore > 0) {
				addSuggestion({
					label: kw,
					insertText: kw,
					kind: 'keyword',
					score: matchScore
				});
			}
		}

		for (const fn of SQL_FUNCTIONS) {
			const matchScore = scoreMatch(fn, prefixLower);
			if (matchScore > 0) {
				addSuggestion({
					label: `${fn}()`,
					insertText: `${fn}(`,
					kind: 'function',
					score: matchScore - 2
				});
			}
		}
	}

	if (suggestions.length === 0) {
		return null;
	}

	suggestions.sort((a, b) => b.score - a.score || a.label.localeCompare(b.label));
	return {
		replaceStart,
		replaceEnd: clamped,
		items: suggestions.slice(0, limit)
	};
}

const MONGO_OPERATORS = [
	'$match',
	'$group',
	'$sort',
	'$limit',
	'$project',
	'$unwind',
	'$gt',
	'$gte',
	'$lt',
	'$lte',
	'$in',
	'$nin',
	'$set',
	'$unset',
	'$eq',
	'$ne',
	'$regex',
	'$exists',
	'$and',
	'$or'
];

const MONGO_METHODS: { label: string; insert: string; detail: string }[] = [
	{ label: 'find({})', insert: 'find({})', detail: 'query' },
	{ label: 'findOne({})', insert: 'findOne({})', detail: 'single' },
	{ label: 'aggregate([])', insert: 'aggregate([])', detail: 'pipeline' },
	{ label: 'countDocuments({})', insert: 'countDocuments({})', detail: 'count' },
	{ label: 'insertOne({})', insert: 'insertOne({})', detail: 'write' },
	{ label: 'insertMany([])', insert: 'insertMany([])', detail: 'write' },
	{ label: 'updateOne({}, {$set: {}})', insert: 'updateOne({}, {$set: {}})', detail: 'write' },
	{ label: 'updateMany({}, {$set: {}})', insert: 'updateMany({}, {$set: {}})', detail: 'write' },
	{ label: 'deleteOne({})', insert: 'deleteOne({})', detail: 'delete' },
	{ label: 'deleteMany({})', insert: 'deleteMany({})', detail: 'delete' },
	{ label: 'sort({ _id: -1 })', insert: 'sort({ _id: -1 })', detail: 'cursor' },
	{ label: 'limit(25)', insert: 'limit(25)', detail: 'cursor' },
	{ label: 'skip(0)', insert: 'skip(0)', detail: 'cursor' }
];

/**
 * Computes schema-aware autocomplete suggestions for MongoDB mongosh and JSON commands.
 */
export function rankMongoSuggestions(params: {
	text: string;
	cursorOffset: number;
	tables: readonly AutocompleteTableInfo[];
	columnsByTable?: Readonly<Record<string, readonly string[]>>;
	force?: boolean;
	limit?: number;
}): AutocompleteResult | null {
	const { text, cursorOffset, tables, columnsByTable = {}, force = false, limit = 14 } = params;
	const clamped = Math.max(0, Math.min(cursorOffset, text.length));

	let tokenStart = clamped;
	while (tokenStart > 0) {
		const ch = text[tokenStart - 1]!;
		if (isIdentPart(ch) || ch === '.' || ch === '$') {
			tokenStart -= 1;
		} else {
			break;
		}
	}

	const rawToken = text.slice(tokenStart, clamped);
	const dotIdx = rawToken.lastIndexOf('.');
	const hasQualifier = dotIdx >= 0;
	const qualifier = hasQualifier ? rawToken.slice(0, dotIdx) : '';
	const prefix = hasQualifier ? rawToken.slice(dotIdx + 1) : rawToken;
	const replaceStart = hasQualifier ? tokenStart + dotIdx + 1 : tokenStart;

	if (!force && !hasQualifier && prefix.length === 0) {
		return null;
	}

	const prefixLower = prefix.toLowerCase();
	const suggestions: SqlSuggestion[] = [];
	const seen = new Set<string>();

	const add = (item: SqlSuggestion) => {
		const key = `${item.kind}:${item.label.toLowerCase()}`;
		if (seen.has(key)) return;
		seen.add(key);
		suggestions.push(item);
	};

	const afterDbRoot = qualifier.toLowerCase() === 'db';
	const afterDbCollection =
		qualifier.toLowerCase().startsWith('db.') && qualifier.length > 3;

	if (afterDbRoot) {
		for (const tbl of tables) {
			const matchScore = scoreMatch(tbl.name, prefixLower);
			if (matchScore > 0) {
				add({
					label: tbl.name,
					insertText: tbl.name,
					kind: 'table',
					detail: 'collection',
					score: matchScore + 50
				});
			}
		}
	} else if (afterDbCollection || qualifier.startsWith(')')) {
		for (const m of MONGO_METHODS) {
			const matchScore = scoreMatch(m.label, prefixLower);
			if (matchScore > 0) {
				add({
					label: m.label,
					insertText: m.insert,
					kind: 'function',
					detail: m.detail,
					score: matchScore + 45
				});
			}
		}
	} else {
		for (const op of MONGO_OPERATORS) {
			const matchScore = scoreMatch(op, prefixLower);
			if (matchScore > 0) {
				add({
					label: op,
					insertText: op,
					kind: 'keyword',
					detail: 'operator',
					score: matchScore + 25
				});
			}
		}
		for (const tbl of tables) {
			const matchScore = scoreMatch(tbl.name, prefixLower);
			if (matchScore > 0) {
				add({
					label: tbl.name,
					insertText: tbl.name,
					kind: 'table',
					detail: 'collection',
					score: matchScore + 15
				});
			}
			const cols =
				tbl.columns && tbl.columns.length > 0
					? tbl.columns
					: (columnsByTable[`${tbl.schema}.${tbl.name}`] ?? columnsByTable[tbl.name] ?? []);
			for (const col of cols) {
				const cScore = scoreMatch(col, prefixLower);
				if (cScore > 0) {
					add({
						label: col,
						insertText: col,
						kind: 'column',
						detail: tbl.name,
						score: cScore + 10
					});
				}
			}
		}
	}

	if (suggestions.length === 0) return null;
	suggestions.sort((a, b) => b.score - a.score || a.label.localeCompare(b.label));
	return {
		replaceStart,
		replaceEnd: clamped,
		items: suggestions.slice(0, limit)
	};
}
