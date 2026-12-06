<script lang="ts">
	import { tick } from 'svelte';
	import { AlertCircle } from 'lucide-svelte';
	import CopySqlButton from '$lib/components/shared/CopySqlButton.svelte';
	import ToggleSwitch from '$lib/components/shared/ToggleSwitch.svelte';
	import { dbStore, isSystemDatabase } from '$lib/stores/databases.svelte';
	import { navStore, OVERLAY_PRIORITY } from '$lib/stores/navigation.svelte';

	let databaseName = $state<string>('');
	let ifNotExists = $state<boolean>(false);
	let nameInputEl = $state<HTMLInputElement | null>(null);

	const engine = $derived(dbStore.activeConnection?.engine);
	const isPostgres = $derived(engine === 'postgres');
	const isMongodb = $derived(engine === 'mongodb');
	const maxLen = $derived(isPostgres ? 63 : 64);

	const validationError = $derived.by(() => {
		const trimmed = databaseName.trim();
		if (!trimmed) return null;
		for (let i = 0; i < trimmed.length; i += 1) {
			const code = trimmed.charCodeAt(i);
			if (code < 32 || code === 127) {
				return 'Database name cannot contain control characters or NUL bytes.';
			}
		}
		if (trimmed.length > maxLen) {
			return `Database name exceeds ${maxLen} characters for ${isPostgres ? 'PostgreSQL' : 'MySQL/MariaDB'}.`;
		}
		if (isSystemDatabase(trimmed)) {
			return `"${trimmed}" is a protected system database name.`;
		}
		return null;
	});

	const sqlPreview = $derived.by(() => {
		const trimmed = databaseName.trim() || 'new_database';
		if (isMongodb) {
			return `use ${trimmed};\ndb.createCollection("_keel_init");`;
		}
		if (engine === 'mysql' || engine === 'mariadb') {
			const quoted = `\`${trimmed.replaceAll('`', '``')}\``;
			return `CREATE DATABASE ${ifNotExists ? 'IF NOT EXISTS ' : ''}${quoted};`;
		}
		const quoted = `"${trimmed.replaceAll('"', '""')}"`;
		return `CREATE DATABASE ${quoted};`;
	});

	const canSubmit = $derived(
		Boolean(databaseName.trim()) && validationError === null && !dbStore.executingDdl
	);

	$effect(() => {
		if (!dbStore.createDatabaseModalOpen) return;
		databaseName = '';
		ifNotExists = false;

		const unregister = navStore.registerOverlay(
			'db-create-database-modal',
			OVERLAY_PRIORITY.FORM_MODAL,
			() => dbStore.closeCreateDatabaseModal()
		);
		void tick().then(() => {
			nameInputEl?.focus();
		});
		return unregister;
	});

	function handleBackdropClick(event: MouseEvent): void {
		if (event.target === event.currentTarget && !dbStore.executingDdl) {
			dbStore.closeCreateDatabaseModal();
		}
	}

	async function handleSubmit(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		if (!canSubmit) return;
		await dbStore.createDatabase(databaseName, ifNotExists);
	}
</script>

