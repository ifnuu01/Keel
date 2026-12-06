<script lang="ts">
	import { CheckCircle2, Loader2 } from 'lucide-svelte';
	import CustomDropdown, {
		type DropdownOption
	} from '$lib/components/shared/CustomDropdown.svelte';
	import type { PullProgressEvent, RegistryAuth } from '$lib/ipc/client';
	import { buildsNetworksStore } from '$lib/stores/buildsNetworks.svelte';
	import { imagesVolumesStore } from '$lib/stores/imagesVolumes.svelte';
	import { navStore, OVERLAY_PRIORITY } from '$lib/stores/navigation.svelte';

	interface Props {
		open: boolean;
		onClose: () => void;
	}

	let { open, onClose }: Props = $props();

	interface LayerProgress {
		id: string;
		status: string;
		progress: string | null;
		percent: number;
	}

	let repoRef = $state<string>('redis:7.4-alpine');
	let selectedRegistryId = $state<string>('public');
	let pulling = $state<boolean>(false);
	let statusLine = $state<string>('');
	let layers = $state<LayerProgress[]>([]);
	let validationError = $state<string | null>(null);
	let repoInputEl = $state<HTMLInputElement | null>(null);
	let abortController: AbortController | null = null;

	const detectedRegistryHost = $derived.by<string | null>(() => {
		const trimmed = repoRef.trim();
		const slashIdx = trimmed.indexOf('/');
		if (slashIdx <= 0) return null;
		const firstSeg = trimmed.slice(0, slashIdx).toLowerCase();
		if (firstSeg.includes('.') || firstSeg.includes(':') || firstSeg === 'localhost') {
			return firstSeg;
		}
		return null;
	});

	const showRegistrySelector = $derived(
		Boolean(detectedRegistryHost) && buildsNetworksStore.registries.length > 0
	);

	const registryOptions = $derived<DropdownOption<string>[]>([
		{ value: 'public', label: 'Public / Anonymous', hint: 'Unauthenticated registry pull' },
		...buildsNetworksStore.registries.map((reg) => ({
			value: reg.id,
			label: reg.label,
			hint: `${reg.username || 'token'} @ ${reg.serverAddress}`
		}))
	]);

	const overallPercent = $derived.by(() => {
		if (layers.length === 0) return pulling ? 8 : 0;
		const sum = layers.reduce((acc, item) => acc + item.percent, 0);
		return Math.min(100, Math.round(sum / layers.length));
	});

	function resetForm(): void {
		repoRef = 'redis:7.4-alpine';
		selectedRegistryId = 'public';
		pulling = false;
		statusLine = '';
		layers = [];
		validationError = null;
		abortController = null;
	}

	function handleClose(): void {
		if (pulling && abortController) {
			abortController.abort();
			abortController = null;
			pulling = false;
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
		return navStore.registerOverlay('pull-image-modal', OVERLAY_PRIORITY.FORM_MODAL, handleClose);
	});

	$effect(() => {
		if (!open || !detectedRegistryHost) {
			selectedRegistryId = 'public';
			return;
		}
		const matched = buildsNetworksStore.registries.find(
			(r) => r.serverAddress.toLowerCase() === detectedRegistryHost
		);
		if (matched) {
			selectedRegistryId = matched.id;
		}
	});

	function splitRepoAndTag(rawRef: string): { image: string; resolvedTag: string } {
		const trimmed = rawRef.trim();
		const lastSlash = trimmed.lastIndexOf('/');
		const lastColon = trimmed.lastIndexOf(':');

		if (lastColon > lastSlash) {
			const embeddedImage = trimmed.slice(0, lastColon).trim();
			const embeddedTag = trimmed.slice(lastColon + 1).trim();
			return {
				image: embeddedImage,
				resolvedTag: embeddedTag || 'latest'
			};
		}

		return {
			image: trimmed,
			resolvedTag: 'latest'
		};
	}

	function handleProgress(event: PullProgressEvent): void {
		statusLine = event.status || statusLine;
		if (!event.id) return;

		let pct = 15;
		const lower = event.status.toLowerCase();
		if (lower.includes('complete') || lower.includes('already exists')) {
			pct = 100;
		} else if (
			event.current !== null &&
			event.total !== null &&
			event.total > 0
		) {
			pct = Math.max(5, Math.min(99, Math.round((event.current / event.total) * 100)));
		} else if (lower.includes('extracting')) {
			pct = 75;
		} else if (lower.includes('verifying')) {
			pct = 65;
		} else if (lower.includes('downloading')) {
			pct = 40;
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
			layers = [...layers, nextLayer];
		}
	}

	async function handleSubmit(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		if (pulling) return;

		const { image, resolvedTag } = splitRepoAndTag(repoRef);
		if (!image) {
			validationError = 'Image repository is required (e.g. nginx:alpine or ghcr.io/org/app:latest).';
			return;
		}
		if (/\s/.test(image) || /\s/.test(resolvedTag)) {
			validationError = 'Image reference and tag cannot contain whitespace.';
			return;
		}

		const fullRef = `${image}:${resolvedTag}`;
		const alreadyPresent = imagesVolumesStore.images.some((img) =>
			img.repoTags.some((t) => t === fullRef || (resolvedTag === 'latest' && t === image))
		);
		if (alreadyPresent) {
			navStore.pushToast({
				tone: 'info',
				title: `Image ${fullRef} is already present locally`
			});
			onClose();
			return;
		}

		validationError = null;
		pulling = true;
		statusLine = `Connecting to registry for ${fullRef}...`;
		layers = [];

		let auth: RegistryAuth | undefined;
		if (selectedRegistryId !== 'public') {
			const profile = buildsNetworksStore.registries.find((r) => r.id === selectedRegistryId);
			if (profile) {
				auth = {
					serverAddress: profile.serverAddress,
					username: profile.username
				};
			}
		}

		const controller = new AbortController();
		abortController = controller;

		try {
			const result = await imagesVolumesStore.pullImage({
				image,
				tag: resolvedTag,
				auth,
				onProgress: handleProgress,
				signal: controller.signal
			});
			if (result && !controller.signal.aborted) {
				onClose();
			}
		} finally {
			if (abortController === controller) {
				abortController = null;
			}
			pulling = false;
		}
	}

	function handleBackdropClick(event: MouseEvent): void {
		if (event.target === event.currentTarget && !pulling) {
			onClose();
		}
	}
