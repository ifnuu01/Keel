<script lang="ts">
	import {
		BookmarkPlus,
		Check,
		Clock,
		Code2,
		CornerDownLeft,
		Pencil,
		Plus,
		Search,
		Trash2,
		X
	} from 'lucide-svelte';
	import type { DbConnectionProfile, SqlHistoryEntry, SqlSnippet } from '$lib/ipc/contracts';
	import { navStore } from '$lib/stores/navigation.svelte';
	import { sqlConsoleStore } from '$lib/stores/sqlConsole.svelte';

	interface Props {
		connection: DbConnectionProfile | null;
		activeSql: string;
		selectedSql: string;
		onInsertSql: (sql: string, mode: 'insert' | 'replace') => void;
		onClose: () => void;
	}

	let { connection, activeSql, selectedSql, onInsertSql, onClose }: Props = $props();

	let snippetFormOpen = $state<boolean>(false);
	let editingSnippetId = $state<string | null>(null);
	let snippetName = $state<string>('');
	let snippetDescription = $state<string>('');
	let snippetSql = $state<string>('');
	let savingSnippet = $state<boolean>(false);
	let loadedEntryId = $state<string | null>(null);

	const activeDrawerTab = $derived(sqlConsoleStore.historyDrawerTab);

	function formatTimestamp(ms: number): string {
		if (!ms) return '';
		try {
			return new Date(ms).toLocaleTimeString([], {
				hour: '2-digit',
				minute: '2-digit',
				second: '2-digit'
			});
		} catch {
			return '';
		}
	}

	function handleHistorySearchInput(event: Event): void {
		const value = (event.currentTarget as HTMLInputElement).value;
		if (connection) {
			void sqlConsoleStore.loadHistory(connection.id, value);
		} else {
			sqlConsoleStore.historySearch = value;
		}
	}

	function handleSnippetSearchInput(event: Event): void {
		const value = (event.currentTarget as HTMLInputElement).value;
		void sqlConsoleStore.loadSnippets(value);
	}

	async function handleClearHistory(): Promise<void> {
		if (!connection || sqlConsoleStore.history.length === 0) return;
		const accepted = await navStore.confirm({
			title: 'Clear Query History',
			message: `Remove all ${sqlConsoleStore.history.length} recorded query history entries for "${connection.name}"?`,
			confirmLabel: 'Clear History',
			cancelLabel: 'Cancel',
			danger: true
		});
		if (!accepted) return;
		await sqlConsoleStore.clearHistory(connection.id);
	}

	function openNewSnippetForm(prefillSql?: string): void {
		editingSnippetId = null;
		snippetName = '';
		snippetDescription = '';
		snippetSql = (prefillSql ?? (selectedSql || activeSql)).trim();
		snippetFormOpen = true;
		sqlConsoleStore.historyDrawerTab = 'snippets';
	}

	function openEditSnippetForm(snippet: SqlSnippet): void {
		editingSnippetId = snippet.id;
		snippetName = snippet.name;
		snippetDescription = snippet.description ?? '';
		snippetSql = snippet.sql;
		snippetFormOpen = true;
	}

	function closeSnippetForm(): void {
		snippetFormOpen = false;
		editingSnippetId = null;
		snippetName = '';
		snippetDescription = '';
		snippetSql = '';
	}

	async function handleSaveSnippet(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		if (savingSnippet) return;
		savingSnippet = true;
		try {
			const saved = await sqlConsoleStore.saveSnippet({
				id: editingSnippetId,
				name: snippetName,
				sql: snippetSql,
				description: snippetDescription || null,
				connectionId: null,
				engine: connection?.engine ?? null
			});
			if (saved) {
				closeSnippetForm();
			}
		} finally {
			savingSnippet = false;
		}
	}

	async function handleDeleteSnippet(snippet: SqlSnippet): Promise<void> {
		const accepted = await navStore.confirm({
			title: 'Delete Saved Snippet',
			message: `Delete snippet "${snippet.name}"? This cannot be undone.`,
			confirmLabel: 'Delete',
			cancelLabel: 'Cancel',
			danger: true
		});
		if (!accepted) return;
		await sqlConsoleStore.deleteSnippet(snippet.id);
	}

	function handleUseHistoryEntry(entry: SqlHistoryEntry, mode: 'insert' | 'replace'): void {
		onInsertSql(entry.sql, mode);
		loadedEntryId = entry.id;
		setTimeout(() => {
			if (loadedEntryId === entry.id) loadedEntryId = null;
		}, 1200);
	}
