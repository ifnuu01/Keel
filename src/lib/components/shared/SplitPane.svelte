<script lang="ts">
	import { onDestroy, type Snippet } from 'svelte';
	import { ChevronDown, ChevronLeft, ChevronRight, ChevronUp } from 'lucide-svelte';

	interface Props {
		direction?: 'horizontal' | 'vertical';
		secondarySide?: 'start' | 'end';
		secondarySize?: number;
		minSize?: number;
		maxSize?: number;
		collapsed?: boolean;
		collapsible?: boolean;
		showCollapsedRail?: boolean;
		maximized?: boolean;
		onToggleCollapse?: () => void;
		collapseLabel?: string;
		expandLabel?: string;
		storageKey?: string;
		primary: Snippet;
		secondary: Snippet;
		class?: string;
		primaryClass?: string;
		secondaryClass?: string;
	}

	let {
		direction = 'horizontal',
		secondarySide = 'end',
		secondarySize = $bindable(320),
		minSize = 200,
		maxSize = 520,
		collapsed = $bindable(false),
		collapsible = false,
		showCollapsedRail = true,
		maximized = false,
		onToggleCollapse,
		collapseLabel = 'Hide panel',
		expandLabel = 'Show panel',
		storageKey,
		primary,
		secondary,
		class: className = '',
		primaryClass = '',
		secondaryClass = ''
	}: Props = $props();

	let dragging = $state<boolean>(false);
	let containerEl = $state<HTMLDivElement | null>(null);
	let activeDragCleanup: (() => void) | null = null;

	onDestroy(() => {
		activeDragCleanup?.();
	});

	function clamp(val: number): number {
		let limitMax = maxSize;
		if (containerEl) {
			const rect = containerEl.getBoundingClientRect();
			const axisTotal = direction === 'horizontal' ? rect.width : rect.height;
			if (axisTotal > 0) {
				const maxRatio = direction === 'vertical' ? 0.8 : 0.55;
				limitMax = Math.min(maxSize, Math.max(minSize, Math.floor(axisTotal * maxRatio)));
			}
		}
		return Math.max(minSize, Math.min(limitMax, val));
	}

	$effect(() => {
		if (!storageKey || typeof window === 'undefined') return;
		try {
			const raw = window.localStorage.getItem(storageKey);
			if (raw !== null) {
				const parsed = Number(raw);
				if (Number.isFinite(parsed) && parsed > 0) {
					secondarySize = clamp(parsed);
				}
			}
		} catch {
			// Ignore storage errors
		}
	});

	function persistSize(size: number): void {
		if (!storageKey || typeof window === 'undefined') return;
		try {
			window.localStorage.setItem(storageKey, String(Math.round(size)));
		} catch {
			// Ignore storage errors
		}
	}

	function handleToggleCollapse(): void {
		if (onToggleCollapse) {
			onToggleCollapse();
		} else {
			collapsed = !collapsed;
		}
	}

	function handlePointerDown(event: PointerEvent): void {
		if (collapsed || maximized || !containerEl) return;
		event.preventDefault();
		activeDragCleanup?.();
		const target = event.currentTarget as HTMLElement;
		target.setPointerCapture(event.pointerId);
		dragging = true;

		const startCoord = direction === 'horizontal' ? event.clientX : event.clientY;
		const startSize = secondarySize;
		const bodyClass = direction === 'horizontal' ? 'is-resizing' : 'is-resizing-v';
		document.body.classList.add(bodyClass);

		const onMove = (moveEvent: PointerEvent): void => {
			const currentCoord = direction === 'horizontal' ? moveEvent.clientX : moveEvent.clientY;
			const delta = currentCoord - startCoord;
			const signedDelta = secondarySide === 'end' ? -delta : delta;
			secondarySize = clamp(startSize + signedDelta);
		};

		const cleanup = (): void => {
			dragging = false;
			document.body.classList.remove(bodyClass);
			window.removeEventListener('pointermove', onMove);
			window.removeEventListener('pointerup', onUp);
			window.removeEventListener('pointercancel', onUp);
			if (activeDragCleanup === cleanup) {
				activeDragCleanup = null;
			}
		};

		const onUp = (): void => {
			cleanup();
			persistSize(secondarySize);
		};

		activeDragCleanup = cleanup;
		window.addEventListener('pointermove', onMove);
		window.addEventListener('pointerup', onUp);
		window.addEventListener('pointercancel', onUp);
	}

	function handleSplitterKeydown(event: KeyboardEvent): void {
		if (collapsed || maximized) return;
		const step = event.shiftKey ? 32 : 12;
		if (direction === 'horizontal') {
			if (event.key === 'ArrowLeft') {
				event.preventDefault();
				secondarySize = clamp(secondarySize + (secondarySide === 'end' ? step : -step));
				persistSize(secondarySize);
			} else if (event.key === 'ArrowRight') {
				event.preventDefault();
				secondarySize = clamp(secondarySize + (secondarySide === 'end' ? -step : step));
				persistSize(secondarySize);
			}
		} else {
			if (event.key === 'ArrowUp') {
				event.preventDefault();
				secondarySize = clamp(secondarySize + (secondarySide === 'end' ? step : -step));
				persistSize(secondarySize);
			} else if (event.key === 'ArrowDown') {
				event.preventDefault();
				secondarySize = clamp(secondarySize + (secondarySide === 'end' ? -step : step));
				persistSize(secondarySize);
			}
		}
	}

	const isHorizontal = $derived(direction === 'horizontal');
	const secondaryStyle = $derived(
		`--k-split-min: ${minSize}px; --k-split-size: ${secondarySize}px;`
	);
	const secondarySizeClass = $derived(
		isHorizontal
			? 'h-full w-[clamp(min(var(--k-split-min),44%),var(--k-split-size),48%)]'
			: 'w-full h-[clamp(min(var(--k-split-min),45%),var(--k-split-size),68%)]'
	);
