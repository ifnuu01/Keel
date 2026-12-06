<script module lang="ts">
	export interface SegmentOption<V extends string = string> {
		value: V;
		label: string;
		disabled?: boolean;
	}
</script>

<script lang="ts" generics="T extends string">
	interface Props {
		options: readonly SegmentOption<T>[];
		value: T;
		ariaLabel?: string;
		onchange?: (value: T) => void;
		class?: string;
	}

	let {
		options,
		value = $bindable(),
		ariaLabel = 'Segmented control',
		onchange,
		class: className = ''
	}: Props = $props();

	let trackEl = $state<HTMLDivElement | null>(null);
	let buttonEls: Array<HTMLButtonElement | null> = [];
	let thumbLeft = $state<number>(0);
	let thumbWidth = $state<number>(0);
	let ready = $state<boolean>(false);
	let animated = $state<boolean>(false);

	function measureThumb(): void {
		if (!trackEl) return;
		const activeIndex = options.findIndex((opt) => opt.value === value);
		const btn = activeIndex >= 0 ? buttonEls[activeIndex] : null;
		if (!btn) {
			ready = false;
			return;
		}
		thumbLeft = btn.offsetLeft;
		thumbWidth = btn.offsetWidth;
		ready = true;
	}

	$effect(() => {
		// Re-measure whenever value, options, or track size changes
		void value;
		void options.length;
		measureThumb();

		let rafId = 0;
		if (!animated && typeof requestAnimationFrame !== 'undefined') {
			rafId = requestAnimationFrame(() => {
				measureThumb();
				animated = true;
			});
		}

		if (!trackEl || typeof ResizeObserver === 'undefined') {
			return () => {
				if (rafId) cancelAnimationFrame(rafId);
			};
		}
		const observer = new ResizeObserver(() => {
			measureThumb();
		});
		observer.observe(trackEl);
		return () => {
			if (rafId) cancelAnimationFrame(rafId);
			observer.disconnect();
		};
	});

	function selectOption(opt: SegmentOption<T>): void {
		if (opt.disabled || opt.value === value) return;
		value = opt.value;
		onchange?.(opt.value);
	}

	function handleKeydown(event: KeyboardEvent, index: number): void {
		if (event.key !== 'ArrowRight' && event.key !== 'ArrowLeft') return;
		event.preventDefault();
		const dir = event.key === 'ArrowRight' ? 1 : -1;
		const total = options.length;
		for (let step = 1; step <= total; step += 1) {
			const nextIndex = (index + dir * step + total) % total;
			const candidate = options[nextIndex];
			if (candidate && !candidate.disabled) {
				selectOption(candidate);
				buttonEls[nextIndex]?.focus();
				break;
			}
		}
	}
</script>

<div
	bind:this={trackEl}
	role="radiogroup"
	aria-label={ariaLabel}
	class="k-seg-track {className}"
>
	{#if ready && thumbWidth > 0}
		<div
			class="k-seg-thumb"
			class:is-animated={animated}
			aria-hidden="true"
			style="left: 0; width: {thumbWidth}px; transform: translateX({thumbLeft}px);"
		></div>
	{/if}

	{#each options as opt, index (opt.value)}
		{@const active = opt.value === value}
		<button
			bind:this={buttonEls[index]}
			type="button"
			role="radio"
			aria-checked={active}
			disabled={opt.disabled}
			tabindex={active ? 0 : -1}
			class="k-seg-item"
			class:is-active={active}
			onclick={() => selectOption(opt)}
			onkeydown={(event) => handleKeydown(event, index)}
		>
			{opt.label}
		</button>
	{/each}
</div>
