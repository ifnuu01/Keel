import { keelClient, normalizeKeelError } from '$lib/ipc/client';
import type {
	DbConnectionProfile,
	DestructiveSqlWarning,
	ExplainMode,
	SaveSqlSnippetInput,
	ScriptCommitMode,
	ScriptProgress,
	SqlExecuteResponse,
	SqlExplainResponse,
	SqlHistoryEntry,
	SqlSnippet,
	TxMode
} from '$lib/ipc/contracts';
import { navStore } from '$lib/stores/navigation.svelte';
import {
	computeCursorPosition,
	detectDestructiveSql,
	formatSql,
	splitSqlStatementsClient
} from '$lib/utils/sql';

export const DEFAULT_SQL_ROW_LIMIT = 1000;
export const DEFAULT_SQL_TIMEOUT_SECS = 30;
const BATCH_SCRIPT_STATEMENT_THRESHOLD = 10;

export interface ScriptProgressState {
	done: number;
	total: number;
	affectedRows: number;
}

export type HistoryDrawerTab = 'history' | 'snippets';
export type SqlResultViewMode = 'results' | 'explain';

export interface SqlConsoleTab {
	id: string;
	title: string;
	connId: string;
	dbName: string | null;
	sql: string;
	selectionStart: number;
	selectionEnd: number;
	cursorLine: number;
	cursorCol: number;
	running: boolean;
	explaining: boolean;
	cancelling: boolean;
	txMode: TxMode;
	rowLimit: number;
	timeoutSecs: number;
	scriptProgress: ScriptProgressState | null;
	result: SqlExecuteResponse | null;
	explainResult: SqlExplainResponse | null;
	resultViewMode: SqlResultViewMode;
	error: string | null;
	lastExecutedSql: string | null;
}

function warningTitle(kind: DestructiveSqlWarning['kind']): string {
	switch (kind) {
		case 'drop':
			return 'Confirm DROP Statement';
		case 'truncate':
			return 'Confirm TRUNCATE Statement';
		case 'unfilteredDelete':
			return 'Confirm Unfiltered DELETE';
		case 'unfilteredUpdate':
			return 'Confirm Unfiltered UPDATE';
	}
}

function buildDestructiveConfirmMessage(warning: DestructiveSqlWarning): string {
	return `${warning.reason}\n\nStatement preview:\n${warning.statementPreview}`;
}

function defaultStarterSql(conn: DbConnectionProfile): string {
	if (conn.engine === 'redis') {
		return 'PING';
	}
	if (conn.engine === 'mongodb') {
		return '// Ctrl+Enter to run (mongosh or JSON command)\ndb.products.find({}).limit(25)';
	}
	if (conn.engine === 'postgres') {
		return '-- Ctrl+Enter to run, or highlight a statement to Run Selected\nSELECT current_database() AS database, NOW() AS server_time;';
	}
	if (conn.engine === 'mysql' || conn.engine === 'mariadb') {
		return '-- Ctrl+Enter to run, or highlight a statement to Run Selected\nSELECT DATABASE() AS current_db, NOW() AS server_time;';
	}
	return "-- Ctrl+Enter to run, or highlight a statement to Run Selected\nSELECT sqlite_version() AS version, datetime('now') AS server_time;";
}

class SqlConsoleStore {
	tabs = $state<SqlConsoleTab[]>([]);
	activeTabId = $state<string>('');
	availableDatabases = $state<string[]>([]);
	loadingDatabases = $state<boolean>(false);
	resultPaneHeight = $state<number>(240);
	history = $state<SqlHistoryEntry[]>([]);
	loadingHistory = $state<boolean>(false);
	historySearch = $state<string>('');
	snippets = $state<SqlSnippet[]>([]);
	loadingSnippets = $state<boolean>(false);
	snippetSearch = $state<string>('');
	historyDrawerOpen = $state<boolean>(false);
	historyDrawerTab = $state<HistoryDrawerTab>('history');
	historyDrawerWidth = $state<number>(340);

