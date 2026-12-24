<script lang="ts">
	import { FolderOpen, Loader2 } from 'lucide-svelte';
	import type { VolumeBackup } from '$lib/ipc/contracts';
	import { engineStore } from '$lib/stores/engine.svelte';
	import { formatSizeCompact } from '$lib/stores/imagesVolumes.svelte';
	import { volumeBackupsStore } from '$lib/stores/volumeBackups.svelte';

	let restoringFile = $state<string | null>(null);
	let restoreName = $state<string>('');

	const transfer = $derived(volumeBackupsStore.transfer);
	const online = $derived(engineStore.engineOnline);
	const percent = $derived(
		transfer?.totalBytes ? Math.min(100, (transfer.bytes / transfer.totalBytes) * 100) : null
	);

	function openRestore(backup: VolumeBackup): void {
		restoringFile = backup.fileName;
		restoreName = volumeBackupsStore.suggestRestoreName(backup);
	}

	async function submitRestore(event: SubmitEvent, backup: VolumeBackup): Promise<void> {
		event.preventDefault();
		const name = restoreName.trim();
		if (!name) return;
		if (await volumeBackupsStore.restore(backup, name)) restoringFile = null;
	}
</script>

{#if transfer}
	<div
		role="status"
		class="k-card flex items-center justify-between gap-3 px-5 py-3 text-[12.5px]"
	>
		<div class="flex min-w-0 items-center gap-2.5">
			<Loader2 size={14} class="shrink-0 animate-spin" />
			<span class="truncate">
				{#if transfer.kind === 'backup'}
					Backing up <strong>{transfer.volume}</strong>. Containers using it are paused until it is
					done.
				{:else}
					Restoring into <strong>{transfer.volume}</strong>.
				{/if}
			</span>
			<span class="shrink-0 text-[var(--k-muted)] tabular-nums">
				{formatSizeCompact(transfer.bytes)}{percent === null ? '' : ` · ${percent.toFixed(0)}%`}
			</span>
		</div>
		<button
			type="button"
			disabled={transfer.cancelling}
			class="k-btn btn-calm px-3 py-1 text-[12px]"
			onclick={() => void volumeBackupsStore.cancel()}
		>
			{transfer.cancelling ? 'Cancelling...' : 'Cancel'}
		</button>
	</div>
{/if}

<section class="space-y-2.5" aria-labelledby="volume-backups-heading">
	<div class="flex flex-wrap items-center justify-between gap-2 px-1">
		<div class="min-w-0">
			<h2 id="volume-backups-heading" class="text-[13px] font-bold">Backups</h2>
			<p class="truncate text-[11.5px] text-[var(--k-muted)]">
				Saved in <span class="font-keel-code">{volumeBackupsStore.folder}</span>
			</p>
		</div>
		<button
			type="button"
			class="k-btn btn-calm px-3 py-1 text-[12px]"
			onclick={() => void volumeBackupsStore.openFolder()}
		>
			<FolderOpen size={13} />
			Open Folder
		</button>
	</div>

	<div class="k-card divide-y divide-[var(--k-border)] overflow-hidden text-[13px]">
		{#if volumeBackupsStore.loadError}
			<div class="px-5 py-4 text-[12.5px] text-[var(--k-danger)]">
				{volumeBackupsStore.loadError}
			</div>
		{/if}
		{#each volumeBackupsStore.backups as backup (backup.fileName)}
			<div class="flex flex-wrap items-center justify-between gap-3 px-5 py-3">
				<div class="min-w-0 flex-1">
					<div class="truncate font-semibold">{backup.volumeName}</div>
					<div class="mt-0.5 truncate text-[12px] text-[var(--k-muted)] tabular-nums">
						{new Date(backup.createdAt * 1000).toLocaleString()} · {formatSizeCompact(
							backup.sizeBytes
						)} · {backup.fileName}
					</div>
				</div>
				{#if restoringFile === backup.fileName}
					<form
						class="flex flex-wrap items-center gap-2"
						onsubmit={(e) => void submitRestore(e, backup)}
					>
						<label class="flex items-center gap-2 text-[12px] text-[var(--k-muted)]">
							New volume
							<input
								type="text"
								bind:value={restoreName}
								spellcheck="false"
								class="font-keel-code h-8 w-56 rounded-[7px] border border-[var(--k-border)] bg-[var(--k-surface)] px-2.5 text-[12px] text-[var(--k-text)]"
							/>
						</label>
						<button
							type="submit"
							disabled={!online || transfer !== null || !restoreName.trim()}
							class="k-btn btn-primary px-3 py-1.5 text-[12px]"
						>
							Restore
						</button>
						<button
							type="button"
							class="k-btn btn-calm px-3 py-1.5 text-[12px]"
							onclick={() => (restoringFile = null)}
						>
							Close
						</button>
					</form>
				{:else}
					<div class="flex items-center gap-2">
						<button
							type="button"
							disabled={!online || transfer !== null}
							aria-label="Restore backup {backup.fileName}"
							class="k-btn btn-calm px-3 py-1.5 text-[12px]"
							onclick={() => openRestore(backup)}
						>
							Restore
						</button>
						<button
							type="button"
							disabled={transfer !== null}
							aria-label="Delete backup {backup.fileName}"
							class="k-btn btn-danger px-3 py-1.5 text-[12px]"
							onclick={() => void volumeBackupsStore.remove(backup)}
						>
							Delete
						</button>
					</div>
				{/if}
			</div>
		{:else}
			{#if !volumeBackupsStore.loadError}
				<div class="px-5 py-4 text-[12.5px] text-[var(--k-muted)]">
					No backups yet. Use Back Up next to a volume to save a copy.
				</div>
			{/if}
		{/each}
	</div>
</section>
