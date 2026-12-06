<script lang="ts">
	import { ChevronDown, ChevronRight, Plus, Trash2, X } from 'lucide-svelte';
	import type { ContainerEditSpec } from '$lib/ipc/client';
	import type { ContainerDetail, EnvEntry, PortBinding } from '$lib/ipc/contracts';
	import EnvVarsEditor, { type EnvVarRow } from '$lib/components/containers/EnvVarsEditor.svelte';
	import CustomDropdown, { type DropdownOption } from '$lib/components/shared/CustomDropdown.svelte';
	import { isSensitiveEnvVar, type PortRemapHint } from '$lib/stores/containers.svelte';
	import { navStore, OVERLAY_PRIORITY } from '$lib/stores/navigation.svelte';

	interface ExtraPortRow {
		id: number;
		hostPort: string;
		containerPort: string;
		protocol: 'tcp' | 'udp';
	}

	interface Props {
		open: boolean;
		detail: ContainerDetail | null;
		remapHint?: PortRemapHint | null;
		submitting?: boolean;
		onClose: () => void;
		onSubmit: (containerId: string, patch: ContainerEditSpec) => Promise<boolean> | void;
	}

	let {
		open,
		detail,
		remapHint = null,
		submitting = false,
		onClose,
		onSubmit
	}: Props = $props();

	const RESTART_OPTIONS: readonly DropdownOption<string>[] = [
		{ value: 'no', label: 'no', hint: 'Do not automatically restart' },
		{ value: 'unless-stopped', label: 'unless-stopped', hint: 'Restart unless explicitly stopped' },
		{ value: 'always', label: 'always', hint: 'Always restart on exit or daemon start' },
		{ value: 'on-failure', label: 'on-failure', hint: 'Restart only on non-zero exit code' }
	];

	const PROTOCOL_OPTIONS: readonly DropdownOption<'tcp' | 'udp'>[] = [
		{ value: 'tcp', label: 'TCP' },
		{ value: 'udp', label: 'UDP' }
	];

	let hostPort = $state<string>('');
	let containerPort = $state<string>('');
	let primaryProtocol = $state<'tcp' | 'udp'>('tcp');
	let envRows = $state<EnvVarRow[]>([]);
	let name = $state<string>('');
	let image = $state<string>('');
	let restartPolicy = $state<string>('no');
	let commandText = $state<string>('');
	let extraPorts = $state<ExtraPortRow[]>([]);
	let showAdvanced = $state<boolean>(false);
	let validationError = $state<string | null>(null);
	let hostPortInputEl = $state<HTMLInputElement | null>(null);
	let rowSeq = 1;

	$effect(() => {
		if (!open || !detail) return;
		name = detail.summary.name;
		image = detail.summary.image;
		restartPolicy = detail.restartPolicy || 'no';
		commandText = detail.command.join(' ');

		const firstPort = detail.summary.ports[0];
		if (firstPort) {
			let hostVal = firstPort.hostPort !== null ? String(firstPort.hostPort) : '';
			if (remapHint && firstPort.hostPort === remapHint.fromPort) {
				hostVal = String(remapHint.toPort);
			}
			hostPort = hostVal;
			containerPort = String(firstPort.containerPort);
			primaryProtocol = firstPort.protocol.toLowerCase() === 'udp' ? 'udp' : 'tcp';
		} else if (remapHint) {
			hostPort = String(remapHint.toPort);
			containerPort = String(remapHint.fromPort);
			primaryProtocol = 'tcp';
		} else {
			hostPort = '';
			containerPort = '';
			primaryProtocol = 'tcp';
		}

		extraPorts = detail.summary.ports.slice(1).map((p) => {
			let hVal = p.hostPort !== null ? String(p.hostPort) : '';
			if (remapHint && p.hostPort === remapHint.fromPort) {
				hVal = String(remapHint.toPort);
			}
			return {
				id: rowSeq++,
				hostPort: hVal,
				containerPort: String(p.containerPort),
				protocol: p.protocol.toLowerCase() === 'udp' ? 'udp' : 'tcp'
			};
		});

		envRows = detail.env.map((e) => ({
			id: rowSeq++,
			key: e.key,
			value: e.value,
			lockedKey: true
		}));
		showAdvanced = false;
		validationError = null;
		queueMicrotask(() => {
			hostPortInputEl?.focus();
		});
		return navStore.registerOverlay(
			'edit-recreate-modal',
			OVERLAY_PRIORITY.FORM_MODAL,
			() => {
				if (!submitting) onClose();
			}
		);
	});

	function addExtraPort(): void {
		extraPorts = [...extraPorts, { id: rowSeq++, hostPort: '', containerPort: '', protocol: 'tcp' }];
	}

	function removeExtraPort(id: number): void {
		extraPorts = extraPorts.filter((row) => row.id !== id);
	}

	function addEnvRow(): void {
		envRows = [...envRows, { id: rowSeq++, key: '', value: '', lockedKey: false }];
	}

	function removeEnvRow(id: number): void {
		envRows = envRows.filter((row) => row.id !== id);
	}

	function parsePortRow(
		hStr: string,
		cStr: string,
		protocol: 'tcp' | 'udp'
	): PortBinding | null | 'invalid' {
		const trimmedH = String(hStr ?? '').trim();
		const trimmedC = String(cStr ?? '').trim();
		if (!trimmedH && !trimmedC) return null;
		const cPort = Number.parseInt(trimmedC || trimmedH, 10);
		if (!Number.isInteger(cPort) || cPort < 1 || cPort > 65535) {
			validationError = `Invalid container port '${trimmedC}'. Must be 1-65535.`;
			return 'invalid';
		}
		let hPort: number | null = null;
		if (trimmedH) {
			const parsedHost = Number.parseInt(trimmedH, 10);
			if (!Number.isInteger(parsedHost) || parsedHost < 1 || parsedHost > 65535) {
				validationError = `Invalid host port '${trimmedH}'. Must be 1-65535.`;
				return 'invalid';
			}
			hPort = parsedHost;
		}
		return {
			hostIp: '0.0.0.0',
			hostPort: hPort,
			containerPort: cPort,
			protocol
		};
	}

	async function handleSubmit(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		if (!detail) return;

		const trimmedName = name.trim();
		const trimmedImage = image.trim();
		if (!trimmedName) {
			validationError = 'Container name is required.';
			return;
		}
		if (!/^[a-zA-Z0-9][a-zA-Z0-9_.-]*$/.test(trimmedName)) {
			validationError = 'Container name may only contain letters, numbers, _, ., or -.';
			return;
		}
		if (!trimmedImage) {
			validationError = 'Image reference is required.';
			return;
		}

		const ports: PortBinding[] = [];
		const primary = parsePortRow(hostPort, containerPort, primaryProtocol);
		if (primary === 'invalid') return;
		if (primary) ports.push(primary);

		for (const row of extraPorts) {
			const parsed = parsePortRow(row.hostPort, row.containerPort, row.protocol);
			if (parsed === 'invalid') return;
			if (parsed) ports.push(parsed);
		}

		const env: EnvEntry[] = [];
		for (const row of envRows) {
			const key = row.key.trim();
			if (!key && !row.value) continue;
			if (!key || /\s/.test(key)) {
				validationError = `Invalid environment variable key '${key}'.`;
				return;
			}
			env.push({
				key,
				value: row.value,
				isSecret: isSensitiveEnvVar({ key, isSecret: false })
			});
		}

		const cmdTokens = commandText
			.trim()
			.split(/\s+/)
			.filter((t) => t.length > 0);

		validationError = null;
		await onSubmit(detail.summary.id, {
			name: trimmedName,
			image: trimmedImage,
			restartPolicy,
			ports,
			env,
			cmd: cmdTokens.length > 0 ? cmdTokens : null
		});
	}

	function handleBackdropClick(event: MouseEvent): void {
		if (event.target === event.currentTarget && !submitting) {
			onClose();
		}
	}
