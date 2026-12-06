<script lang="ts">
	import { tick } from 'svelte';
	import type { SqlConsoleTab } from '$lib/stores/sqlConsole.svelte';

	interface Props {
		tabs: SqlConsoleTab[];
		activeTabId: string;
		onSelect: (tabId: string) => void;
		onNew: () => void;
		onClose: (tabId: string) => void;
		onRename: (tabId: string, nextTitle: string) => void;
	}

	let { tabs, activeTabId, onSelect, onNew, onClose, onRename }: Props = $props();

	let editingTabId = $state<string | null>(null);
	let editingValue = $state<string>('');
	let renameInputEl = $state<HTMLInputElement | null>(null);

	async function startRename(tab: SqlConsoleTab): Promise<void> {
		editingTabId = tab.id;
		editingValue = tab.title;
		await tick();
		renameInputEl?.focus();
		renameInputEl?.select();
	}

	function commitRename(): void {
		if (!editingTabId) return;
		const id = editingTabId;
		const val = editingValue.trim();
		editingTabId = null;
		if (val) {
			onRename(id, val);
		}
	}

	function cancelRename(): void {
		editingTabId = null;
		editingValue = '';
	}

	function handleRenameKeydown(event: KeyboardEvent): void {
		if (event.key === 'Enter') {
			event.preventDefault();
			commitRename();
		} else if (event.key === 'Escape') {
			event.preventDefault();
			event.stopPropagation();
			cancelRename();
		}
	}
</script>

<div
	class="px-6 md:px-10 pt-2 bg-[var(--k-surface-sub)] border-b border-[var(--k-border)] flex items-center justify-between gap-3 shrink-0"
>
	<div
		role="tablist"
		aria-label="SQL Console tabs"
		class="flex items-center gap-1 overflow-x-auto no-scrollbar min-w-0"
	>
		{#each tabs as tab (tab.id)}
			{@const isActive = tab.id === activeTabId}
			{@const isRenaming = editingTabId === tab.id}
			<div
				role="tab"
				tabindex={isActive ? 0 : -1}
				aria-selected={isActive}
				onclick={() => onSelect(tab.id)}
				onkeydown={(e) => {
					if (e.key === 'Enter' || e.key === ' ') {
						e.preventDefault();
						onSelect(tab.id);
					}
				}}
				class="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-t-[7px] border border-b-0 text-[12px] cursor-pointer shrink-0 transition-colors select-none {isRenaming
					? 'bg-[var(--k-surface)] border-[var(--k-border-strong)] text-[var(--k-text)] font-semibold'
					: isActive
						? 'bg-[var(--k-surface)] border-[var(--k-border)] text-[var(--k-text)] font-semibold'
						: 'border-transparent text-[var(--k-muted)] hover:text-[var(--k-text)]'}"
			>
				{#if isRenaming}
					<input
						bind:this={renameInputEl}
						type="text"
						bind:value={editingValue}
						aria-label="Rename SQL tab"
						style="width: {Math.max(4, editingValue.length + 1)}ch"
						onclick={(e) => e.stopPropagation()}
						onblur={commitRename}
						onkeydown={handleRenameKeydown}
						class="bg-transparent border-0 p-0 m-0 min-w-[36px] max-w-[180px] text-[12px] font-semibold text-[var(--k-text)] outline-none"
					/>
				{:else}
					<!-- svelte-ignore a11y_no_static_element_interactions -->
					<span
						ondblclick={(e) => {
							e.stopPropagation();
							void startRename(tab);
						}}
						title="Double-click to rename"
					>
						{tab.title}
					</span>
					<span class="text-[10.5px] font-normal text-[var(--k-muted)] opacity-60">
						{tab.dbName || 'no db'}
					</span>
				{/if}

				{#if !isRenaming && tabs.length > 1}
					<button
						type="button"
						onclick={(e) => {
							e.stopPropagation();
							onClose(tab.id);
						}}
						title="Close Tab (Ctrl+W / Alt+W)"
						aria-label="Close {tab.title}"
						class="w-4 h-4 rounded flex items-center justify-center text-[var(--k-muted)] hover:text-[var(--k-text)] hover:bg-[var(--k-surface-hover)] cursor-pointer"
					>
						<svg
							width="10"
							height="10"
							viewBox="0 0 12 12"
							fill="none"
							stroke="currentColor"
							stroke-width="1.5"
							stroke-linecap="round"
						>
							<path d="M2 2l8 8M10 2l-8 8" />
						</svg>
					</button>
				{/if}
			</div>
		{/each}

		<button
			type="button"
			onclick={onNew}
			title="New Query Tab (Ctrl+T / Alt+T)"
			aria-label="New SQL tab"
			class="w-6 h-6 mb-1 ml-0.5 rounded-[6px] flex items-center justify-center text-[var(--k-muted)] hover:text-[var(--k-text)] hover:bg-[var(--k-surface-hover)] shrink-0 cursor-pointer"
		>
			<svg
				width="12"
				height="12"
				viewBox="0 0 24 24"
				fill="none"
				stroke="currentColor"
				stroke-width="2"
			>
				<line x1="12" y1="5" x2="12" y2="19" />
				<line x1="5" y1="12" x2="19" y2="12" />
			</svg>
		</button>
	</div>
</div>