</script>

{#snippet edgeChevron(isOpen: boolean)}
	{#if isHorizontal}
		{#if (secondarySide === 'end' && isOpen) || (secondarySide === 'start' && !isOpen)}
			<ChevronRight size={11} strokeWidth={2.2} />
		{:else}
			<ChevronLeft size={11} strokeWidth={2.2} />
		{/if}
	{:else if (secondarySide === 'end' && isOpen) || (secondarySide === 'start' && !isOpen)}
		<ChevronDown size={11} strokeWidth={2.2} />
	{:else}
		<ChevronUp size={11} strokeWidth={2.2} />
	{/if}
{/snippet}

{#snippet collapsedEdgeRail()}
	<!-- svelte-ignore a11y_click_events_have_key_events -->
	<!-- svelte-ignore a11y_no_static_element_interactions -->
	<div
		data-testid="collapsed-edge-rail"
		data-direction={direction}
		data-side={secondarySide}
		class="k-pane-collapsed-rail"
		title={expandLabel}
		onclick={handleToggleCollapse}
	>
		<span class="k-pane-rail-pill" aria-hidden="true"></span>
		<button
			type="button"
			class="k-pane-edge-btn"
			aria-label={expandLabel}
			title={expandLabel}
			onclick={(e) => {
				e.stopPropagation();
				handleToggleCollapse();
			}}
		>
			{@render edgeChevron(false)}
		</button>
	</div>
{/snippet}

{#snippet paneSplitter()}
	<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
	<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
	<div
		role="separator"
		tabindex="0"
		aria-orientation={isHorizontal ? 'vertical' : 'horizontal'}
		aria-label="Resize panel"
		data-dragging={dragging}
		class={isHorizontal ? 'k-splitter' : 'k-h-splitter'}
		class:active={dragging}
		onpointerdown={handlePointerDown}
		onkeydown={handleSplitterKeydown}
	>
		{#if collapsible}
			<button
				type="button"
				class="k-pane-edge-btn"
				aria-label={collapseLabel}
				title={collapseLabel}
				onpointerdown={(e) => e.stopPropagation()}
				onclick={(e) => {
					e.stopPropagation();
					handleToggleCollapse();
				}}
			>
				{@render edgeChevron(true)}
			</button>
		{/if}
	</div>
{/snippet}

<div
	bind:this={containerEl}
	data-direction={direction}
	data-side={secondarySide}
	class="k-split-host flex min-h-0 min-w-0 flex-1 overflow-hidden {isHorizontal
		? 'flex-row'
		: 'flex-col'} {className}"
>
	{#if secondarySide === 'start'}
		{#if !collapsed}
			<div
				class="k-split-secondary flex flex-col overflow-hidden {maximized
					? 'min-h-0 min-w-0 flex-1'
					: `min-h-0 min-w-0 shrink-0 ${secondarySizeClass}`} {secondaryClass}"
				style={maximized ? undefined : secondaryStyle}
			>
				{@render secondary()}
			</div>

			{#if !maximized}
				{@render paneSplitter()}
			{/if}
		{:else if collapsible && showCollapsedRail}
			{@render collapsedEdgeRail()}
		{/if}
	{/if}

	{#if !(maximized && !collapsed)}
		<div class="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden {primaryClass}">
			{@render primary()}
		</div>
	{/if}

	{#if secondarySide === 'end'}
		{#if !collapsed}
			{#if !maximized}
				{@render paneSplitter()}
			{/if}

			<div
				class="k-split-secondary flex flex-col overflow-hidden {maximized
					? 'min-h-0 min-w-0 flex-1'
					: `min-h-0 min-w-0 shrink-0 ${secondarySizeClass}`} {secondaryClass}"
				style={maximized ? undefined : secondaryStyle}
			>
				{@render secondary()}
			</div>
		{:else if collapsible && showCollapsedRail}
			{@render collapsedEdgeRail()}
		{/if}
	{/if}
</div>
