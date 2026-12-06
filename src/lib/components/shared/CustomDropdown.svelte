<script module lang="ts">
	export interface DropdownOption<V extends string = string> {
		value: V;
		label: string;
		hint?: string;
		dot?: string;
		disabled?: boolean;
	}
</script>

<script lang="ts" generics="T extends string">
	import { Check, ChevronDown } from 'lucide-svelte';

	interface Props {
		options: readonly DropdownOption<T>[];
		value: T;
		placeholder?: string;
		ariaLabel?: string;
		disabled?: boolean;
		align?: 'left' | 'right';
		variant?: 'field' | 'inline';
		onchange?: (value: T) => void;
		class?: string;
	}

	let {
		options,
		value = $bindable(),
		placeholder = 'Select option',
		ariaLabel = 'Select option',
		disabled = false,
		align = 'left',
		variant = 'field',
		onchange,
		class: className = ''
	}: Props = $props();

	let open = $state<boolean>(false);
	let openUp = $state<boolean>(false);
	let highlightedIndex = $state<number>(-1);
	let triggerEl = $state<HTMLButtonElement | null>(null);
	let menuEl = $state<HTMLDivElement | null>(null);
	let menuTop = $state<number>(0);
	let menuBottom = $state<number>(0);
	let menuLeft = $state<number>(0);
	let menuMinWidth = $state<number>(168);
	let menuMaxWidth = $state<number>(280);
	const listboxId = `k-dd-listbox-${Math.random().toString(36).slice(2, 9)}`;

	const selectedOption = $derived(options.find((opt) => opt.value === value) ?? null);

	function portal(node: HTMLElement): { destroy: () => void } {
		if (typeof document !== 'undefined') {
			document.body.appendChild(node);
		}
		return {
			destroy() {
				node.remove();
			}
		};
	}

	function updatePosition(): void {
		if (!triggerEl || typeof window === 'undefined') return;
		const rect = triggerEl.getBoundingClientRect();
		const viewportW = window.innerWidth;
		const viewportH = window.innerHeight;
		const estHeight = Math.min(260, options.length * 32 + 10);
		const minW = Math.max(rect.width, 168);
		menuMinWidth = minW;
		menuMaxWidth = Math.max(minW, 280);

		const flipUp = rect.bottom + estHeight + 16 > viewportH && rect.top > estHeight + 16;
		openUp = flipUp;
		if (flipUp) {
			menuBottom = Math.max(8, viewportH - rect.top + 6);
		} else {
			menuTop = rect.bottom + 6;
		}

		let left = align === 'right' ? rect.right - minW : rect.left;
		left = Math.max(8, Math.min(left, viewportW - minW - 12));
		menuLeft = left;
	}

	function openMenu(): void {
		if (disabled) return;
		open = true;
		const currentIdx = options.findIndex((o) => o.value === value && !o.disabled);
		highlightedIndex = currentIdx >= 0 ? currentIdx : options.findIndex((o) => !o.disabled);
		updatePosition();
	}

	function closeMenu(restoreFocus = false): void {
		if (!open) return;
		open = false;
		openUp = false;
		if (restoreFocus) {
			triggerEl?.focus();
		}
	}

	function toggleMenu(): void {
		if (open) {
			closeMenu(false);
		} else {
			openMenu();
		}
	}

	function selectOption(opt: DropdownOption<T>): void {
		if (opt.disabled) return;
		value = opt.value;
		onchange?.(opt.value);
		closeMenu(true);
	}

	function moveHighlight(dir: 1 | -1): void {
		const total = options.length;
		if (total === 0) return;
		const start = highlightedIndex < 0 ? (dir === 1 ? -1 : 0) : highlightedIndex;
		for (let step = 1; step <= total; step += 1) {
			const idx = (start + dir * step + total) % total;
			const candidate = options[idx];
			if (candidate && !candidate.disabled) {
				highlightedIndex = idx;
				break;
			}
		}
	}

	function handleTriggerKeydown(event: KeyboardEvent): void {
		if (disabled) return;
		if (event.key === 'ArrowDown' || event.key === 'ArrowUp' || event.key === 'Enter' || event.key === ' ') {
			event.preventDefault();
			if (!open) {
				openMenu();
			} else if (event.key === 'ArrowDown') {
				moveHighlight(1);
			} else if (event.key === 'ArrowUp') {
				moveHighlight(-1);
			} else if (event.key === 'Enter' || event.key === ' ') {
				const opt = highlightedIndex >= 0 ? options[highlightedIndex] : undefined;
				if (opt) selectOption(opt);
			}
		} else if (event.key === 'Escape' && open) {
			event.preventDefault();
			event.stopPropagation();
			closeMenu(true);
		}
	}

	$effect(() => {
		if (!open || typeof window === 'undefined') return;
		updatePosition();

		const onPointerDown = (event: MouseEvent): void => {
			const target = event.target as Node | null;
			if (!target) return;
			if (triggerEl?.contains(target) || menuEl?.contains(target)) return;
			closeMenu(false);
		};

		const onKeyDown = (event: KeyboardEvent): void => {
			if (event.key === 'Escape') {
				event.preventDefault();
				event.stopPropagation();
				closeMenu(true);
			} else if (event.key === 'ArrowDown') {
				event.preventDefault();
				moveHighlight(1);
			} else if (event.key === 'ArrowUp') {
				event.preventDefault();
				moveHighlight(-1);
			} else if (event.key === 'Enter') {
				event.preventDefault();
				const opt = highlightedIndex >= 0 ? options[highlightedIndex] : undefined;
				if (opt) selectOption(opt);
			} else if (event.key === 'Tab') {
				closeMenu(false);
			}
		};

		const onReposition = (event: Event): void => {
			if (event.type === 'scroll' && menuEl && event.target instanceof Node && menuEl.contains(event.target)) {
				return;
			}
			updatePosition();
		};

		window.addEventListener('mousedown', onPointerDown, true);
		window.addEventListener('keydown', onKeyDown, true);
		window.addEventListener('resize', onReposition);
		window.addEventListener('scroll', onReposition, true);

		return () => {
			window.removeEventListener('mousedown', onPointerDown, true);
			window.removeEventListener('keydown', onKeyDown, true);
			window.removeEventListener('resize', onReposition);
			window.removeEventListener('scroll', onReposition, true);
		};
	});
