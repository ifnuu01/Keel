<script lang="ts">
	import type { DbEngine, DbSchemaTable } from '$lib/ipc/contracts';
	import {
		countLines,
		escapeHtml,
		highlightSql,
		rankMongoSuggestions,
		rankSqlSuggestions,
		SQL_HIGHLIGHT_DEBOUNCE_CHARS,
		SQL_HIGHLIGHT_MAX_CHARS,
		type AutocompleteResult,
		type SqlSuggestion
	} from '$lib/utils/sql';

	interface Props {
		value: string;
		engine?: DbEngine | null;
		engineLabel: string;
		defaultDbHint?: string;
		cursorLine: number;
		cursorCol: number;
		disabled?: boolean;
		tables?: readonly DbSchemaTable[];
		columnsByTable?: Readonly<Record<string, readonly string[]>>;
		onChange: (nextSql: string, selStart: number, selEnd: number) => void;
		onSelectionChange: (selStart: number, selEnd: number) => void;
		onFormat: () => void;
		onRun: () => void;
	}

	const HIGHLIGHT_DEBOUNCE_MS = 120;
	const LARGE_GUTTER_THRESHOLD = 2_000;

	let {
		value,
		engine = null,
		engineLabel,
		defaultDbHint = 'main',
		cursorLine,
		cursorCol,
		disabled = false,
		tables = [],
		columnsByTable = {},
		onChange,
		onSelectionChange,
		onFormat,
		onRun
	}: Props = $props();

	const isMongodb = $derived(engine === 'mongodb');
	const isRedis = $derived(engine === 'redis');
	const editorPlaceholder = $derived(
		isMongodb
			? '// Write MongoDB query (e.g. db.products.find({}).limit(25)) or JSON command'
			: isRedis
				? 'PING (e.g. GET key, SCAN 0 COUNT 50, INFO keyspace)'
				: `-- Write SQL (e.g. SHOW DATABASES; or USE ${defaultDbHint}; or SELECT * FROM ...)`
	);

	let textareaEl = $state<HTMLTextAreaElement | null>(null);
	let preEl = $state<HTMLPreElement | null>(null);
	let gutterEl = $state<HTMLDivElement | null>(null);
	let stageEl = $state<HTMLDivElement | null>(null);
	let debouncedHtml = $state<string>('');

	// Lightweight schema-aware autocomplete state
	let acResult = $state<AutocompleteResult | null>(null);
	let acIndex = $state<number>(0);
	let acPos = $state<{ top: number; left: number }>({ top: 36, left: 16 });
	let measuredCharWidth = 7.8;

	const isLargePlainText = $derived(value.length > SQL_HIGHLIGHT_MAX_CHARS);
	const isDebouncedHighlight = $derived(
		!isLargePlainText && value.length > SQL_HIGHLIGHT_DEBOUNCE_CHARS
	);
	const actualLineCount = $derived(countLines(value));
	const useCompactGutter = $derived(actualLineCount > LARGE_GUTTER_THRESHOLD);

	const compactGutterText = $derived.by(() => {
		if (!useCompactGutter) return '';
		const lines = new Array<string>(actualLineCount);
		for (let i = 0; i < actualLineCount; i += 1) {
			lines[i] = String(i + 1);
		}
		return lines.join('\n');
	});

	const lineNumbers = $derived.by(() => {
		if (useCompactGutter) return [];
		return Array.from({ length: actualLineCount }, (_, idx) => idx + 1);
	});

	$effect(() => {
		if (isLargePlainText) {
			debouncedHtml = '';
			return;
		}
		if (!isDebouncedHighlight) {
			debouncedHtml = highlightSql(value);
			return;
		}
		const snapshot = value;
		debouncedHtml = escapeHtml(snapshot) + (snapshot.endsWith('\n') ? '\n' : '');
		const timer = setTimeout(() => {
			debouncedHtml = highlightSql(snapshot);
		}, HIGHLIGHT_DEBOUNCE_MS);
		return () => clearTimeout(timer);
	});

	const highlightedHtml = $derived(isLargePlainText ? '' : debouncedHtml);

	function syncScroll(): void {
		if (!textareaEl) return;
		if (preEl) {
			preEl.scrollTop = textareaEl.scrollTop;
			preEl.scrollLeft = textareaEl.scrollLeft;
		}
		if (gutterEl) {
			gutterEl.scrollTop = textareaEl.scrollTop;
		}
	}

	function measureCharWidth(): number {
		if (!textareaEl || typeof document === 'undefined') return measuredCharWidth;
		const style = getComputedStyle(textareaEl);
		const canvas = document.createElement('canvas');
		const ctx = canvas.getContext('2d');
		if (ctx) {
			ctx.font = `${style.fontWeight} ${style.fontSize} ${style.fontFamily}`;
			const w = ctx.measureText('M').width;
			if (w > 0) measuredCharWidth = w;
		}
		return measuredCharWidth;
	}

	function updateAutocompletePosition(sqlText: string, offset: number): void {
		if (!textareaEl) return;
		const clamped = Math.max(0, Math.min(offset, sqlText.length));
		let line = 1;
		let lastNewline = -1;
		for (let i = 0; i < clamped; i += 1) {
			if (sqlText[i] === '\n') {
				line += 1;
				lastNewline = i;
			}
		}
		const col = clamped - lastNewline;
		const charW = measureCharWidth();
		const rawLeft = 14 + (col - 1) * charW - textareaEl.scrollLeft;
		const rawTop = 12 + line * 21 - textareaEl.scrollTop + 4;
		const stageW = stageEl?.clientWidth ?? 480;
		const stageH = stageEl?.clientHeight ?? 240;
		const maxLeft = Math.max(12, stageW - 260);
		const maxTop = Math.max(12, stageH - 190);
		acPos = {
			left: Math.max(10, Math.min(rawLeft, maxLeft)),
			top: Math.max(10, Math.min(rawTop, maxTop))
		};
	}

	function refreshAutocomplete(sqlText: string, offset: number, force = false): void {
		if (disabled || sqlText.length > SQL_HIGHLIGHT_MAX_CHARS) {
			acResult = null;
			return;
		}
		const ranked = isMongodb
			? rankMongoSuggestions({
					text: sqlText,
					cursorOffset: offset,
					tables,
					columnsByTable,
					force
				})
			: isRedis
				? null
				: rankSqlSuggestions({
						sql: sqlText,
						cursorOffset: offset,
						tables,
						columnsByTable,
						force
					});
		acResult = ranked;
		acIndex = 0;
		if (ranked) {
			updateAutocompletePosition(sqlText, offset);
		}
	}

	function closeAutocomplete(): void {
		acResult = null;
		acIndex = 0;
	}

	function acceptSuggestion(suggestion: SqlSuggestion): void {
		if (!acResult) return;
		const before = value.slice(0, acResult.replaceStart);
		const after = value.slice(acResult.replaceEnd);
		const nextValue = `${before}${suggestion.insertText}${after}`;
		const nextCursor = before.length + suggestion.insertText.length;
		closeAutocomplete();
		onChange(nextValue, nextCursor, nextCursor);
		queueMicrotask(() => {
			if (textareaEl) {
				textareaEl.focus();
				textareaEl.selectionStart = nextCursor;
				textareaEl.selectionEnd = nextCursor;
				syncScroll();
			}
		});
	}

	function kindBadgeLabel(kind: SqlSuggestion['kind']): string {
		switch (kind) {
			case 'table':
				return 'TBL';
			case 'column':
				return 'COL';
			case 'function':
				return 'FN';
			case 'keyword':
				return 'KW';
		}
	}

	function syncSelection(): void {
		if (!textareaEl) return;
		onSelectionChange(textareaEl.selectionStart ?? 0, textareaEl.selectionEnd ?? 0);
	}

	function handleInput(event: Event): void {
		const target = event.currentTarget as HTMLTextAreaElement;
		const start = target.selectionStart ?? 0;
		const end = target.selectionEnd ?? 0;
		onChange(target.value, start, end);
		syncScroll();
		if (start === end) {
			refreshAutocomplete(target.value, start, false);
		} else {
			closeAutocomplete();
		}
	}

	function handleKeydown(event: KeyboardEvent): void {
		if ((event.ctrlKey || event.metaKey) && event.key === 'Enter') {
			event.preventDefault();
			closeAutocomplete();
			onRun();
			return;
		}

		if (event.ctrlKey && !event.metaKey && !event.altKey && event.code === 'Space') {
			event.preventDefault();
			const target = event.currentTarget as HTMLTextAreaElement;
			refreshAutocomplete(target.value, target.selectionStart ?? 0, true);
			return;
		}

		if (acResult && acResult.items.length > 0) {
			if (event.key === 'ArrowDown') {
				event.preventDefault();
				acIndex = (acIndex + 1) % acResult.items.length;
				return;
			}
			if (event.key === 'ArrowUp') {
				event.preventDefault();
				acIndex = (acIndex - 1 + acResult.items.length) % acResult.items.length;
				return;
			}
			if (
				(event.key === 'Enter' || event.key === 'Tab') &&
				!event.ctrlKey &&
				!event.metaKey &&
				!event.altKey
			) {
				event.preventDefault();
				const chosen = acResult.items[acIndex];
				if (chosen) acceptSuggestion(chosen);
				return;
			}
			if (event.key === 'Escape') {
				event.preventDefault();
				event.stopPropagation();
				closeAutocomplete();
				return;
			}
		}

		// Tab inserts 2 spaces cleanly at cursor/selection
		if (event.key === 'Tab' && !event.ctrlKey && !event.metaKey && !event.altKey) {
			event.preventDefault();
			const target = event.currentTarget as HTMLTextAreaElement;
			const start = target.selectionStart ?? 0;
			const end = target.selectionEnd ?? 0;
			const nextValue = `${value.slice(0, start)}  ${value.slice(end)}`;
			const nextCursor = start + 2;
			onChange(nextValue, nextCursor, nextCursor);
			queueMicrotask(() => {
				if (textareaEl) {
					textareaEl.selectionStart = nextCursor;
					textareaEl.selectionEnd = nextCursor;
					syncScroll();
				}
			});
		}
	}

	export function focusEditor(): void {
		textareaEl?.focus();
	}
