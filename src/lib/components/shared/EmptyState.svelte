<script lang="ts">
	import type { Snippet } from 'svelte';

	type EmptyTone = 'neutral' | 'paused' | 'danger';

	interface Props {
		title: string;
		description?: string;
		tone?: EmptyTone;
		compact?: boolean;
		maxWidthClass?: string;
		class?: string;
		icon?: Snippet;
		actions?: Snippet;
	}

	let {
		title,
		description,
		tone = 'neutral',
		compact = false,
		maxWidthClass = 'max-w-[380px]',
		class: className = '',
		icon,
		actions
	}: Props = $props();

	const iconBoxClasses = $derived.by(() => {
		switch (tone) {
			case 'paused':
				return 'bg-[var(--k-paused-bg)] text-[var(--k-paused)]';
			case 'danger':
				return 'bg-[var(--k-danger-bg)] text-[var(--k-danger)]';
			case 'neutral':
			default:
				return 'border border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] text-[var(--k-text-secondary)]';
		}
	});
</script>

<div
	class="flex flex-col items-center justify-center gap-3 text-center {compact ? 'p-8' : 'flex-1 p-8'} {className}"
>
	{#if icon}
		<span class="flex h-11 w-11 items-center justify-center rounded-xl {iconBoxClasses}">
			{@render icon()}
		</span>
	{/if}
	<div class={maxWidthClass}>
		<h2 class="text-[14px] font-semibold text-[var(--k-text)]">
			{title}
		</h2>
		{#if description}
			<p class="mt-1 text-[12.5px] text-[var(--k-muted)]">
				{description}
			</p>
		{/if}
	</div>
	{#if actions}
		<div class="mt-1 flex flex-wrap items-center justify-center gap-2">
			{@render actions()}
		</div>
	{/if}
</div>
