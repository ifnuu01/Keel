<script lang="ts">
	import type { BuildImageSpec } from '$lib/ipc/client';
	import { navStore, OVERLAY_PRIORITY } from '$lib/stores/navigation.svelte';

	interface Props {
		open: boolean;
		submitting?: boolean;
		initialTag?: string;
		initialContextPath?: string;
		initialDockerfile?: string;
		onClose: () => void;
		onSubmit: (spec: BuildImageSpec) => Promise<void> | void;
	}

	const DEFAULT_CONTEXT_PATH = '';
	const DEFAULT_TAG = 'acme-worker:dev';
	const DEFAULT_DOCKERFILE = 'Dockerfile';

	let {
		open,
		submitting = false,
		initialTag = '',
		initialContextPath = '',
		initialDockerfile = DEFAULT_DOCKERFILE,
		onClose,
		onSubmit
	}: Props = $props();

	let contextPath = $state<string>(DEFAULT_CONTEXT_PATH);
	let tag = $state<string>(DEFAULT_TAG);
	let dockerfile = $state<string>(DEFAULT_DOCKERFILE);
	let noCache = $state<boolean>(false);
	let validationError = $state<string | null>(null);
	let ctxInputEl = $state<HTMLInputElement | null>(null);

	$effect(() => {
		if (!open) return;
		contextPath = initialContextPath.trim() || DEFAULT_CONTEXT_PATH;
		tag = initialTag.trim() || DEFAULT_TAG;
		dockerfile = initialDockerfile.trim() || DEFAULT_DOCKERFILE;
		noCache = false;
		validationError = null;
		const rafId =
			typeof requestAnimationFrame !== 'undefined'
				? requestAnimationFrame(() => ctxInputEl?.focus())
				: 0;
		const unregister = navStore.registerOverlay(
			'build-image-modal',
			OVERLAY_PRIORITY.FORM_MODAL,
			() => {
				if (!submitting) onClose();
			}
		);
		return () => {
			if (rafId && typeof cancelAnimationFrame !== 'undefined') {
				cancelAnimationFrame(rafId);
			}
			unregister();
		};
	});

	async function handleSubmit(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		const trimmedContext = contextPath.trim();
		const trimmedTag = tag.trim();
		const trimmedDockerfile = dockerfile.trim() || DEFAULT_DOCKERFILE;

		if (!trimmedContext) {
			validationError = 'Build context directory is required.';
			return;
		}
		if (!trimmedTag) {
			validationError = 'Image tag is required (e.g. acme-worker:dev).';
			return;
		}
		if (/\s/.test(trimmedTag)) {
			validationError = 'Image tag cannot contain spaces.';
			return;
		}

		validationError = null;
		await onSubmit({
			tag: trimmedTag,
			contextPath: trimmedContext,
			dockerfile: trimmedDockerfile,
			noCache,
			buildArgs: {}
		});
	}

	function handleBackdropClick(event: MouseEvent): void {
		if (event.target === event.currentTarget && !submitting) {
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
			aria-labelledby="build-image-modal-title"
			class="k-modal flex max-h-[86vh] w-full max-w-[480px] flex-col overflow-hidden"
		>
			<form onsubmit={handleSubmit} class="flex min-h-0 flex-1 flex-col">
			<div class="flex items-start justify-between gap-3 border-b border-[var(--k-border)] px-5 py-4">
				<div>
					<h2 id="build-image-modal-title" class="text-[15.5px] font-bold tracking-tight">
						Build OCI Image
					</h2>
					<p class="mt-0.5 text-[12.5px] leading-relaxed text-[var(--k-muted)]">
						Run BuildKit inside keel-wsl using a local context path and Dockerfile.
					</p>
				</div>
				<button
					type="button"
					onclick={onClose}
					disabled={submitting}
					class="flex h-7 w-7 items-center justify-center rounded-[7px] text-[var(--k-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)]"
					aria-label="Close modal"
				>
					<svg width="12" height="12" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round">
						<path d="M2 2l8 8M10 2l-8 8" />
					</svg>
				</button>
			</div>

			<div class="k-vscroll space-y-3.5 overflow-y-auto p-5 text-[12.5px]">
				<div class="space-y-1">
					<label for="bld-ctx" class="block text-[11.5px] text-[var(--k-muted)]">
						Build Context Directory
					</label>
					<input
						bind:this={ctxInputEl}
						id="bld-ctx"
						type="text"
						required
						bind:value={contextPath}
						placeholder="e.g. C:\projects\my-api"
						disabled={submitting}
						class="font-keel-code w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[12px] outline-none focus:border-[var(--k-text)]"
					/>
				</div>

				<div class="grid grid-cols-2 gap-3">
					<div class="space-y-1">
						<label for="bld-tag" class="block text-[11.5px] text-[var(--k-muted)]">
							Image Tag
						</label>
						<input
							id="bld-tag"
							type="text"
							required
							bind:value={tag}
							disabled={submitting}
							class="font-keel-code w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[12px] outline-none focus:border-[var(--k-text)]"
						/>
					</div>
					<div class="space-y-1">
						<label for="bld-file" class="block text-[11.5px] text-[var(--k-muted)]">
							Dockerfile
						</label>
						<input
							id="bld-file"
							type="text"
							bind:value={dockerfile}
							disabled={submitting}
							class="font-keel-code w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[12px] outline-none focus:border-[var(--k-text)]"
						/>
					</div>
				</div>

				<label class="flex cursor-pointer items-center gap-2 pt-1 text-[12px]">
					<input
						id="bld-nocache"
						type="checkbox"
						bind:checked={noCache}
						disabled={submitting}
						class="k-check"
					/>
					<span>Do not use cache when building image (--no-cache)</span>
				</label>

				{#if validationError}
					<div
						role="alert"
						class="rounded-[8px] border border-[var(--k-danger-border)] bg-[var(--k-danger-bg)] px-3 py-2 text-[12px] text-[var(--k-danger)]"
					>
						{validationError}
					</div>
				{/if}
			</div>

			<div class="flex items-center justify-end gap-2 border-t border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] px-5 py-3.5">
				<button
					type="button"
					onclick={onClose}
					disabled={submitting}
					class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
				>
					Cancel
				</button>
				<button
					id="action-modal-submit"
					type="submit"
					disabled={submitting}
					class="k-btn btn-primary px-3.5 py-1.5 text-[12.5px]"
				>
					{submitting ? 'Building...' : 'Build Image'}
				</button>
			</div>
			</form>
		</div>
	</div>
{/if}
