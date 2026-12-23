import { keelClient, normalizeKeelError, type EngineStatus } from '$lib/ipc/client';
import { navStore } from '$lib/stores/navigation.svelte';

/**
 * Restarts WSL2. `wsl --shutdown` stops every distro, so other running ones need an explicit yes.
 * Resolves to `null` when the user keeps them running.
 */
export async function restartWsl2WithConsent(): Promise<EngineStatus | null> {
	try {
		return await keelClient.restartWsl2(false);
	} catch (err: unknown) {
		const normalized = normalizeKeelError(err);
		if (normalized.code !== 'WSL_OTHER_DISTROS_RUNNING') throw err;
		const distros = normalized.detail ?? 'other running distro(s)';
		const accepted = await navStore.confirm({
			title: 'Other WSL2 distros are running',
			message: `Restarting WSL2 also stops: ${distros}. Save work inside those distros before continuing.`,
			confirmLabel: 'Shut Down All & Restart',
			cancelLabel: 'Cancel',
			danger: true
		});
		return accepted ? keelClient.restartWsl2(true) : null;
	}
}