{#if dbStore.createDatabaseModalOpen}
	<!-- svelte-ignore a11y_click_events_have_key_events -->
	<!-- svelte-ignore a11y_no_static_element_interactions -->
	<div class="k-modal-backdrop px-4" onclick={handleBackdropClick}>
		<div
			role="dialog"
			aria-modal="true"
			aria-labelledby="create-db-modal-title"
			class="k-modal w-full max-w-[440px] overflow-hidden flex flex-col max-h-[86vh]"
		>
			<div class="px-5 py-4 border-b border-[var(--k-border)] flex items-start justify-between gap-3">
				<div>
					<h2 id="create-db-modal-title" class="text-[15.5px] font-bold tracking-tight">
						Create Database
					</h2>
					<p class="text-[12.5px] text-[var(--k-muted)] mt-0.5 leading-relaxed">
						Create a new database on <span class="font-keel-code">{dbStore.activeConnection?.name ?? 'server'}</span>.
					</p>
				</div>
				<button
					type="button"
					aria-label="Close modal"
					disabled={dbStore.executingDdl}
					onclick={() => dbStore.closeCreateDatabaseModal()}
					class="w-7 h-7 rounded-[7px] flex items-center justify-center text-[var(--k-muted)] hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)] shrink-0 cursor-pointer"
				>
					<svg
						width="12"
						height="12"
						viewBox="0 0 12 12"
						fill="none"
						stroke="currentColor"
						stroke-width="1.4"
						stroke-linecap="round"
					>
						<path d="M2 2l8 8M10 2l-8 8" />
					</svg>
				</button>
			</div>

			<form onsubmit={handleSubmit} class="flex min-h-0 flex-1 flex-col">
				<div class="p-5 space-y-3.5 overflow-y-auto k-vscroll text-[12.5px]">
					<div class="space-y-1">
						<label for="create-db-name" class="block text-[11.5px] text-[var(--k-muted)]">
							Database Name
						</label>
						<input
							bind:this={nameInputEl}
							id="create-db-name"
							type="text"
							required
							bind:value={databaseName}
							placeholder="app_db"
							class="w-full px-2.5 py-1.5 rounded-[7px] bg-[var(--k-surface-solid)] border font-keel-code text-[12.5px] outline-none {validationError
								? 'border-[var(--k-danger)]'
								: 'border-[var(--k-border-strong)] focus:border-[var(--k-text)]'}"
						/>
						{#if validationError}
							<p class="text-[11.5px] text-[var(--k-danger)]">{validationError}</p>
						{/if}
					</div>

					{#if !isMongodb}
						<div class="flex items-center justify-between gap-3 py-1">
							<div>
								<span class="block text-[12px] text-[var(--k-text)]">Skip if already exists</span>
								<span class="block text-[11px] text-[var(--k-muted)]">
									{isPostgres
										? 'Checks pg_database before creating'
										: 'Adds IF NOT EXISTS clause'}
								</span>
							</div>
							<ToggleSwitch bind:checked={ifNotExists} ariaLabel="Skip if database already exists" />
						</div>
					{/if}

					<div class="space-y-1">
						<div class="flex items-center justify-between gap-2">
							<span class="text-[11.5px] text-[var(--k-muted)]">
								{isMongodb ? 'Command Preview' : 'SQL Preview'}
							</span>
							<CopySqlButton text={sqlPreview} ariaLabel="Copy SQL preview" />
						</div>
						<pre
							class="p-2.5 rounded-[7px] bg-[var(--k-surface-sub-solid)] border border-[var(--k-border)] font-keel-code text-[11.5px] text-[var(--k-text)] overflow-x-auto whitespace-pre-wrap break-all">{sqlPreview}</pre>
					</div>

					{#if dbStore.ddlError}
						<div
							role="alert"
							class="flex items-start gap-2 rounded-[7px] border border-[var(--k-danger-border)] bg-[var(--k-danger-bg)] px-3 py-2 text-[12px] text-[var(--k-danger)]"
						>
							<AlertCircle size={14} class="mt-0.5 shrink-0" />
							<span class="min-w-0 flex-1 break-words">{dbStore.ddlError}</span>
						</div>
					{/if}
				</div>

				<div
					class="px-5 py-3.5 border-t border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] flex items-center justify-end gap-2 shrink-0"
				>
					<button
						type="button"
						disabled={dbStore.executingDdl}
						onclick={() => dbStore.closeCreateDatabaseModal()}
						class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
					>
						Cancel
					</button>
					<button
						type="submit"
						disabled={!canSubmit}
						class="k-btn btn-primary px-3.5 py-1.5 text-[12.5px]"
					>
						{dbStore.executingDdl ? 'Creating…' : 'Create Database'}
					</button>
				</div>
			</form>
		</div>
	</div>
{/if}
