import { keelClient, normalizeKeelError } from '$lib/ipc/client';
import type { VolumeBackup } from '$lib/ipc/contracts';
import { imagesVolumesStore } from './imagesVolumes.svelte';
import { navStore } from './navigation.svelte';

export interface VolumeTransfer {
	id: string;
	kind: 'backup' | 'restore';
	volume: string;
	bytes: number;
	/** Known for a restore only: a volume's size is not known before it is read. */
	totalBytes: number | null;
	cancelling: boolean;
}

class VolumeBackupsStore {
	backups = $state<VolumeBackup[]>([]);
	folder = $state<string>('');
	loadError = $state<string | null>(null);
	transfer = $state<VolumeTransfer | null>(null);

	async load(): Promise<void> {
		try {
			const list = await keelClient.listVolumeBackups();
			this.backups = list.backups;
			this.folder = list.folder;
			this.loadError = null;
		} catch (err: unknown) {
			this.loadError = normalizeKeelError(err).message;
		}
	}

	/** Suggests the original name, which Compose recognises, unless that volume still exists. */
	suggestRestoreName(backup: VolumeBackup): string {
		const taken = new Set(imagesVolumesStore.volumes.map((v) => v.name));
		if (!taken.has(backup.volumeName)) return backup.volumeName;
		const base = `${backup.volumeName}-restored`;
		let candidate = base;
		for (let n = 2; taken.has(candidate); n += 1) candidate = `${base}-${n}`;
		return candidate;
	}

	async backup(volume: string): Promise<void> {
		await this.run('backup', volume, null, async (id, onBytes) => {
			const saved = await keelClient.backupVolume(volume, id, onBytes);
			await this.load();
			navStore.pushToast({
				tone: 'success',
				title: `Backed up '${volume}'`,
				detail: saved.fileName
			});
		});
	}

	async restore(backup: VolumeBackup, volume: string): Promise<boolean> {
		return this.run('restore', volume, backup.sizeBytes, async (id, onBytes) => {
			await keelClient.restoreVolumeBackup(backup.fileName, volume, id, onBytes);
			await imagesVolumesStore.loadVolumes(true);
			navStore.pushToast({
				tone: 'success',
				title: `Restored volume '${volume}'`,
				detail: backup.fileName
			});
		});
	}

	async cancel(): Promise<void> {
		if (!this.transfer) return;
		this.transfer.cancelling = true;
		try {
			await keelClient.cancelVolumeTransfer(this.transfer.id);
		} catch (err: unknown) {
			this.transfer.cancelling = false;
			this.reportError('Could not cancel', err);
		}
	}

	async remove(backup: VolumeBackup): Promise<void> {
		const accepted = await navStore.confirm({
			title: 'Delete this backup?',
			message: `Permanently deletes '${backup.fileName}'. The volume itself is not touched.`,
			confirmLabel: 'Delete Backup',
			cancelLabel: 'Cancel',
			danger: true
		});
		if (!accepted) return;
		try {
			await keelClient.deleteVolumeBackup(backup.fileName);
		} catch (err: unknown) {
			this.reportError('Could not delete the backup', err);
		}
		await this.load();
	}

	async openFolder(): Promise<void> {
		try {
			await keelClient.openVolumeBackupFolder();
		} catch (err: unknown) {
			this.reportError('Could not open the backup folder', err);
		}
	}

	private async run(
		kind: VolumeTransfer['kind'],
		volume: string,
		totalBytes: number | null,
		work: (id: string, onBytes: (bytes: number) => void) => Promise<void>
	): Promise<boolean> {
		if (this.transfer) return false;
		const id = crypto.randomUUID();
		this.transfer = { id, kind, volume, bytes: 0, totalBytes, cancelling: false };
		try {
			await work(id, (bytes) => {
				if (this.transfer?.id === id) this.transfer.bytes = bytes;
			});
			return true;
		} catch (err: unknown) {
			if (normalizeKeelError(err).code === 'BACKUP_CANCELLED') {
				navStore.pushToast({
					tone: 'info',
					title: kind === 'backup' ? 'Backup cancelled' : 'Restore cancelled',
					detail: 'Nothing was kept.'
				});
			} else {
				this.reportError(
					kind === 'backup' ? `Backup of '${volume}' failed` : `Restore to '${volume}' failed`,
					err
				);
			}
			return false;
		} finally {
			this.transfer = null;
		}
	}

	private reportError(title: string, err: unknown): void {
		const normalized = normalizeKeelError(err);
		navStore.pushToast({
			tone: 'danger',
			title,
			detail: normalized.detail
				? `${normalized.message}: ${normalized.detail}`
				: normalized.message
		});
	}
}

export const volumeBackupsStore = new VolumeBackupsStore();
