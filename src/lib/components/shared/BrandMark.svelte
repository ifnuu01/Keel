<script lang="ts">
	interface Props {
		size?: number;
		class?: string;
	}

	let { size = 21, class: className = '' }: Props = $props();
</script>

<!-- Approved 3-facet solid Keel brand mark -->
<svg
	width={size}
	height={size}
	viewBox="0 0 24 24"
	fill="currentColor"
	xmlns="http://www.w3.org/2000/svg"
	class={className}
	aria-hidden="true"
>
	<path d="M12 3.2L17.8 6.4L12 9.6L6.2 6.4L12 3.2Z" />
	<path d="M3 8.6L10.9 13V20.8L5.1 14.5L3 8.6Z" />
	<path d="M21 8.6L13.1 13V20.8L18.9 14.5L21 8.6Z" />
</svg>