</script>

<aside
	aria-label="SQL History and Snippets"
	class="flex h-full min-h-0 flex-col border-l border-[var(--k-border)] bg-[var(--k-surface-sub)]"
>
	<!-- Panel Header & Sub-Tabs -->
	<div class="flex items-center justify-between gap-2 border-b border-[var(--k-border)] px-3 py-2 shrink-0">
		<div role="tablist" aria-label="History and Snippets tabs" class="inline-flex items-center gap-1 rounded-[7px] bg-[var(--k-surface)] border border-[var(--k-border)] p-0.5">
			<button
				type="button"
				role="tab"
				aria-selected={activeDrawerTab === 'history'}
				onclick={() => {
					sqlConsoleStore.historyDrawerTab = 'history';
				}}
				class="inline-flex items-center gap-1.5 rounded-[5px] px-2.5 py-1 text-[11.5px] font-medium transition-colors cursor-pointer {activeDrawerTab ===
				'history'
					? 'bg-[var(--k-accent-soft)] text-[var(--k-accent)]'
					: 'text-[var(--k-muted)] hover:text-[var(--k-text)]'}"
			>
				<Clock size={12} />
				<span>History</span>
				<span class="text-[10.5px] opacity-75 tabular-nums">({sqlConsoleStore.history.length})</span>
			</button>
			<button
				type="button"
				role="tab"
				aria-selected={activeDrawerTab === 'snippets'}
				onclick={() => {
					sqlConsoleStore.historyDrawerTab = 'snippets';
				}}
				class="inline-flex items-center gap-1.5 rounded-[5px] px-2.5 py-1 text-[11.5px] font-medium transition-colors cursor-pointer {activeDrawerTab ===
				'snippets'
					? 'bg-[var(--k-accent-soft)] text-[var(--k-accent)]'
					: 'text-[var(--k-muted)] hover:text-[var(--k-text)]'}"
			>
				<Code2 size={12} />
				<span>Snippets</span>
				<span class="text-[10.5px] opacity-75 tabular-nums">({sqlConsoleStore.snippets.length})</span>
			</button>
		</div>

		<button
			type="button"
			onclick={onClose}
			title="Close History & Snippets panel"
			aria-label="Close History and Snippets panel"
			class="flex h-6 w-6 items-center justify-center rounded-[5px] text-[var(--k-muted)] hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)] cursor-pointer"
		>
			<X size={13} />
		</button>
	</div>

	{#if activeDrawerTab === 'history'}
		<!-- History Search & Clear Bar -->
		<div class="border-b border-[var(--k-border)] px-3 py-2 space-y-2 shrink-0">
			<div class="relative flex items-center">
				<Search size={13} class="pointer-events-none absolute left-2.5 text-[var(--k-muted)]" />
				<input
					type="search"
					value={sqlConsoleStore.historySearch}
					oninput={handleHistorySearchInput}
					placeholder="Search query history…"
					aria-label="Search query history"
					class="w-full h-7 rounded-[6px] border border-[var(--k-border)] bg-[var(--k-surface)] pl-7 pr-2.5 text-[12px] text-[var(--k-text)] placeholder:text-[var(--k-muted)] focus:border-[var(--k-accent)] focus:outline-none"
				/>
			</div>
			<div class="flex items-center justify-between text-[11px] text-[var(--k-muted)]">
				<span class="truncate">
					{connection ? `${connection.name} · max 500` : 'No connection'}
				</span>
				<button
					type="button"
					disabled={!connection || sqlConsoleStore.history.length === 0}
					onclick={() => void handleClearHistory()}
					class="inline-flex items-center gap-1 text-[11px] font-medium text-[var(--k-danger)] hover:underline disabled:opacity-40 disabled:no-underline cursor-pointer disabled:cursor-not-allowed"
				>
					<Trash2 size={11} />
					<span>Clear history</span>
				</button>
			</div>
		</div>

		<!-- History List -->
		<div class="flex-1 min-h-0 overflow-y-auto k-vscroll p-2.5 space-y-2">
			{#if sqlConsoleStore.loadingHistory && sqlConsoleStore.history.length === 0}
				<div class="p-4 text-center text-[12px] text-[var(--k-muted)]">Loading history…</div>
			{:else if sqlConsoleStore.history.length === 0}
				<div class="rounded-[8px] border border-dashed border-[var(--k-border)] bg-[var(--k-surface)]/50 p-4 text-center text-[12px] text-[var(--k-muted)]">
					{sqlConsoleStore.historySearch.trim()
						? 'No history entries match your search.'
						: 'Run a query to record it in this connection’s history.'}
				</div>
			{:else}
				{#each sqlConsoleStore.history as entry (entry.id)}
					<div class="rounded-[8px] border border-[var(--k-border)] bg-[var(--k-surface)] p-2.5 space-y-1.5">
						<div class="flex items-center justify-between gap-2 text-[10.5px] tabular-nums">
							<div class="flex items-center gap-1.5 min-w-0">
								<span
									class="inline-block h-1.5 w-1.5 rounded-full shrink-0 {entry.status === 'success'
										? 'bg-[var(--k-running)]'
										: 'bg-[var(--k-danger)]'}"
								></span>
								<span class="font-medium {entry.status === 'success' ? 'text-[var(--k-running)]' : 'text-[var(--k-danger)]'}">
									{entry.status === 'success' ? 'OK' : 'ERR'}
								</span>
								<span class="text-[var(--k-muted)]">{entry.durationMs} ms</span>
								{#if entry.dbName}
									<span class="truncate rounded bg-[var(--k-surface-sub)] px-1 py-0.5 text-[10px] text-[var(--k-muted)]">
										{entry.dbName}
									</span>
								{/if}
								{#if entry.sqlTruncated}
									<span class="rounded bg-[var(--k-paused-bg)] px-1 py-0.5 text-[10px] text-[var(--k-paused)]">
										truncated
									</span>
								{/if}
							</div>
							<span class="shrink-0 text-[var(--k-muted)]">{formatTimestamp(entry.executedAtMs)}</span>
						</div>

						<pre class="font-keel-code text-[11px] leading-[1.45] text-[var(--k-text)] whitespace-pre-wrap break-all line-clamp-3 m-0">{entry.sql}</pre>

						{#if entry.error}
							<div class="text-[11px] text-[var(--k-danger)] line-clamp-2 break-words">
								{entry.error}
							</div>
						{/if}

						<div class="flex items-center justify-between gap-1 pt-0.5">
							<div class="flex items-center gap-1">
								<button
									type="button"
									onclick={() => handleUseHistoryEntry(entry, 'replace')}
									title="Replace active editor with this SQL"
									class="k-btn btn-calm h-6 px-2 text-[10.5px]"
								>
									{#if loadedEntryId === entry.id}
										<Check size={11} />
									{:else}
										<CornerDownLeft size={11} />
									{/if}
									<span>Load</span>
								</button>
								<button
									type="button"
									onclick={() => handleUseHistoryEntry(entry, 'insert')}
									title="Insert SQL at cursor"
									class="k-btn btn-calm h-6 px-2 text-[10.5px]"
								>
									<span>Insert</span>
								</button>
							</div>
							<div class="flex items-center gap-1">
								<button
									type="button"
									onclick={() => openNewSnippetForm(entry.sql)}
									title="Save as reusable snippet"
									aria-label="Save query as snippet"
									class="flex h-6 w-6 items-center justify-center rounded-[5px] text-[var(--k-muted)] hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)] cursor-pointer"
								>
									<BookmarkPlus size={12} />
								</button>
								<button
									type="button"
									onclick={() => connection && void sqlConsoleStore.deleteHistoryEntry(connection.id, entry.id)}
									title="Delete history entry"
									aria-label="Delete history entry"
									class="flex h-6 w-6 items-center justify-center rounded-[5px] text-[var(--k-muted)] hover:bg-[var(--k-danger-bg)] hover:text-[var(--k-danger)] cursor-pointer"
								>
									<Trash2 size={11} />
								</button>
							</div>
						</div>
					</div>
				{/each}
			{/if}
		</div>
	{:else}
		<!-- Snippets Search & Create Bar -->
		<div class="border-b border-[var(--k-border)] px-3 py-2 space-y-2 shrink-0">
			<div class="flex items-center gap-1.5">
				<div class="relative flex-1 flex items-center">
					<Search size={13} class="pointer-events-none absolute left-2.5 text-[var(--k-muted)]" />
					<input
						type="search"
						value={sqlConsoleStore.snippetSearch}
						oninput={handleSnippetSearchInput}
						placeholder="Search snippets…"
						aria-label="Search saved snippets"
						class="w-full h-7 rounded-[6px] border border-[var(--k-border)] bg-[var(--k-surface)] pl-7 pr-2.5 text-[12px] text-[var(--k-text)] placeholder:text-[var(--k-muted)] focus:border-[var(--k-accent)] focus:outline-none"
					/>
				</div>
				<button
					type="button"
					onclick={() => openNewSnippetForm()}
					class="k-btn btn-primary h-7 px-2.5 text-[11px] shrink-0"
				>
					<Plus size={12} />
					<span>Save Snippet</span>
				</button>
			</div>
		</div>

		<div class="flex-1 min-h-0 overflow-y-auto k-vscroll p-2.5 space-y-2.5">
			{#if snippetFormOpen}
				<form
					onsubmit={(e) => void handleSaveSnippet(e)}
					class="rounded-[8px] border border-[var(--k-accent)]/50 bg-[var(--k-surface)] p-3 space-y-2"
				>
					<div class="flex items-center justify-between">
						<span class="text-[12px] font-semibold text-[var(--k-text)]">
							{editingSnippetId ? 'Edit Snippet' : 'New Snippet'}
						</span>
						<button
							type="button"
							onclick={closeSnippetForm}
							aria-label="Cancel snippet form"
							class="text-[var(--k-muted)] hover:text-[var(--k-text)] cursor-pointer"
						>
							<X size={13} />
						</button>
					</div>

					<input
						type="text"
						required
						maxlength={100}
						bind:value={snippetName}
						placeholder="Snippet name (e.g. Active Queries)"
						aria-label="Snippet name"
						class="w-full h-7 rounded-[6px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-2.5 text-[12px] text-[var(--k-text)] focus:border-[var(--k-accent)] focus:outline-none"
					/>

					<input
						type="text"
						maxlength={280}
						bind:value={snippetDescription}
						placeholder="Optional description"
						aria-label="Snippet description"
						class="w-full h-7 rounded-[6px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-2.5 text-[11.5px] text-[var(--k-text)] focus:border-[var(--k-accent)] focus:outline-none"
					/>

					<textarea
						required
						rows={4}
						bind:value={snippetSql}
						placeholder="SELECT * FROM …;"
						aria-label="Snippet SQL"
						class="w-full rounded-[6px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] p-2 font-keel-code text-[11.5px] text-[var(--k-text)] focus:border-[var(--k-accent)] focus:outline-none"
					></textarea>

					<div class="flex items-center justify-end gap-1.5">
						<button type="button" onclick={closeSnippetForm} class="k-btn btn-calm h-7 px-2.5 text-[11px]">
							Cancel
						</button>
						<button
							type="submit"
							disabled={savingSnippet || !snippetName.trim() || !snippetSql.trim()}
							class="k-btn btn-primary h-7 px-2.5 text-[11px]"
						>
							{savingSnippet ? 'Saving…' : editingSnippetId ? 'Update' : 'Save'}
						</button>
					</div>
				</form>
			{/if}

			{#if sqlConsoleStore.loadingSnippets && sqlConsoleStore.snippets.length === 0}
				<div class="p-4 text-center text-[12px] text-[var(--k-muted)]">Loading snippets…</div>
			{:else if sqlConsoleStore.snippets.length === 0}
				<div class="rounded-[8px] border border-dashed border-[var(--k-border)] bg-[var(--k-surface)]/50 p-4 text-center text-[12px] text-[var(--k-muted)]">
					{sqlConsoleStore.snippetSearch.trim()
						? 'No snippets match your search.'
						: 'Save frequently used SQL queries as reusable snippets.'}
				</div>
			{:else}
				{#each sqlConsoleStore.snippets as snippet (snippet.id)}
					<div class="rounded-[8px] border border-[var(--k-border)] bg-[var(--k-surface)] p-2.5 space-y-1.5">
						<div class="flex items-start justify-between gap-2">
							<div class="min-w-0">
								<div class="flex items-center gap-1.5">
									<span class="truncate text-[12px] font-semibold text-[var(--k-text)]">
										{snippet.name}
									</span>
									{#if snippet.engine}
										<span class="shrink-0 rounded bg-[var(--k-surface-sub)] px-1.5 py-0.5 text-[10px] uppercase text-[var(--k-muted)]">
											{snippet.engine}
										</span>
									{/if}
								</div>
								{#if snippet.description}
									<p class="mt-0.5 text-[11px] text-[var(--k-muted)] line-clamp-2">
										{snippet.description}
									</p>
								{/if}
							</div>
						</div>

						<pre class="font-keel-code text-[11px] leading-[1.45] text-[var(--k-text)] whitespace-pre-wrap break-all line-clamp-3 m-0">{snippet.sql}</pre>

						<div class="flex items-center justify-between gap-1 pt-0.5">
							<div class="flex items-center gap-1">
								<button
									type="button"
									onclick={() => onInsertSql(snippet.sql, 'insert')}
									title="Insert snippet into active editor"
									class="k-btn btn-primary h-6 px-2 text-[10.5px]"
								>
									<span>Insert</span>
								</button>
								<button
									type="button"
									onclick={() => onInsertSql(snippet.sql, 'replace')}
									title="Replace editor content with this snippet"
									class="k-btn btn-calm h-6 px-2 text-[10.5px]"
								>
									<span>Load</span>
								</button>
							</div>
							<div class="flex items-center gap-1">
								<button
									type="button"
									onclick={() => openEditSnippetForm(snippet)}
									title="Edit snippet"
									aria-label="Edit snippet {snippet.name}"
									class="flex h-6 w-6 items-center justify-center rounded-[5px] text-[var(--k-muted)] hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)] cursor-pointer"
								>
									<Pencil size={11} />
								</button>
								<button
									type="button"
									onclick={() => void handleDeleteSnippet(snippet)}
									title="Delete snippet"
									aria-label="Delete snippet {snippet.name}"
									class="flex h-6 w-6 items-center justify-center rounded-[5px] text-[var(--k-muted)] hover:bg-[var(--k-danger-bg)] hover:text-[var(--k-danger)] cursor-pointer"
								>
									<Trash2 size={11} />
								</button>
							</div>
						</div>
					</div>
				{/each}
			{/if}
		</div>
	{/if}
</aside>