</script>

{#if open}
	<!-- svelte-ignore a11y_click_events_have_key_events -->
	<!-- svelte-ignore a11y_no_static_element_interactions -->
	<div class="k-modal-backdrop px-4" onclick={handleBackdropClick}>
		<div
			role="dialog"
			aria-modal="true"
			aria-labelledby="pull-image-modal-title"
			class="k-modal flex max-h-[86vh] w-full max-w-[480px] flex-col overflow-hidden"
		>
			<form class="flex min-h-0 flex-1 flex-col overflow-hidden" onsubmit={handleSubmit}>
			<div class="flex items-start justify-between gap-3 border-b border-[var(--k-border)] px-5 py-4">
				<div>
					<h2
						id="pull-image-modal-title"
						class="text-[15.5px] font-bold tracking-tight text-[var(--k-text-primary)]"
					>
						Pull OCI Image
					</h2>
					<p class="mt-0.5 text-[12.5px] leading-relaxed text-[var(--k-muted)]">
						Download an image from Docker Hub or ghcr.io into local WSL2 storage.
					</p>
				</div>
				<button
					type="button"
					aria-label="Close modal"
					class="flex h-7 w-7 items-center justify-center rounded-[7px] text-[var(--k-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text-primary)]"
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
				<div class="space-y-1">
					<label for="pi-ref" class="block text-[11.5px] text-[var(--k-muted)]">
						Repository : Tag
					</label>
					<input
						bind:this={repoInputEl}
						id="pi-ref"
						type="text"
						required
						bind:value={repoRef}
						placeholder="e.g. nginx:alpine or ghcr.io/org/app:latest"
						disabled={pulling}
						class="font-keel-code w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[12px] text-[var(--k-text-primary)] outline-none transition-colors focus:border-[var(--k-text)] disabled:opacity-60"
					/>
				</div>

				{#if showRegistrySelector}
					<div class="space-y-1">
						<span class="block text-[11.5px] text-[var(--k-muted)]">
							Registry Credentials
						</span>
						<CustomDropdown
							options={registryOptions}
							bind:value={selectedRegistryId}
							disabled={pulling}
							ariaLabel="Select registry credentials"
							class="w-full"
						/>
					</div>
				{/if}

				{#if pulling || layers.length > 0}
					<div class="k-inset-card flex flex-col gap-2 p-3">
						<div class="flex items-center justify-between gap-2 text-[11.5px]">
							<span class="inline-flex min-w-0 items-center gap-1.5 font-medium text-[var(--k-text-primary)]">
								{#if pulling}
									<Loader2 size={13} class="shrink-0 animate-spin text-[var(--k-text-secondary)]" />
								{:else}
									<CheckCircle2 size={13} class="shrink-0 text-[var(--k-success)]" />
								{/if}
								<span class="truncate">{statusLine || 'Pulling layers...'}</span>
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
											· {layer.status}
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
			</div>

			<div class="flex items-center justify-end gap-2 border-t border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] px-5 py-3.5">
				<button
					type="button"
					class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
					onclick={handleClose}
				>
					{pulling ? 'Cancel Pull' : 'Cancel'}
				</button>
				<button
					type="submit"
					class="k-btn btn-primary px-3.5 py-1.5 text-[12.5px]"
					disabled={pulling}
				>
					{pulling ? 'Pulling...' : 'Pull Image'}
				</button>
			</div>
			</form>
		</div>
	</div>
{/if}