</script>

<button
	bind:this={triggerEl}
	type="button"
	role="combobox"
	aria-haspopup="listbox"
	aria-controls={listboxId}
	aria-expanded={open}
	aria-label={ariaLabel}
	{disabled}
	class="k-dd-trigger {variant === 'inline' ? 'is-inline' : 'is-field'} tabular-nums {className}"
	class:is-open={open}
	class:opacity-50={disabled}
	class:cursor-not-allowed={disabled}
	onclick={toggleMenu}
	onkeydown={handleTriggerKeydown}
>
	<span class="inline-flex min-w-0 items-center gap-2">
		{#if selectedOption?.dot}
			<span class="h-1.5 w-1.5 shrink-0 rounded-full {selectedOption.dot}" aria-hidden="true"></span>
		{/if}
		<span class="k-dd-label truncate">
			{selectedOption ? selectedOption.label : placeholder}
		</span>
	</span>
	<ChevronDown size={12} class="k-dd-chev" />
</button>

{#if open}
	<div
		use:portal
		bind:this={menuEl}
		id={listboxId}
		role="listbox"
		aria-label={ariaLabel}
		class="k-dd-menu k-vscroll"
		class:is-up={openUp}
		style="{openUp
			? `top: auto; bottom: ${menuBottom}px;`
			: `top: ${menuTop}px; bottom: auto;`} left: {menuLeft}px; min-width: {menuMinWidth}px; max-width: {menuMaxWidth}px;"
	>
		{#if options.length === 0}
			<div class="px-3 py-2 text-[12px] text-[var(--k-text-muted)] select-none">
				No options available
			</div>
		{:else}
			{#each options as opt, index (opt.value)}
				{@const isSelected = opt.value === value}
				<button
					type="button"
					role="option"
					aria-selected={isSelected}
					data-highlighted={highlightedIndex === index}
					disabled={opt.disabled}
					class="k-dd-opt"
					class:is-selected={isSelected}
					class:opacity-45={opt.disabled}
					class:cursor-not-allowed={opt.disabled}
					onmouseenter={() => {
						if (!opt.disabled) highlightedIndex = index;
					}}
					onclick={() => selectOption(opt)}
				>
					<span class="flex min-w-0 flex-col">
						<span class="inline-flex min-w-0 items-center gap-2 truncate">
							{#if opt.dot}
								<span class="h-1.5 w-1.5 shrink-0 rounded-full {opt.dot}" aria-hidden="true"></span>
							{/if}
							<span class="truncate">{opt.label}</span>
						</span>
						{#if opt.hint}
							<span class="truncate text-[11px] font-normal text-[var(--k-text-muted)]">{opt.hint}</span>
						{/if}
					</span>
					{#if isSelected}
						<Check size={13} strokeWidth={2.4} class="shrink-0 text-[var(--k-text-primary)]" />
					{:else}
						<span class="w-[13px] shrink-0" aria-hidden="true"></span>
					{/if}
				</button>
			{/each}
		{/if}
	</div>
{/if}