</script>

{#if open && detail}
	<!-- svelte-ignore a11y_click_events_have_key_events -->
	<!-- svelte-ignore a11y_no_static_element_interactions -->
	<div class="k-modal-backdrop px-4" onclick={handleBackdropClick}>
		<div
			role="dialog"
			aria-modal="true"
			aria-labelledby="edit-recreate-modal-title"
			class="k-modal flex max-h-[86vh] w-full max-w-[540px] flex-col overflow-hidden"
		>
			<form class="flex min-h-0 flex-1 flex-col" onsubmit={handleSubmit}>
			<div class="flex items-start justify-between gap-3 border-b border-[var(--k-border)] px-5 py-4">
				<div>
					<h2
						id="edit-recreate-modal-title"
						class="text-[15.5px] font-bold tracking-tight text-[var(--k-text)]"
					>
						Edit &amp; Recreate "{detail.summary.name}"
					</h2>
					<p class="mt-0.5 text-[12.5px] leading-relaxed text-[var(--k-muted)]">
						Docker ports and environment variables require recreating the container instance. Attached Named Volumes are preserved safely.
					</p>
				</div>
				<button
					type="button"
					class="flex h-7 w-7 shrink-0 items-center justify-center rounded-[7px] text-[var(--k-muted)] hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)]"
					aria-label="Close modal"
					disabled={submitting}
					onclick={onClose}
				>
					<X size={14} />
				</button>
			</div>

			<div class="k-vscroll min-h-0 flex-1 space-y-3.5 overflow-y-auto p-5 text-[12.5px]">
				{#if remapHint}
					<div
						class="rounded-lg border border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] px-3 py-2 text-[12px] text-[var(--k-text-secondary)]"
					>
						Dev Radar conflict remap applied: host port
						<strong class="font-mono">:{remapHint.fromPort}</strong>
						-&gt;
						<strong class="font-mono">:{remapHint.toPort}</strong>.
					</div>
				{/if}

				<div class="grid grid-cols-2 gap-3">
					<div class="space-y-1">
						<label class="block text-[11.5px] text-[var(--k-muted)]" for="er-hport">
							Host Port
						</label>
						<input
							bind:this={hostPortInputEl}
							id="er-hport"
							type="number"
							min="1"
							max="65535"
							placeholder="None"
							bind:value={hostPort}
							disabled={submitting}
							class="w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[var(--k-text)] tabular-nums outline-none focus:border-[var(--k-text)]"
						/>
					</div>
					<div class="space-y-1">
						<label class="block text-[11.5px] text-[var(--k-muted)]" for="er-cport">
							Container Port
						</label>
						<input
							id="er-cport"
							type="number"
							min="1"
							max="65535"
							placeholder="None"
							bind:value={containerPort}
							disabled={submitting}
							class="w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[var(--k-text)] tabular-nums outline-none focus:border-[var(--k-text)]"
						/>
					</div>
				</div>

				<EnvVarsEditor
					bind:rows={envRows}
					disabled={submitting}
					onAdd={addEnvRow}
					onRemove={removeEnvRow}
				/>

				<!-- Collapsible Advanced Recreation Fields -->
				{#if showAdvanced}
					<div class="space-y-3 border-t border-[var(--k-border)] pt-3">
							<div class="grid grid-cols-2 gap-3">
								<div class="space-y-1">
									<label class="block text-[11.5px] text-[var(--k-muted)]" for="er-name">
										Container Name
									</label>
									<input
										id="er-name"
										type="text"
										bind:value={name}
										disabled={submitting}
										class="font-keel-code w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[12px] text-[var(--k-text)] outline-none focus:border-[var(--k-text)]"
									/>
								</div>
								<div class="space-y-1">
									<label class="block text-[11.5px] text-[var(--k-muted)]" for="er-image">
										Image
									</label>
									<input
										id="er-image"
										type="text"
										bind:value={image}
										disabled={submitting}
										class="font-keel-code w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[12px] text-[var(--k-text)] outline-none focus:border-[var(--k-text)]"
									/>
								</div>
							</div>

							<div class="grid grid-cols-2 gap-3">
								<div class="space-y-1">
									<span class="block text-[11.5px] text-[var(--k-muted)]">Restart Policy</span>
									<CustomDropdown
										options={RESTART_OPTIONS}
										bind:value={restartPolicy}
										ariaLabel="Restart policy"
										disabled={submitting}
										class="w-full"
									/>
								</div>
								<div class="space-y-1">
									<label class="block text-[11.5px] text-[var(--k-muted)]" for="er-cmd">
										Command Override
									</label>
									<input
										id="er-cmd"
										type="text"
										placeholder="Leave blank for image default"
										bind:value={commandText}
										disabled={submitting}
										class="font-keel-code w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[12px] text-[var(--k-text)] outline-none focus:border-[var(--k-text)]"
									/>
								</div>
							</div>

							<div class="space-y-2">
								<div class="flex items-center justify-between">
									<span class="text-[11.5px] text-[var(--k-muted)]">Additional Ports</span>
									<button
										type="button"
										class="btn-calm h-[24px] px-2 py-0 text-[11px]"
										disabled={submitting}
										onclick={addExtraPort}
									>
										<Plus size={11} />
										<span>Add Port</span>
									</button>
								</div>
								{#if extraPorts.length > 0}
									<div class="space-y-1.5">
										{#each extraPorts as row (row.id)}
											<div class="flex items-center gap-2">
												<input
													type="number"
													min="1"
													max="65535"
													placeholder="Host port"
													bind:value={row.hostPort}
													disabled={submitting}
													aria-label="Extra host port"
													class="font-keel-code h-[30px] min-w-0 flex-1 rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 text-[12px] text-[var(--k-text)] outline-none focus:border-[var(--k-text)]"
												/>
												<span class="text-[11px] text-[var(--k-muted)]">-&gt;</span>
												<input
													type="number"
													min="1"
													max="65535"
													placeholder="Container port"
													bind:value={row.containerPort}
													disabled={submitting}
													aria-label="Extra container port"
													class="font-keel-code h-[30px] min-w-0 flex-1 rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 text-[12px] text-[var(--k-text)] outline-none focus:border-[var(--k-text)]"
												/>
												<CustomDropdown
													options={PROTOCOL_OPTIONS}
													bind:value={row.protocol}
													ariaLabel="Extra port protocol"
													disabled={submitting}
													class="w-[82px]"
												/>
												<button
													type="button"
													class="btn-danger h-[30px] px-2 py-0"
													aria-label="Remove extra port mapping"
													disabled={submitting}
													onclick={() => removeExtraPort(row.id)}
												>
													<Trash2 size={12} />
												</button>
											</div>
										{/each}
									</div>
								{/if}
							</div>
					</div>
				{/if}

				{#if validationError}
					<div
						class="rounded-lg border border-[var(--k-danger-border)] bg-[var(--k-danger-bg)] px-3 py-2 text-[12px] text-[var(--k-danger)]"
					>
						{validationError}
					</div>
				{/if}
			</div>

			<div
				class="flex items-center justify-between gap-2 border-t border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] px-5 py-3.5"
			>
				<button
					type="button"
					class="inline-flex items-center gap-1 text-[11.5px] font-medium text-[var(--k-muted)] hover:text-[var(--k-text)]"
					onclick={() => {
						showAdvanced = !showAdvanced;
					}}
				>
					{#if showAdvanced}
						<ChevronDown size={13} />
					{:else}
						<ChevronRight size={13} />
					{/if}
					<span>Advanced</span>
				</button>
				<div class="flex items-center gap-2">
					<button
						type="button"
						class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
						disabled={submitting}
						onclick={onClose}
					>
						Cancel
					</button>
					<button
						type="submit"
						class="k-btn btn-primary px-3.5 py-1.5 text-[12.5px]"
						disabled={submitting}
					>
						{submitting ? 'Recreating…' : 'Apply & Recreate'}
					</button>
				</div>
			</div>
			</form>
		</div>
	</div>
{/if}
