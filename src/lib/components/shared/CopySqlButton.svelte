<script lang="ts">
	import { onDestroy } from 'svelte';
	import { Check, Copy } from 'lucide-svelte';

	interface Props {
		text: string;
		ariaLabel?: string;
		label?: string;
		disabled?: boolean;
	}

	let { text, ariaLabel = 'Copy SQL', label = 'Copy', disabled = false }: Props = $props();

	let copied = $state(false);
	let resetTimer: ReturnType<typeof setTimeout> | null = null;

	function clearResetTimer(): void {
		if (resetTimer !== null) {
			clearTimeout(resetTimer);
			resetTimer = null;
		}
	}

	async function handleCopy(): Promise<void> {
		if (disabled || !text) return;
		try {
			await navigator.clipboard.writeText(text);
			copied = true;
			clearResetTimer();
			resetTimer = setTimeout(() => {
				copied = false;
				resetTimer = null;
			}, 1800);
		} catch {
			copied = false;
		}
	}

	onDestroy(clearResetTimer);
</script>

<button
	type="button"
	{disabled}
	aria-label={ariaLabel}
	onclick={() => void handleCopy()}
	class="k-btn btn-calm h-6 px-2 text-[11px]"
>
	{#if copied}
		<Check size={11} />
		<span>Copied</span>
	{:else}
		<Copy size={11} />
		<span>{label}</span>
	{/if}
</button>
