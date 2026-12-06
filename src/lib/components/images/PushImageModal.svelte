<script lang="ts">
	import { goto } from '$app/navigation';
	import { AlertTriangle, CheckCircle2, Loader2, Settings, Upload } from 'lucide-svelte';
	import CustomDropdown, {
		type DropdownOption
	} from '$lib/components/shared/CustomDropdown.svelte';
	import type { KeelIpcError, PushProgressEvent } from '$lib/ipc/client';
	import type { ImageSummary } from '$lib/ipc/contracts';
	import { buildsNetworksStore } from '$lib/stores/buildsNetworks.svelte';
	import { imagesVolumesStore, parseRepoTag } from '$lib/stores/imagesVolumes.svelte';
	import { navStore, OVERLAY_PRIORITY } from '$lib/stores/navigation.svelte';

	interface Props {
		open: boolean;
		image: ImageSummary | null;
		onClose: () => void;
	}

	let { open, image, onClose }: Props = $props();

	interface LayerProgress {
		id: string;
		status: string;
		progress: string | null;
		percent: number;
	}

	let targetRepository = $state<string>('');
	let targetTag = $state<string>('latest');
	let selectedRegistryId = $state<string>('auto');
	let pushing = $state<boolean>(false);
	let statusLine = $state<string>('');
	let layers = $state<LayerProgress[]>([]);
	let validationError = $state<string | null>(null);
	let pushError = $state<KeelIpcError | null>(null);
	let repoInputEl = $state<HTMLInputElement | null>(null);
	let abortController: AbortController | null = null;

	const sourceParsed = $derived(
		image ? parseRepoTag(image.repoTags[0], image.dangling) : null
	);

	const detectedRegistryHost = $derived.by<string | null>(() => {
		const trimmed = targetRepository.trim();
		const slashIdx = trimmed.indexOf('/');
		if (slashIdx <= 0) return null;
		const firstSeg = trimmed.slice(0, slashIdx).toLowerCase();
		if (firstSeg.includes('.') || firstSeg.includes(':') || firstSeg === 'localhost') {
			return firstSeg;
		}
		return null;
	});

	const registryOptions = $derived<DropdownOption<string>[]>([
		{
			value: 'auto',
			label: 'Auto-match / Anonymous',
			hint: 'Auto-resolves saved WinCred profile by host, or pushes anonymously'
		},
		...buildsNetworksStore.registries.map((reg) => ({
			value: reg.id,
			label: reg.label,
			hint: `${reg.username || 'token'} @ ${reg.serverAddress}`
		}))
	]);

	const overallPercent = $derived.by(() => {
		if (layers.length === 0) return pushing ? 8 : 0;
		const sum = layers.reduce((acc, item) => acc + item.percent, 0);
		return Math.min(100, Math.round(sum / layers.length));
	});

	function resetForm(): void {
		const parsed = image ? parseRepoTag(image.repoTags[0], image.dangling) : null;
		targetRepository = parsed && !parsed.isDangling ? parsed.repository : '';
		targetTag = parsed && !parsed.isDangling ? parsed.tag : 'latest';
		selectedRegistryId = 'auto';
		pushing = false;
		statusLine = '';
		layers = [];
		validationError = null;
		pushError = null;
		abortController = null;
	}

	function handleClose(): void {
		if (pushing && abortController) {
			abortController.abort();
			abortController = null;
			pushing = false;
		}
		onClose();
	}

	$effect(() => {
		if (!open) return;
		resetForm();
		void buildsNetworksStore.loadRegistries();
		queueMicrotask(() => {
			repoInputEl?.focus();
		});
		return navStore.registerOverlay('push-image-modal', OVERLAY_PRIORITY.FORM_MODAL, handleClose);
	});

	$effect(() => {
		if (!open || !detectedRegistryHost) {
			return;
		}
		const matched = buildsNetworksStore.registries.find(
			(r) => r.serverAddress.toLowerCase() === detectedRegistryHost
		);
		if (matched && selectedRegistryId === 'auto') {
			selectedRegistryId = matched.id;
		}
	});

	function handleProgress(event: PushProgressEvent): void {
		statusLine = event.status || statusLine;
		if (!event.id) return;

		let pct = 15;
		const lower = event.status.toLowerCase();
		if (
			lower.includes('pushed') ||
			lower.includes('mounted') ||
			lower.includes('already exists')
		) {
			pct = 100;
		} else if (
			event.current !== null &&
			event.total !== null &&
			event.total > 0
		) {
			pct = Math.max(5, Math.min(99, Math.round((event.current / event.total) * 100)));
		} else if (lower.includes('pushing')) {
			pct = 45;
		} else if (lower.includes('preparing')) {
			pct = 20;
		}

		const nextLayer: LayerProgress = {
			id: event.id,
			status: event.status,
			progress: event.progress,
			percent: pct
		};

		const existingIdx = layers.findIndex((item) => item.id === event.id);
		if (existingIdx >= 0) {
			layers = layers.map((item, idx) => (idx === existingIdx ? nextLayer : item));
		} else {
			layers = [...layers, nextLayer].slice(-64);
		}
	}

	async function handleSubmit(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		if (pushing || !image || !sourceParsed) return;

		const repo = targetRepository.trim();
		const tag = targetTag.trim() || 'latest';

		if (!repo) {
			validationError =
				'Target repository is required (e.g. 192.168.1.50:5000/oms-api or ghcr.io/org/app).';
			return;
		}
		if (/\s/.test(repo) || /\s/.test(tag)) {
			validationError = 'Target repository and tag cannot contain whitespace.';
			return;
		}

		validationError = null;
		pushError = null;
		pushing = true;
		statusLine = `Tagging & pushing ${repo}:${tag}...`;
		layers = [];

		const controller = new AbortController();
		abortController = controller;

		try {
			const { result, error, cancelled } = await imagesVolumesStore.pushImage({
				sourceImage: sourceParsed.fullRef,
				targetRepository: repo,
				targetTag: tag,
				registryProfileId: selectedRegistryId === 'auto' ? null : selectedRegistryId,
				onProgress: handleProgress,
				signal: controller.signal
			});

			if (error) {
				pushError = error;
			} else if (result && !cancelled && !controller.signal.aborted) {
				onClose();
			}
		} finally {
			if (abortController === controller) {
				abortController = null;
			}
			pushing = false;
		}
	}

	function handleOpenSettingsAction(): void {
		const host = detectedRegistryHost ?? '';
		const params = new URLSearchParams();
		if (pushError?.code === 'REGISTRY_HTTPS_REQUIRED') {
			params.set('section', 'daemon');
			if (host) params.set('addInsecure', host);
		} else if (pushError?.code === 'REGISTRY_CERT_UNTRUSTED') {
			params.set('section', 'daemon');
			if (host) params.set('addCaHost', host);
		} else if (pushError?.code === 'REGISTRY_UNAUTHORIZED') {
			params.set('section', 'registries');
			if (host) params.set('loginHost', host);
		} else {
			params.set('section', 'daemon');
		}
		onClose();
		void goto(`/settings?${params.toString()}`);
	}

	function handleBackdropClick(event: MouseEvent): void {
		if (event.target === event.currentTarget && !pushing) {
			onClose();
		}
	}
