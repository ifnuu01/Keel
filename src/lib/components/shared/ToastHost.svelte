<script lang="ts">
	import { navStore, type ToastTone } from '$lib/stores/navigation.svelte';

	function dotColor(tone: ToastTone): string {
		switch (tone) {
			case 'success':
				return 'var(--k-running)';
			case 'warning':
				return 'var(--k-paused)';
			case 'danger':
				return 'var(--k-danger)';
			default:
				return 'var(--k-text-muted)';
		}
	}
</script>

<div
	id="toast-host"
	aria-live="polite"
	aria-atomic="false"
	class="pointer-events-none fixed right-4 bottom-9 z-[95] flex max-w-[360px] flex-col items-end gap-2"
>
	{#each navStore.toasts as toast (toast.id)}
		<!-- svelte-ignore a11y_click_events_have_key_events -->
		<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
		<div
			role="status"
			title="Click to dismiss"
			class="k-toast pointer-events-auto flex cursor-pointer items-center gap-2.5 rounded-[8px] border border-[var(--k-border-strong)] bg-[var(--k-surface-solid)] px-3.5 py-2.5 text-[12.5px] text-[var(--k-text-primary)] shadow-lg"
			onclick={() => navStore.dismissToast(toast.id)}
		>
			<span
				class="h-2 w-2 shrink-0 rounded-full"
				style="background: {dotColor(toast.tone)};"
				aria-hidden="true"
			></span>

			<div class="min-w-0 break-words">
				<div class="leading-snug text-[var(--k-text-primary)]">{toast.title}</div>
				{#if toast.detail}
					<div class="mt-0.5 text-[11.5px] leading-snug text-[var(--k-text-muted)]">
						{toast.detail}
					</div>
				{/if}
			</div>
		</div>
	{/each}
</div>
