<script lang="ts">
	import { Eye, EyeOff, Lock, Plus, Search, Trash2 } from 'lucide-svelte';
	import { isSensitiveEnvVar } from '$lib/stores/containers.svelte';

	export interface EnvVarRow {
		id: number;
		key: string;
		value: string;
		lockedKey?: boolean;
	}

	interface Props {
		rows: EnvVarRow[];
		disabled?: boolean;
		onAdd: () => void;
		onRemove: (id: number) => void;
	}

	let {
		rows = $bindable<EnvVarRow[]>([]),
		disabled = false,
		onAdd,
		onRemove
	}: Props = $props();

	let filterText = $state<string>('');
	let revealedIds = $state<Record<number, boolean>>({});

	const showFilter = $derived(rows.length > 6);
	const visibleRows = $derived.by(() => {
		const q = filterText.trim().toLowerCase();
		if (!q) return rows;
		return rows.filter(
			(r) => r.key.toLowerCase().includes(q) || r.value.toLowerCase().includes(q) || !r.lockedKey
		);
	});

	function isSecretRow(row: EnvVarRow): boolean {
		return Boolean(row.key.trim()) && isSensitiveEnvVar({ key: row.key, isSecret: false });
	}

	function toggleReveal(id: number): void {
		revealedIds = {
			...revealedIds,
			[id]: !revealedIds[id]
		};
	}
</script>

<div class="space-y-2">
	<div class="flex items-center justify-between gap-2">
		<div class="flex items-center gap-2">
			<span class="text-[11.5px] font-medium text-[var(--k-muted)]">Environment Variables</span>
			<span
				class="rounded-full border border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] px-1.5 py-0.5 text-[10.5px] font-medium tabular-nums text-[var(--k-muted)]"
			>
				{rows.length}
			</span>
		</div>
		<button
			type="button"
			class="k-btn btn-calm h-[25px] px-2.5 py-0 text-[11px]"
			{disabled}
			onclick={onAdd}
		>
			<Plus size={11} />
			<span>Add Variable</span>
		</button>
	</div>

	{#if showFilter}
		<div class="relative">
			<Search
				size={12}
				class="pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2 text-[var(--k-muted)]"
			/>
			<input
				type="text"
				bind:value={filterText}
				placeholder="Filter variables…"
				aria-label="Filter environment variables"
				{disabled}
				class="h-[30px] w-full rounded-[7px] border border-[var(--k-border)] bg-[var(--k-surface)] pr-2.5 pl-7 text-[11.5px] text-[var(--k-text)] placeholder:text-[var(--k-muted)] outline-none focus:border-[var(--k-border-strong)]"
			/>
		</div>
	{/if}

	<div
		class="k-vscroll max-h-[240px] space-y-2.5 overflow-y-auto rounded-[9px] border border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] p-2.5"
	>
		{#if rows.length === 0}
			<div class="py-3 text-center text-[11.5px] text-[var(--k-muted)]">
				No environment variables configured.
			</div>
		{:else if visibleRows.length === 0}
			<div class="py-3 text-center text-[11.5px] text-[var(--k-muted)]">
				No variables match "{filterText}".
			</div>
		{:else}
			{#each visibleRows as row (row.id)}
				{@const secret = isSecretRow(row)}
				{@const revealed = Boolean(revealedIds[row.id])}
				{#if row.lockedKey}
					<div class="space-y-1">
						<div class="flex items-center justify-between gap-2">
							<label
								for="env-val-{row.id}"
								class="font-keel-code flex min-w-0 flex-1 items-center gap-1.5 text-[11px] font-semibold text-[var(--k-text-secondary)]"
								title={row.key}
							>
								<Lock size={10} class="shrink-0 text-[var(--k-muted)]" />
								<span class="truncate select-all">{row.key}</span>
							</label>
							<div class="flex shrink-0 items-center gap-1">
								{#if secret}
									<button
										type="button"
										class="flex h-5 w-5 items-center justify-center rounded text-[var(--k-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)]"
										title={revealed ? 'Hide value' : 'Reveal value'}
										aria-label={revealed ? `Hide ${row.key}` : `Reveal ${row.key}`}
										{disabled}
										onclick={() => toggleReveal(row.id)}
									>
										{#if revealed}
											<EyeOff size={11} />
										{:else}
											<Eye size={11} />
										{/if}
									</button>
								{/if}
								<button
									type="button"
									class="flex h-5 w-5 items-center justify-center rounded text-[var(--k-muted)] transition-colors hover:bg-[var(--k-danger-bg)] hover:text-[var(--k-danger)]"
									title="Remove variable"
									aria-label="Remove {row.key}"
									{disabled}
									onclick={() => onRemove(row.id)}
								>
									<Trash2 size={11} />
								</button>
							</div>
						</div>
						<input
							id="env-val-{row.id}"
							type={secret && !revealed ? 'password' : 'text'}
							bind:value={row.value}
							placeholder="Empty value"
							{disabled}
							class="font-keel-code h-[32px] w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 text-[12px] text-[var(--k-text)] outline-none focus:border-[var(--k-text)]"
						/>
					</div>
				{:else}
					<div class="grid grid-cols-[minmax(0,0.85fr)_minmax(0,1.15fr)_auto] items-center gap-1.5">
						<input
							type="text"
							bind:value={row.key}
							placeholder="KEY_NAME"
							aria-label="Environment variable key"
							{disabled}
							class="font-keel-code h-[32px] min-w-0 rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 text-[12px] text-[var(--k-text)] outline-none focus:border-[var(--k-text)]"
						/>
						<input
							type="text"
							bind:value={row.value}
							placeholder="value"
							aria-label="Environment variable value"
							{disabled}
							class="font-keel-code h-[32px] min-w-0 rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 text-[12px] text-[var(--k-text)] outline-none focus:border-[var(--k-text)]"
						/>
						<button
							type="button"
							class="btn-danger h-[32px] px-2 py-0"
							title="Remove variable"
							aria-label="Remove variable"
							{disabled}
							onclick={() => onRemove(row.id)}
						>
							<Trash2 size={12} />
						</button>
					</div>
				{/if}
			{/each}
		{/if}
	</div>
</div>
