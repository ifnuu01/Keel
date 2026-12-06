<script lang="ts">
	import type { Snippet } from 'svelte';

	interface Props {
		fadeBg?: string;
		children: Snippet;
	}

	let { fadeBg = 'var(--k-fade)', children }: Props = $props();

	let viewportEl = $state<HTMLDivElement | null>(null);
	let canLeft = $state<boolean>(false);
	let canRight = $state<boolean>(false);

	function updateState(): void {
		if (!viewportEl) return;
		const max = viewportEl.scrollWidth - viewportEl.clientWidth;
		canLeft = viewportEl.scrollLeft > 4;
		canRight = max > 4 && viewportEl.scrollLeft < max - 4;
	}

	function scrollByDelta(delta: number): void {
		viewportEl?.scrollBy({ left: delta, behavior: 'smooth' });
	}

	$effect(() => {
		if (!viewportEl) return;
		updateState();

		const el = viewportEl;
		const ro = typeof ResizeObserver !== 'undefined' ? new ResizeObserver(updateState) : null;
		ro?.observe(el);
		if (el.firstElementChild) ro?.observe(el.firstElementChild);

		return () => {
			ro?.disconnect();
		};
	});
</script>

<div
	class="hscroll-wrap"
	class:can-left={canLeft}
	class:can-right={canRight}
	style="--fade-bg: {fadeBg};"
>
	<div class="hscroll-fade hscroll-fade-left"></div>
	<div class="hscroll-fade hscroll-fade-right"></div>
	<button
		type="button"
		onclick={() => scrollByDelta(-220)}
		class="hscroll-btn hscroll-btn-left cursor-pointer"
		aria-label="Scroll left"
	>
		<svg
			width="12"
			height="12"
			viewBox="0 0 24 24"
			fill="none"
			stroke="currentColor"
			stroke-width="2.4"
			stroke-linecap="round"
			stroke-linejoin="round"
		>
			<path d="m15 18-6-6 6-6" />
		</svg>
	</button>
	<button
		type="button"
		onclick={() => scrollByDelta(220)}
		class="hscroll-btn hscroll-btn-right cursor-pointer"
		aria-label="Scroll right"
	>
		<svg
			width="12"
			height="12"
			viewBox="0 0 24 24"
			fill="none"
			stroke="currentColor"
			stroke-width="2.4"
			stroke-linecap="round"
			stroke-linejoin="round"
		>
			<path d="m9 18 6-6-6-6" />
		</svg>
	</button>
	<div
		bind:this={viewportEl}
		onscroll={updateState}
		class="hscroll-viewport overflow-x-auto no-scrollbar"
	>
		{@render children()}
	</div>
</div>
