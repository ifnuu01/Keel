<script lang="ts">
	import { navStore, OVERLAY_PRIORITY } from '$lib/stores/navigation.svelte';

	let cancelBtnEl = $state<HTMLButtonElement | null>(null);
	let confirmBtnEl = $state<HTMLButtonElement | null>(null);

	$effect(() => {
		const req = navStore.activeConfirm;
		if (!req) return;
		const unregister = navStore.registerOverlay(
			'confirm-dialog',
			OVERLAY_PRIORITY.CONFIRM_DIALOG,
			() => navStore.resolveConfirm(false)
		);
		queueMicrotask(() => {
			if (navStore.activeConfirm !== req) return;
			if (req.danger) {
				cancelBtnEl?.focus();
			} else {
				confirmBtnEl?.focus();
			}
		});
		return unregister;
	});

	function handleBackdropClick(event: MouseEvent): void {
		if (event.target === event.currentTarget) {
			navStore.resolveConfirm(false);
		}
	}
</script>

{#if navStore.activeConfirm}
	{@const req = navStore.activeConfirm}
	<!-- svelte-ignore a11y_click_events_have_key_events -->
	<!-- svelte-ignore a11y_no_static_element_interactions -->
	<div
		id="confirm-modal"
		class="k-modal-backdrop z-[100] px-4"
		onclick={handleBackdropClick}
	>
		<div
			role="alertdialog"
			aria-modal="true"
			aria-labelledby="confirm-modal-title"
			aria-describedby="confirm-modal-desc"
			class="k-modal w-full max-w-[420px] space-y-4 p-5"
		>
			<div class="space-y-1">
				<h2
					id="confirm-modal-title"
					class="text-[15.5px] font-bold tracking-tight text-[var(--k-text-primary)]"
				>
					{req.title}
				</h2>
				<p
					id="confirm-modal-desc"
					class="whitespace-pre-line break-words text-[13px] leading-relaxed text-[var(--k-text-muted)]"
				>
					{req.message}
				</p>
			</div>

			<div class="flex items-center justify-end gap-2 border-t border-[var(--k-border)] pt-3">
				<button
					bind:this={cancelBtnEl}
					type="button"
					class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
					onclick={() => navStore.resolveConfirm(false)}
				>
					{req.cancelLabel ?? 'Cancel'}
				</button>
				<button
					bind:this={confirmBtnEl}
					type="button"
					class="k-btn {req.danger ? 'btn-danger' : 'btn-primary'} px-3.5 py-1.5 text-[12.5px]"
					onclick={() => navStore.resolveConfirm(true)}
				>
					{req.confirmLabel ?? 'Confirm'}
				</button>
			</div>
		</div>
	</div>
{/if}