	private tabCounterByConn = new Map<string, number>();
	private lastSyncedConnId = '';
	private historySeq = 0;
	private snippetsSeq = 0;

	activeTab = $derived<SqlConsoleTab | null>(
		this.tabs.find((t) => t.id === this.activeTabId) ?? null
	);

	tabsForConnection(connId: string): SqlConsoleTab[] {
		return this.tabs.filter((t) => t.connId === connId);
	}

	private nextTabTitle(connId: string, reset = false): string {
		const next = reset ? 1 : (this.tabCounterByConn.get(connId) ?? 0) + 1;
		this.tabCounterByConn.set(connId, next);
		return `Query ${next}`;
	}

	private makeTab(conn: DbConnectionProfile, starterSql?: string, resetCounter = false): SqlConsoleTab {
		const id = `sql-tab-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
		const dbName = conn.database.trim() ? conn.database.trim() : null;
		const sql = starterSql ?? '';
		return {
			id,
			title: this.nextTabTitle(conn.id, resetCounter),
			connId: conn.id,
			dbName,
			sql,
			selectionStart: 0,
			selectionEnd: 0,
			cursorLine: 1,
			cursorCol: 1,
			running: false,
			explaining: false,
			cancelling: false,
			txMode: 'auto',
			rowLimit: DEFAULT_SQL_ROW_LIMIT,
			timeoutSecs: DEFAULT_SQL_TIMEOUT_SECS,
			scriptProgress: null,
			result: null,
			explainResult: null,
			resultViewMode: 'results',
			error: null,
			lastExecutedSql: null
		};
	}

	syncForConnection(conn: DbConnectionProfile | null): void {
		if (!conn) return;

		const connTabs = this.tabs.filter((t) => t.connId === conn.id);
		if (connTabs.length === 0) {
			const fresh = this.makeTab(conn, defaultStarterSql(conn), true);
			this.tabs = [...this.tabs, fresh];
			this.activeTabId = fresh.id;
			void keelClient.dbSqlSetTabDatabase(fresh.id, conn.id, fresh.dbName).catch(() => {
				// Best-effort backend session registration
			});
		} else if (!connTabs.some((t) => t.id === this.activeTabId)) {
			this.activeTabId = connTabs[0]!.id;
		}

		if (this.lastSyncedConnId !== conn.id) {
			this.lastSyncedConnId = conn.id;
			void this.refreshDatabases(conn.id);
			void this.loadHistory(conn.id, this.historySearch);
			void this.loadSnippets(this.snippetSearch);
		}
	}

	async loadHistory(connId: string, search = this.historySearch): Promise<void> {
		const seq = ++this.historySeq;
		this.historySearch = search;
		this.loadingHistory = true;
		try {
			const entries = await keelClient.dbSqlListHistory(connId, search, 200);
			if (seq !== this.historySeq) return;
			this.history = entries;
		} catch {
			if (seq !== this.historySeq) return;
			this.history = [];
		} finally {
			if (seq === this.historySeq) {
				this.loadingHistory = false;
			}
		}
	}

	async deleteHistoryEntry(connId: string, entryId: string): Promise<void> {
		try {
			await keelClient.dbSqlDeleteHistoryEntry(connId, entryId);
			this.history = this.history.filter((e) => e.id !== entryId);
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			navStore.pushToast({
				tone: 'warning',
				title: 'Could not delete history entry',
				detail: err.message
			});
		}
	}

	async clearHistory(connId: string): Promise<void> {
		try {
			await keelClient.dbSqlClearHistory(connId);
			this.history = [];
			navStore.pushToast({
				tone: 'info',
				title: 'Query history cleared',
				durationMs: 2200
			});
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			navStore.pushToast({
				tone: 'danger',
				title: 'Failed to clear query history',
				detail: err.message
			});
		}
	}

	async loadSnippets(search = this.snippetSearch): Promise<void> {
		const seq = ++this.snippetsSeq;
		this.snippetSearch = search;
		this.loadingSnippets = true;
		try {
			const list = await keelClient.dbSqlListSnippets(null, search);
			if (seq !== this.snippetsSeq) return;
			this.snippets = list;
		} catch {
			if (seq !== this.snippetsSeq) return;
			this.snippets = [];
		} finally {
			if (seq === this.snippetsSeq) {
				this.loadingSnippets = false;
			}
		}
	}

	async saveSnippet(input: SaveSqlSnippetInput): Promise<SqlSnippet | null> {
		try {
			const saved = await keelClient.dbSqlSaveSnippet(input);
			await this.loadSnippets(this.snippetSearch);
			navStore.pushToast({
				tone: 'success',
				title: input.id ? 'Snippet updated' : 'Snippet saved',
				detail: saved.name,
				durationMs: 2200
			});
			return saved;
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			navStore.pushToast({
				tone: 'danger',
				title: 'Could not save snippet',
				detail: err.detail ? `${err.message}: ${err.detail}` : err.message
			});
			return null;
		}
	}

	async deleteSnippet(snippetId: string): Promise<void> {
		try {
			await keelClient.dbSqlDeleteSnippet(snippetId);
			this.snippets = this.snippets.filter((s) => s.id !== snippetId);
			navStore.pushToast({
				tone: 'info',
				title: 'Snippet deleted',
				durationMs: 2000
			});
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			navStore.pushToast({
				tone: 'danger',
				title: 'Could not delete snippet',
				detail: err.message
			});
		}
	}

	insertSqlIntoActiveTab(snippetSql: string, mode: 'insert' | 'replace' = 'insert'): void {
		const tab = this.activeTab;
		if (!tab) return;
		if (mode === 'replace' || !tab.sql.trim()) {
			const next = snippetSql;
			this.updateTabSql(tab.id, next, next.length, next.length);
			return;
		}
		const start = Math.max(0, Math.min(tab.selectionStart, tab.sql.length));
		const end = Math.max(start, Math.min(tab.selectionEnd, tab.sql.length));
		const before = tab.sql.slice(0, start);
		const after = tab.sql.slice(end);
		const prefixSep = before.length > 0 && !before.endsWith('\n') ? '\n' : '';
		const suffixSep = after.length > 0 && !after.startsWith('\n') ? '\n' : '';
		const inserted = `${prefixSep}${snippetSql}${suffixSep}`;
		const nextSql = `${before}${inserted}${after}`;
		const nextCursor = before.length + inserted.length;
		this.updateTabSql(tab.id, nextSql, nextCursor, nextCursor);
	}

	setTabResultViewMode(tabId: string, mode: SqlResultViewMode): void {
		this.tabs = this.tabs.map((t) => (t.id === tabId ? { ...t, resultViewMode: mode } : t));
	}

	openHistoryDrawer(tab: HistoryDrawerTab): void {
		this.historyDrawerTab = tab;
		this.historyDrawerOpen = true;
	}

	toggleHistoryDrawer(): void {
		this.historyDrawerOpen = !this.historyDrawerOpen;
	}

	async refreshDatabases(connId: string): Promise<void> {
		this.loadingDatabases = true;
		try {
			const dbs = await keelClient.dbSqlListDatabases(connId);
			this.availableDatabases = dbs;
		} catch {
			this.availableDatabases = [];
		} finally {
			this.loadingDatabases = false;
		}
	}

	newTab(conn: DbConnectionProfile): SqlConsoleTab {
		const fresh = this.makeTab(conn, '');
		this.tabs = [...this.tabs, fresh];
		this.activeTabId = fresh.id;
		void keelClient.dbSqlSetTabDatabase(fresh.id, conn.id, fresh.dbName).catch(() => {
			// Best-effort backend session registration
		});
		return fresh;
	}

	selectTab(tabId: string): void {
		if (this.tabs.some((t) => t.id === tabId)) {
			this.activeTabId = tabId;
		}
	}

	closeTab(tabId: string, conn: DbConnectionProfile | null): void {
		const target = this.tabs.find((t) => t.id === tabId);
		if (!target) return;

		void keelClient.dbSqlCloseTab(tabId).catch(() => {
			// Best-effort backend session cleanup
		});

		const connTabs = this.tabs.filter((t) => t.connId === target.connId);
		const idxInConn = connTabs.findIndex((t) => t.id === tabId);
		const remainingAll = this.tabs.filter((t) => t.id !== tabId);
		const remainingConn = remainingAll.filter((t) => t.connId === target.connId);

		// Closing the last remaining tab resets to a clean blank tab
		if (remainingConn.length === 0 && conn) {
			const clean = this.makeTab(conn, '', true);
			this.tabs = [...remainingAll, clean];
			this.activeTabId = clean.id;
			void keelClient.dbSqlSetTabDatabase(clean.id, conn.id, clean.dbName).catch(() => {});
			return;
		}

		this.tabs = remainingAll;
		if (this.activeTabId === tabId) {
			const fallback =
				remainingConn[Math.min(idxInConn, remainingConn.length - 1)] ?? remainingConn[0] ?? null;
			this.activeTabId = fallback?.id ?? '';
		}
	}

	renameTab(tabId: string, nextTitle: string): void {
		const cleaned = nextTitle.trim();
		if (!cleaned) return;
		this.tabs = this.tabs.map((t) => (t.id === tabId ? { ...t, title: cleaned } : t));
	}

	updateTabSql(tabId: string, sql: string, selStart?: number, selEnd?: number): void {
		this.tabs = this.tabs.map((t) => {
			if (t.id !== tabId) return t;
			const start = selStart ?? t.selectionStart;
			const end = selEnd ?? t.selectionEnd;
			const pos = computeCursorPosition(sql, start);
			return {
				...t,
				sql,
				selectionStart: start,
				selectionEnd: end,
				cursorLine: pos.line,
				cursorCol: pos.col
			};
		});
	}

	updateTabSelection(tabId: string, selStart: number, selEnd: number): void {
		this.tabs = this.tabs.map((t) => {
			if (t.id !== tabId) return t;
			const pos = computeCursorPosition(t.sql, selStart);
			return {
				...t,
				selectionStart: selStart,
				selectionEnd: selEnd,
				cursorLine: pos.line,
				cursorCol: pos.col
			};
		});
	}

	formatTabSql(tabId: string, engine?: DbConnectionProfile['engine'] | null): void {
		const tab = this.tabs.find((t) => t.id === tabId);
		if (!tab || !tab.sql.trim()) return;
		if (engine === 'mongodb') {
			const trimmed = tab.sql.trim();
			if (trimmed.startsWith('{')) {
				try {
					const pretty = JSON.stringify(JSON.parse(trimmed), null, 2);
					this.updateTabSql(tabId, pretty, pretty.length, pretty.length);
					return;
				} catch {
					navStore.pushToast({
						tone: 'warning',
						title: 'JSON format error',
						detail: 'Check quotes, brackets, or trailing commas before formatting.'
					});
					return;
				}
			}
			// Keep mongosh queries intact (normalize outer whitespace/blank lines without uppercasing keywords)
			const normalized = trimmed.replace(/\r\n/g, '\n');
			this.updateTabSql(tabId, normalized, normalized.length, normalized.length);
			return;
		}
		const formatted = formatSql(tab.sql);
		this.updateTabSql(tabId, formatted, formatted.length, formatted.length);
	}

	clearTabSql(tabId: string): void {
		this.updateTabSql(tabId, '', 0, 0);
	}

	setTabTxMode(tabId: string, txMode: TxMode): void {
		this.tabs = this.tabs.map((t) => (t.id === tabId ? { ...t, txMode } : t));
	}

	setTabRowLimit(tabId: string, rowLimit: number): void {
		const clamped = Math.max(1, Math.min(10_000, Math.trunc(rowLimit)));
		this.tabs = this.tabs.map((t) => (t.id === tabId ? { ...t, rowLimit: clamped } : t));
	}

	async cancelTabSql(tabId: string): Promise<void> {
		const tab = this.tabs.find((t) => t.id === tabId);
		if (!tab || !tab.running || tab.cancelling) return;
		this.tabs = this.tabs.map((t) => (t.id === tabId ? { ...t, cancelling: true } : t));
		try {
			await keelClient.dbSqlCancel(tabId);
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			navStore.pushToast({
				tone: 'warning',
				title: 'Cancel request failed',
				detail: err.message
			});
			this.tabs = this.tabs.map((t) => (t.id === tabId ? { ...t, cancelling: false } : t));
		}
	}

	async setTabDatabase(tabId: string, connId: string, dbName: string | null): Promise<void> {
		const normalized = dbName?.trim() ? dbName.trim() : null;
		this.tabs = this.tabs.map((t) => (t.id === tabId ? { ...t, dbName: normalized } : t));
		try {
			await keelClient.dbSqlSetTabDatabase(tabId, connId, normalized);
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			navStore.pushToast({
				tone: 'warning',
				title: 'Could not switch tab database',
				detail: err.message
			});
		}
	}

	getSelectedSlice(tab: SqlConsoleTab): string {
		if (tab.selectionEnd <= tab.selectionStart) return '';
		return tab.sql.slice(tab.selectionStart, tab.selectionEnd).trim();
	}

	async runTabSql(tabId: string, conn: DbConnectionProfile): Promise<void> {
		const tab = this.tabs.find((t) => t.id === tabId);
		if (!tab || tab.running) return;

		const selectedSlice = this.getSelectedSlice(tab);
		const sqlToRun = selectedSlice.length > 0 ? selectedSlice : tab.sql.trim();
		if (!sqlToRun) {
			navStore.pushToast({
				tone: 'info',
				title: 'Nothing to execute',
				detail: 'Write a SQL query in the editor first.'
			});
			return;
		}

		// Client-side pre-check for destructive SQL (mirrored & enforced on Rust backend too)
		let confirmedDestructive = false;
		const localWarning = detectDestructiveSql(sqlToRun);
		if (localWarning) {
			const accepted = await navStore.confirm({
				title: warningTitle(localWarning.kind),
				message: buildDestructiveConfirmMessage(localWarning),
				confirmLabel: 'Run Destructive SQL',
				cancelLabel: 'Cancel',
				danger: true
			});
			if (!accepted) return;
			confirmedDestructive = true;
		}

		const statements = splitSqlStatementsClient(sqlToRun);
		const isBulkScript =
			conn.engine !== 'redis' &&
			conn.engine !== 'mongodb' &&
			statements.length >= BATCH_SCRIPT_STATEMENT_THRESHOLD &&
			!statements.some((s) => /^(\\|USE\b|SHOW\s+DATABASES\b)/i.test(s.trim())) &&
			statements.some(
				(s) => !/^(SELECT|SHOW|DESCRIBE|DESC|EXPLAIN|PRAGMA|VALUES|TABLE|WITH)\b/i.test(s.trim())
			);

		if (isBulkScript) {
			await this.runTabScript(tabId, conn, sqlToRun, confirmedDestructive);
			return;
		}

		this.tabs = this.tabs.map((t) =>
			t.id === tabId
				? {
						...t,
						running: true,
						cancelling: false,
						scriptProgress: null,
						resultViewMode: 'results',
						error: null,
						lastExecutedSql: sqlToRun
					}
				: t
		);

		try {
			let response = await keelClient.dbSqlExecute({
				tabId: tab.id,
				connectionId: conn.id,
				dbName: tab.dbName,
				sql: sqlToRun,
				confirmedDestructive,
				rowLimit: tab.rowLimit,
				txMode: tab.txMode,
				timeoutSecs: tab.timeoutSecs
			});

			// Backend defense-in-depth confirmation gate
			if (response.requiresConfirmation && response.destructiveWarning) {
				const accepted = await navStore.confirm({
					title: warningTitle(response.destructiveWarning.kind),
					message: buildDestructiveConfirmMessage(response.destructiveWarning),
					confirmLabel: 'Run Destructive SQL',
					cancelLabel: 'Cancel',
					danger: true
				});
				if (!accepted) {
					this.tabs = this.tabs.map((t) =>
						t.id === tabId ? { ...t, running: false, cancelling: false } : t
					);
					return;
				}
				response = await keelClient.dbSqlExecute({
					tabId: tab.id,
					connectionId: conn.id,
					dbName: tab.dbName,
					sql: sqlToRun,
					confirmedDestructive: true,
					rowLimit: tab.rowLimit,
					txMode: tab.txMode,
					timeoutSecs: tab.timeoutSecs
				});
			}

			// Update ONLY this tab's isolated dbName and result
			this.tabs = this.tabs.map((t) =>
				t.id === tabId
					? {
							...t,
							running: false,
							cancelling: false,
							dbName: response.activeDb,
							result: response,
							error: response.error
						}
					: t
			);

			if (response.switchedDatabase && response.activeDb) {
				navStore.pushToast({
					tone: 'success',
					title: `Tab switched to ${response.activeDb}`,
					detail: 'Other SQL tabs remain isolated on their own database.'
				});
				void this.refreshDatabases(conn.id);
			}
			void this.loadHistory(conn.id, this.historySearch);
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			const message = err.detail ? `${err.message}: ${err.detail}` : err.message;
			this.tabs = this.tabs.map((t) =>
				t.id === tabId
					? { ...t, running: false, cancelling: false, scriptProgress: null, error: message }
					: t
			);
			void this.loadHistory(conn.id, this.historySearch);
		}
	}

	async explainTabSql(
		tabId: string,
		conn: DbConnectionProfile,
		mode: ExplainMode = 'plan'
	): Promise<void> {
		const tab = this.tabs.find((t) => t.id === tabId);
		if (!tab || tab.running || tab.explaining) return;

		const selectedSlice = this.getSelectedSlice(tab);
		const sqlToExplain = selectedSlice.length > 0 ? selectedSlice : tab.sql.trim();
		if (!sqlToExplain) {
			navStore.pushToast({
				tone: 'info',
				title: 'Nothing to explain',
				detail: 'Write or highlight a SQL statement first.'
			});
			return;
		}

		this.tabs = this.tabs.map((t) =>
			t.id === tabId
				? { ...t, explaining: true, resultViewMode: 'explain', error: null }
				: t
		);

		try {
			let response = await keelClient.dbSqlExplain({
				tabId: tab.id,
				connectionId: conn.id,
				dbName: tab.dbName,
				sql: sqlToExplain,
				mode,
				confirmedDestructive: false,
				timeoutSecs: tab.timeoutSecs
			});

			if (response.requiresConfirmation && response.destructiveWarning) {
				const accepted = await navStore.confirm({
					title: 'Confirm EXPLAIN ANALYZE',
					message: `${response.destructiveWarning.reason}\n\nStatement preview:\n${response.destructiveWarning.statementPreview}`,
					confirmLabel: 'Run EXPLAIN ANALYZE',
					cancelLabel: 'Cancel',
					danger: true
				});
				if (!accepted) {
					this.tabs = this.tabs.map((t) =>
						t.id === tabId ? { ...t, explaining: false } : t
					);
					return;
				}
				response = await keelClient.dbSqlExplain({
					tabId: tab.id,
					connectionId: conn.id,
					dbName: tab.dbName,
					sql: sqlToExplain,
					mode,
					confirmedDestructive: true,
					timeoutSecs: tab.timeoutSecs
				});
			}

			this.tabs = this.tabs.map((t) =>
				t.id === tabId
					? {
							...t,
							explaining: false,
							resultViewMode: 'explain',
							explainResult: response
						}
					: t
			);
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			const message = err.detail ? `${err.message}: ${err.detail}` : err.message;
			this.tabs = this.tabs.map((t) =>
				t.id === tabId
					? {
							...t,
							explaining: false,
							resultViewMode: 'explain',
							explainResult: {
								tabId: tab.id,
								activeDb: tab.dbName,
								engine: conn.engine,
								mode,
								explainedSql: '',
								targetStatement: sqlToExplain,
								columns: [],
								rows: [],
								planLines: [],
								durationMs: 0,
								notice: null,
								error: message,
								requiresConfirmation: false,
								destructiveWarning: null
							}
						}
					: t
			);
		}
	}

	async runTabScript(
		tabId: string,
		conn: DbConnectionProfile,
		sqlToRun: string,
		confirmedDestructive: boolean,
		commitMode: ScriptCommitMode = { mode: 'atomic' }
	): Promise<void> {
		const tab = this.tabs.find((t) => t.id === tabId);
		if (!tab) return;

		this.tabs = this.tabs.map((t) =>
			t.id === tabId
				? {
						...t,
						running: true,
						cancelling: false,
						scriptProgress: { done: 0, total: 0, affectedRows: 0 },
						error: null,
						lastExecutedSql: sqlToRun
					}
				: t
		);

		const onProgress = (ev: ScriptProgress) => {
			if (ev.event === 'started') {
				this.tabs = this.tabs.map((t) =>
					t.id === tabId
						? { ...t, scriptProgress: { done: 0, total: ev.total, affectedRows: 0 } }
						: t
				);
			} else if (ev.event === 'batch') {
				this.tabs = this.tabs.map((t) =>
					t.id === tabId
						? {
								...t,
								scriptProgress: {
									done: ev.done,
									total: ev.total,
									affectedRows: ev.affectedRows
								}
							}
						: t
				);
			}
		};

		try {
			let summary = await keelClient.dbSqlRunScript(
				{
					tabId: tab.id,
					connectionId: conn.id,
					dbName: tab.dbName,
					sql: sqlToRun,
					confirmedDestructive,
					commitMode,
					batchTimeoutSecs: tab.timeoutSecs
				},
				onProgress
			);

			if (summary.requiresConfirmation && summary.destructiveWarning) {
				const accepted = await navStore.confirm({
					title: warningTitle(summary.destructiveWarning.kind),
					message: buildDestructiveConfirmMessage(summary.destructiveWarning),
					confirmLabel: 'Run Destructive SQL',
					cancelLabel: 'Cancel',
					danger: true
				});
				if (!accepted) {
					this.tabs = this.tabs.map((t) =>
						t.id === tabId
							? { ...t, running: false, cancelling: false, scriptProgress: null }
							: t
					);
					return;
				}
				summary = await keelClient.dbSqlRunScript(
					{
						tabId: tab.id,
						connectionId: conn.id,
						dbName: tab.dbName,
						sql: sqlToRun,
						confirmedDestructive: true,
						commitMode,
						batchTimeoutSecs: tab.timeoutSecs
					},
					onProgress
				);
			}

			const response: SqlExecuteResponse = {
				tabId: summary.tabId,
				activeDb: summary.activeDb,
				switchedDatabase: false,
				columns: [],
				rows: [],
				affectedRows: summary.affectedRows,
				durationMs: summary.durationMs,
				message: summary.error
					? null
					: `Executed ${summary.executedStatements.toLocaleString()} statement${summary.executedStatements === 1 ? '' : 's'} (${summary.affectedRows.toLocaleString()} row${summary.affectedRows === 1 ? '' : 's'} affected)`,
				error: summary.error,
				requiresConfirmation: false,
				destructiveWarning: null
			};

			this.tabs = this.tabs.map((t) =>
				t.id === tabId
					? {
							...t,
							running: false,
							cancelling: false,
							scriptProgress: null,
							dbName: summary.activeDb,
							result: response,
							resultViewMode: 'results',
							error: summary.error
						}
					: t
			);
			void this.loadHistory(conn.id, this.historySearch);
		} catch (rawErr: unknown) {
			const err = normalizeKeelError(rawErr);
			const message = err.detail ? `${err.message}: ${err.detail}` : err.message;
			this.tabs = this.tabs.map((t) =>
				t.id === tabId
					? { ...t, running: false, cancelling: false, scriptProgress: null, error: message }
					: t
			);
			void this.loadHistory(conn.id, this.historySearch);
		}
	}
}

export const sqlConsoleStore = new SqlConsoleStore();
