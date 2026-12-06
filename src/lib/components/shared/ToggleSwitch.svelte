<script lang="ts">
	interface Props {
		checked: boolean;
		disabled?: boolean;
		ariaLabel?: string;
		id?: string;
		onchange?: (checked: boolean) => void;
		class?: string;
	}

	let {
		checked = $bindable(),
		disabled = false,
		ariaLabel = 'Toggle switch',
		id,
		onchange,
		class: className = ''
	}: Props = $props();

	function toggle(): void {
		if (disabled) return;
		checked = !checked;
		onchange?.(checked);
	}
</script>

<button
	{id}
	type="button"
	role="switch"
	aria-checked={checked}
	aria-label={ariaLabel}
	{disabled}
	class="k-switch {className}"
	class:is-on={checked}
	class:is-checked={checked}
	class:opacity-50={disabled}
	class:cursor-not-allowed={disabled}
	onclick={toggle}
>
	<span class="k-switch-thumb" aria-hidden="true"></span>
</button>