</script>

{#if open && image && sourceParsed}
	<!-- svelte-ignore a11y_click_events_have_key_events -->
	<!-- svelte-ignore a11y_no_static_element_interactions -->
	<div class="k-modal-backdrop px-4" onclick={handleBackdropClick}>
		<div
			role="dialog"
			aria-modal="true"
			aria-labelledby="push-image-modal-title"
			class="k-modal flex max-h-[86vh] w-full max-w-[500px] flex-col overflow-hidden"
		>
			<form class="flex min-h-0 flex-1 flex-col overflow-hidden" onsubmit={handleSubmit}>
				<div class="flex items-start justify-between gap-3 border-b border-[var(--k-border)] px-5 py-4">
					<div class="min-w-0">
						<h2
							id="push-image-modal-title"
							class="flex items-center gap-2 text-[15.5px] font-bold tracking-tight text-[var(--k-text-primary)]"
						>
							<Upload size={15} class="shrink-0 text-[var(--k-text-secondary)]" />
							<span>Tag &amp; Push Image</span>
						</h2>
						<p class="mt-0.5 truncate text-[12px] text-[var(--k-muted)]">
							Source:
							<span class="font-keel-code font-medium text-[var(--k-text-primary)]">
								{sourceParsed.fullRef}
							</span>
						</p>
					</div>
					<button
						type="button"
						aria-label="Close modal"
						class="flex h-7 w-7 shrink-0 items-center justify-center rounded-[7px] text-[var(--k-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text-primary)]"
						onclick={handleClose}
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

				<div class="k-vscroll space-y-3.5 overflow-y-auto p-5 text-[12.5px]">
					<div class="grid grid-cols-1 gap-3 sm:grid-cols-[1fr_132px]">
						<div class="space-y-1">
							<label for="push-target-repo" class="block text-[11.5px] text-[var(--k-muted)]">
								Target Repository
							</label>
							<input
								bind:this={repoInputEl}
								id="push-target-repo"
								type="text"
								required
								bind:value={targetRepository}
								placeholder="e.g. 192.168.1.50:5000/oms-api"
								disabled={pushing}
								class="font-keel-code w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[12px] text-[var(--k-text-primary)] outline-none transition-colors focus:border-[var(--k-text)] disabled:opacity-60"
							/>
						</div>
						<div class="space-y-1">
							<label for="push-target-tag" class="block text-[11.5px] text-[var(--k-muted)]">
								Target Tag
							</label>
							<input
								id="push-target-tag"
								type="text"
								required
								bind:value={targetTag}
								placeholder="v1.2.3"
								disabled={pushing}
								class="font-keel-code w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[12px] text-[var(--k-text-primary)] outline-none transition-colors focus:border-[var(--k-text)] disabled:opacity-60"
							/>
						</div>
					</div>

					<div class="space-y-1">
						<span class="block text-[11.5px] text-[var(--k-muted)]">
							Registry Credentials (WinCred)
						</span>
						<CustomDropdown
							options={registryOptions}
							bind:value={selectedRegistryId}
							disabled={pushing}
							ariaLabel="Select registry credentials for push"
							class="w-full"
						/>
					</div>

					{#if pushing || layers.length > 0}
						<div class="k-inset-card flex flex-col gap-2 p-3">
							<div class="flex items-center justify-between gap-2 text-[11.5px]">
								<span class="inline-flex min-w-0 items-center gap-1.5 font-medium text-[var(--k-text-primary)]">
									{#if pushing}
										<Loader2 size={13} class="shrink-0 animate-spin text-[var(--k-text-secondary)]" />
									{:else if !pushError}
										<CheckCircle2 size={13} class="shrink-0 text-[var(--k-success)]" />
									{:else}
										<AlertTriangle size={13} class="shrink-0 text-[var(--k-danger)]" />
									{/if}
									<span class="truncate">{statusLine || 'Pushing layers...'}</span>
								</span>
								<span class="font-keel-code shrink-0 text-[var(--k-muted)] tabular-nums">
									{overallPercent}%
								</span>
							</div>

							<div class="h-1.5 w-full overflow-hidden rounded-full bg-[var(--k-seg-bg)]">
								<div
									class="h-full rounded-full bg-[var(--k-accent)] transition-all duration-200"
									style:width={`${overallPercent}%`}
								></div>
							</div>

							{#if layers.length > 0}
								<div class="k-vscroll font-keel-code flex max-h-[132px] flex-col gap-1 overflow-y-auto pt-1 text-[11px]">
									{#each layers as layer (layer.id)}
										<div class="flex items-center justify-between gap-2 text-[var(--k-text-secondary)]">
											<span class="truncate">
												<span class="text-[var(--k-muted)]">{layer.id.slice(0, 12)}</span>
												&middot; {layer.status}
											</span>
											<span class="shrink-0 text-[var(--k-muted)] tabular-nums">
												{layer.progress ?? `${layer.percent}%`}
											</span>
										</div>
									{/each}
								</div>
							{/if}
						</div>
					{/if}

					{#if validationError}
						<div
							role="alert"
							class="rounded-[7px] border border-[var(--k-danger-border)] bg-[var(--k-danger-bg)] px-3 py-2 text-[12px] text-[var(--k-danger)]"
						>
							{validationError}
						</div>
					{/if}

					{#if pushError}
						<div
							role="alert"
							class="space-y-2 rounded-[8px] border border-[var(--k-danger-border)] bg-[var(--k-danger-bg)] px-3.5 py-2.5 text-[12px] text-[var(--k-danger)]"
						>
							<div class="font-semibold">{pushError.message}</div>
							{#if pushError.detail}
								<div class="font-keel-code break-all text-[11px] opacity-85">
									{pushError.detail}
								</div>
							{/if}
							{#if pushError.code === 'REGISTRY_HTTPS_REQUIRED' || pushError.code === 'REGISTRY_CERT_UNTRUSTED' || pushError.code === 'REGISTRY_UNAUTHORIZED'}
								<div class="pt-1">
									<button
										type="button"
										onclick={handleOpenSettingsAction}
										class="k-btn btn-calm inline-flex items-center gap-1.5 px-2.5 py-1 text-[11.5px]"
									>
										<Settings size={12} />
										{#if pushError.code === 'REGISTRY_HTTPS_REQUIRED'}
											Add to Insecure Registries in Settings
										{:else if pushError.code === 'REGISTRY_CERT_UNTRUSTED'}
											Upload Custom CA Cert in Settings
										{:else}
											Sign In to Registry in Settings
										{/if}
									</button>
								</div>
							{/if}
						</div>
					{/if}
				</div>

				<div class="flex items-center justify-end gap-2 border-t border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] px-5 py-3.5">
					<button
						type="button"
						class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
						onclick={handleClose}
					>
						{pushing ? 'Cancel Push' : 'Cancel'}
					</button>
					<button
						type="submit"
						class="k-btn btn-primary px-3.5 py-1.5 text-[12.5px]"
						disabled={pushing}
					>
						{pushing ? 'Pushing...' : 'Tag & Push'}
					</button>
				</div>
			</form>
		</div>
	</div>
{/if}
