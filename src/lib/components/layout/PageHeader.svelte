<script lang="ts">
	import type { Snippet } from 'svelte';

	interface Props {
		title: string;
		description: string;
		actions?: Snippet;
	}

	let { title, description, actions }: Props = $props();

	function portal(node: HTMLElement, targetId: string) {
		const attach = (id: string) => {
			const target = document.getElementById(id);
			if (target && node.parentElement !== target) {
				target.appendChild(node);
			}
		};

		attach(targetId);

		return {
			update(nextTargetId: string) {
				attach(nextTargetId);
			},
			destroy() {
				node.remove();
			}
		};
	}
</script>

<div use:portal={'keel-page-header-slot'} class="contents">
	<div class="min-w-0">
		<h1 class="text-[22px] font-bold tracking-[-0.025em] leading-tight text-[var(--k-text-primary)]">
			{title}
		</h1>
		<p class="mt-1 text-[13px] text-[var(--k-text-muted)]">
			{description}
		</p>
	</div>

	{#if actions}
		<div class="flex flex-wrap items-center gap-2.5">
			{@render actions()}
		</div>
	{/if}
</div>