</script>

<div class="k-sql-shell flex flex-1 flex-col min-h-0 h-full">
	<div class="flex flex-1 min-h-[120px] overflow-hidden">
		<!-- Synced Line Number Gutter -->
		<div
			bind:this={gutterEl}
			aria-hidden="true"
			class="k-sql-gutter no-scrollbar shrink-0 overflow-hidden select-none tabular-nums"
		>
			{#if useCompactGutter}
				<pre class="m-0 pr-[10px] text-right font-inherit leading-[21px] opacity-75">{compactGutterText}</pre>
			{:else}
				{#each lineNumbers as num (num)}
					<div class="k-sql-gutter-line opacity-75">{num}</div>
				{/each}
			{/if}
		</div>

		<!-- Layered Syntax Highlight Backdrop + Textarea (plain mode above 200 KB) -->
		<div
			bind:this={stageEl}
			class="k-sql-stage relative min-h-0 min-w-0 flex-1 overflow-hidden"
		>
			{#if !isLargePlainText}
				<pre
					bind:this={preEl}
					aria-hidden="true"
					class="k-sql-layer k-sql-highlight no-scrollbar"
				><code>{@html highlightedHtml}</code></pre>
			{/if}

			<textarea
				bind:this={textareaEl}
				{value}
				{disabled}
				spellcheck="false"
				autocomplete="off"
				autocorrect="off"
				autocapitalize="off"
				wrap="off"
				aria-label={isMongodb
					? 'MongoDB query editor'
					: isRedis
						? 'Redis command editor'
						: 'SQL query editor'}
				aria-autocomplete="list"
				placeholder={editorPlaceholder}
				class="k-sql-layer k-sql-textarea k-vscroll"
				style={isLargePlainText
					? 'color: var(--k-text-primary); -webkit-text-fill-color: var(--k-text-primary);'
					: undefined}
				oninput={handleInput}
				onscroll={syncScroll}
				onkeydown={handleKeydown}
				onkeyup={syncSelection}
				onclick={() => {
					syncSelection();
					closeAutocomplete();
				}}
				onselect={syncSelection}
				onmouseup={syncSelection}
				onblur={() => {
					closeAutocomplete();
				}}
			></textarea>

			{#if acResult && acResult.items.length > 0}
				<div
					role="listbox"
					aria-label="SQL autocomplete suggestions"
					style="top: {acPos.top}px; left: {acPos.left}px;"
					class="absolute z-30 w-[250px] max-h-[184px] overflow-y-auto k-vscroll rounded-[8px] border border-[var(--k-border-strong)] bg-[var(--k-surface-solid)] p-1 shadow-[var(--k-shadow-popover)]"
				>
					{#each acResult.items as item, idx (`${item.kind}:${item.label}`)}
						{@const active = idx === acIndex}
						<button
							type="button"
							role="option"
							aria-selected={active}
							onmousedown={(e) => {
								e.preventDefault();
								acceptSuggestion(item);
							}}
							onmouseenter={() => {
								acIndex = idx;
							}}
							class="w-full flex items-center justify-between gap-2 px-2 py-1 rounded-[5px] text-left text-[12px] cursor-pointer transition-colors {active
								? 'bg-[var(--k-row-selected)] text-[var(--k-text)] font-medium'
								: 'text-[var(--k-text)] hover:bg-[var(--k-surface-hover)]'}"
						>
							<span class="flex items-center gap-1.5 min-w-0">
								<span
									class="shrink-0 rounded px-1 py-0.5 font-keel-code text-[9.5px] font-semibold uppercase tracking-wide bg-[var(--k-surface-sub)] border border-[var(--k-border)] text-[var(--k-muted)]"
								>
									{kindBadgeLabel(item.kind)}
								</span>
								<span class="truncate font-keel-code text-[11.5px]">{item.label}</span>
							</span>
							{#if item.detail}
								<span class="shrink-0 truncate max-w-[80px] text-[10.5px] text-[var(--k-muted)]">
									{item.detail}
								</span>
							{/if}
						</button>
					{/each}
				</div>
			{/if}
		</div>
	</div>

	<!-- Bottom Editor Status Bar -->
	<div
		class="px-3 py-1.5 border-t border-[var(--k-border)] bg-[var(--k-surface-sub)] flex flex-wrap items-center justify-between gap-2 text-[11px] text-[var(--k-muted)] tabular-nums"
	>
		<div class="flex items-center gap-3">
			<span>
				Ln {cursorLine}, Col {cursorCol} · {actualLineCount.toLocaleString()} line{actualLineCount > 1
					? 's'
					: ''}
			</span>
			<span>{engineLabel}</span>
			{#if isLargePlainText}
				<span
					class="px-1.5 py-0.5 rounded bg-[var(--k-paused-bg)] text-[var(--k-paused)] text-[10.5px] font-medium"
					title="Syntax highlighting paused above 200 KB to keep editing fast"
				>
					Large file · plain text mode
				</span>
			{/if}
		</div>

		<div class="flex items-center gap-2.5">
			{#if !isRedis}
				<button
					type="button"
					disabled={disabled || !value.trim() || isLargePlainText}
					onclick={onFormat}
					class="hover:text-[var(--k-text)] font-medium transition-colors cursor-pointer disabled:opacity-45 disabled:cursor-not-allowed"
				>
					{isMongodb ? 'Format JSON' : 'Format SQL'}
				</button>
				<span class="opacity-45">·</span>
			{/if}
			<span>
				{isRedis
					? 'Tab to indent · Ctrl+Enter to run'
					: 'Ctrl+Space autocomplete · Tab to indent · Ctrl+Enter to run'}
			</span>
		</div>
	</div>
</div>
