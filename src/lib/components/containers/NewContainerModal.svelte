<script lang="ts">
	import { AlertTriangle, ChevronDown, ChevronRight, Plus, Trash2, X } from 'lucide-svelte';
	import type { CreateContainerSpec } from '$lib/ipc/client';
	import type { EnvEntry, MountEntry, MountKind, PortBinding } from '$lib/ipc/contracts';
	import EnvVarsEditor, { type EnvVarRow } from '$lib/components/containers/EnvVarsEditor.svelte';
	import CustomDropdown, { type DropdownOption } from '$lib/components/shared/CustomDropdown.svelte';
	import { isNtfsBindMount, isSensitiveEnvVar } from '$lib/stores/containers.svelte';
	import { navStore, OVERLAY_PRIORITY } from '$lib/stores/navigation.svelte';

	interface MountRow {
		id: number;
		mountType: MountKind;
		source: string;
		destination: string;
		readOnly: boolean;
	}

	interface Props {
		open: boolean;
		initialImage?: string;
		initialName?: string;
		submitting?: boolean;
		onClose: () => void;
		onSubmit: (spec: CreateContainerSpec) => Promise<boolean> | void;
	}

	let {
		open,
		initialImage = '',
		initialName = '',
		submitting = false,
		onClose,
		onSubmit
	}: Props = $props();

	const PRESETS = [
		{
			label: 'Postgres 17',
			name: 'local-pg17',
			image: 'postgres:17-alpine',
			hostPort: '5433',
			containerPort: '5432',
			env: 'POSTGRES_PASSWORD=devpass\nPOSTGRES_DB=app_dev'
		},
		{
			label: 'Valkey / Redis',
			name: 'local-valkey',
			image: 'valkey:8-alpine',
			hostPort: '6380',
			containerPort: '6379',
			env: 'REDIS_APPENDONLY=yes'
		},
		{
			label: 'MySQL 8',
			name: 'local-mysql8',
			image: 'mysql:8.4',
			hostPort: '3306',
			containerPort: '3306',
			env: 'MYSQL_ROOT_PASSWORD=devpass\nMYSQL_DATABASE=app_dev'
		},
		{
			label: 'Turso libSQL',
			name: 'local-turso',
			image: 'libsql-server:latest',
			hostPort: '8081',
			containerPort: '8080',
			env: 'SQLD_NODE=primary'
		}
	] as const;

	const RESTART_OPTIONS: readonly DropdownOption<string>[] = [
		{ value: 'no', label: 'no', hint: 'Do not restart automatically' },
		{ value: 'unless-stopped', label: 'unless-stopped', hint: 'Restart unless stopped manually' },
		{ value: 'always', label: 'always', hint: 'Always restart container' },
		{ value: 'on-failure', label: 'on-failure', hint: 'Restart on non-zero exit' }
	];

	const NETWORK_OPTIONS: readonly DropdownOption<string>[] = [
		{ value: 'bridge', label: 'bridge', hint: 'Default Docker bridge' },
		{ value: 'host', label: 'host', hint: 'Share host networking' },
		{ value: 'none', label: 'none', hint: 'Disable networking' }
	];

	const MOUNT_TYPE_OPTIONS: readonly DropdownOption<MountKind>[] = [
		{ value: 'volume', label: 'Volume', hint: 'Fast WSL2 ext4 Named Volume' },
		{ value: 'bind', label: 'Bind', hint: 'Host or WSL2 path' },
		{ value: 'tmpfs', label: 'Tmpfs', hint: 'In-memory ephemeral mount' }
	];

	let name = $state<string>('local-postgres');
	let image = $state<string>('postgres:17-alpine');
	let hostPort = $state<string>('5433');
	let containerPort = $state<string>('5432');
	let envRows = $state<EnvVarRow[]>([]);
	let restartPolicy = $state<string>('unless-stopped');
	let network = $state<string>('bridge');
	let commandText = $state<string>('');
	let mountRows = $state<MountRow[]>([]);
	let showAdvanced = $state<boolean>(false);
	let validationError = $state<string | null>(null);
	let nameInputEl = $state<HTMLInputElement | null>(null);
	let seq = 1;

	function inferDefaultPorts(img: string): { host: string; container: string } {
		if (/redis|valkey/i.test(img)) return { host: '6379', container: '6379' };
		if (/mysql|mariadb/i.test(img)) return { host: '3306', container: '3306' };
		if (/node/i.test(img)) return { host: '3001', container: '3000' };
		if (/libsql|turso/i.test(img)) return { host: '8081', container: '8080' };
		return { host: '5433', container: '5432' };
	}

	function parsePresetEnv(raw: string): EnvVarRow[] {
		if (!raw.trim()) return [];
		return raw.split('\n').map((line) => {
			const eqIdx = line.indexOf('=');
			const key = (eqIdx === -1 ? line : line.slice(0, eqIdx)).trim();
			const value = eqIdx === -1 ? '' : line.slice(eqIdx + 1);
			return { id: seq++, key, value, lockedKey: true };
		});
	}

	function applyPreset(preset: (typeof PRESETS)[number]): void {
		name = preset.name;
		image = preset.image;
		hostPort = preset.hostPort;
		containerPort = preset.containerPort;
		envRows = parsePresetEnv(preset.env);
		validationError = null;
	}

	$effect(() => {
		if (!open) return;
		const defImg = initialImage || 'postgres:17-alpine';
		const defName =
			initialName ||
			(initialImage ? `${initialImage.split(':')[0]?.split('/').pop() ?? 'app'}-dev` : 'local-postgres');
		const ports = inferDefaultPorts(defImg);
		name = defName;
		image = defImg;
		hostPort = ports.host;
		containerPort = ports.container;
		envRows = initialImage
			? []
			: parsePresetEnv('POSTGRES_PASSWORD=devpass\nPOSTGRES_DB=app_dev');
		restartPolicy = 'unless-stopped';
		network = 'bridge';
		commandText = '';
		mountRows = [];
		showAdvanced = false;
		validationError = null;
		queueMicrotask(() => {
			nameInputEl?.focus();
		});
		return navStore.registerOverlay(
			'new-container-modal',
			OVERLAY_PRIORITY.FORM_MODAL,
			() => {
				if (!submitting) onClose();
			}
		);
	});

	function addMountRow(): void {
		mountRows = [
			...mountRows,
			{ id: seq++, mountType: 'volume', source: '', destination: '', readOnly: false }
		];
	}

	function removeMountRow(id: number): void {
		mountRows = mountRows.filter((r) => r.id !== id);
	}

	function addEnvRow(): void {
		envRows = [...envRows, { id: seq++, key: '', value: '', lockedKey: false }];
	}

	function removeEnvRow(id: number): void {
		envRows = envRows.filter((r) => r.id !== id);
	}

	async function handleSubmit(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		const trimmedImage = image.trim();
		const trimmedName = name.trim().replace(/\s+/g, '-');
		if (!trimmedImage) {
			validationError = 'Image reference is required (e.g. postgres:16-alpine or nginx:latest).';
			return;
		}
		if (trimmedName && !/^[a-zA-Z0-9][a-zA-Z0-9_.-]*$/.test(trimmedName)) {
			validationError = 'Container name may only contain letters, numbers, _, ., or -.';
			return;
		}

		const ports: PortBinding[] = [];
		const hStr = String(hostPort ?? '').trim();
		const cStr = String(containerPort ?? '').trim();
		if (hStr || cStr) {
			const cPort = Number.parseInt(cStr || hStr, 10);
			if (!Number.isInteger(cPort) || cPort < 1 || cPort > 65535) {
				validationError = `Invalid container port '${cStr}'.`;
				return;
			}
			let hPort: number | null = null;
			if (hStr) {
				const parsed = Number.parseInt(hStr, 10);
				if (!Number.isInteger(parsed) || parsed < 1 || parsed > 65535) {
					validationError = `Invalid host port '${hStr}'.`;
					return;
				}
				hPort = parsed;
			}
			ports.push({
				hostIp: '0.0.0.0',
				hostPort: hPort,
				containerPort: cPort,
				protocol: 'tcp'
			});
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

		const mounts: MountEntry[] = [];
		for (const row of mountRows) {
			const src = row.source.trim();
			const dst = row.destination.trim();
			if (!src && !dst) continue;
			if (!dst) {
				validationError = 'Every mount requires a container destination path (e.g. /data).';
				return;
			}
			const isNtfs = isNtfsBindMount({
				mountType: row.mountType,
				source: src,
				isWindowsNtfsPath: false
			});
			mounts.push({
				mountType: row.mountType,
				source: src,
				destination: dst,
				readOnly: row.readOnly,
				isWindowsNtfsPath: isNtfs
			});
		}

		const cmdTokens = commandText
			.trim()
			.split(/\s+/)
			.filter((t) => t.length > 0);

		validationError = null;
		await onSubmit({
			name: trimmedName || null,
			image: trimmedImage,
			cmd: cmdTokens.length > 0 ? cmdTokens : null,
			entrypoint: null,
			workingDir: null,
			env,
			ports,
			mounts,
			restartPolicy,
			labels: {},
			networks: network ? [network] : []
		});
	}

	function handleBackdropClick(event: MouseEvent): void {
		if (event.target === event.currentTarget && !submitting) {
			onClose();
		}
	}
</script>

{#if open}
	<!-- svelte-ignore a11y_click_events_have_key_events -->
	<!-- svelte-ignore a11y_no_static_element_interactions -->
	<div class="k-modal-backdrop px-4" onclick={handleBackdropClick}>
		<div
			role="dialog"
			aria-modal="true"
			aria-labelledby="new-container-modal-title"
			class="k-modal flex max-h-[86vh] w-full max-w-[540px] flex-col overflow-hidden"
		>
			<form class="flex min-h-0 flex-1 flex-col" onsubmit={handleSubmit}>
			<div class="flex items-start justify-between gap-3 border-b border-[var(--k-border)] px-5 py-4">
				<div>
					<h2
						id="new-container-modal-title"
						class="text-[15.5px] font-bold tracking-tight text-[var(--k-text)]"
					>
						New Container
					</h2>
					<p class="mt-0.5 text-[12.5px] leading-relaxed text-[var(--k-muted)]">
						Create and start a local container (or pick a quick DB/cache preset).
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
				<div class="space-y-1.5">
					<div class="text-[11px] font-semibold tracking-wider text-[var(--k-muted)] uppercase">
						Quick Presets
					</div>
					<div class="flex flex-wrap gap-1.5">
						{#each PRESETS as preset (preset.label)}
							<button
								type="button"
								class="k-btn btn-calm px-2.5 py-1 text-[11.5px]"
								disabled={submitting}
								onclick={() => applyPreset(preset)}
							>
								{preset.label}
							</button>
						{/each}
					</div>
				</div>

				<div class="grid grid-cols-2 gap-3">
					<div class="space-y-1">
						<label class="block text-[11.5px] text-[var(--k-muted)]" for="nc-name">
							Container Name
						</label>
						<input
							bind:this={nameInputEl}
							id="nc-name"
							type="text"
							placeholder="Optional (auto-generated)"
							bind:value={name}
							disabled={submitting}
							class="w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[var(--k-text)] outline-none focus:border-[var(--k-text)]"
						/>
					</div>
					<div class="space-y-1">
						<label class="block text-[11.5px] text-[var(--k-muted)]" for="nc-image">
							Image
						</label>
						<input
							id="nc-image"
							type="text"
							required
							placeholder="e.g. postgres:16-alpine"
							bind:value={image}
							disabled={submitting}
							class="font-keel-code w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[12px] text-[var(--k-text)] outline-none focus:border-[var(--k-text)]"
						/>
					</div>
				</div>

				<div class="grid grid-cols-2 gap-3">
					<div class="space-y-1">
						<label class="block text-[11.5px] text-[var(--k-muted)]" for="nc-hport">
							Host Port
						</label>
						<input
							id="nc-hport"
							type="number"
							min="1"
							max="65535"
							bind:value={hostPort}
							disabled={submitting}
							class="w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[var(--k-text)] tabular-nums outline-none focus:border-[var(--k-text)]"
						/>
					</div>
					<div class="space-y-1">
						<label class="block text-[11.5px] text-[var(--k-muted)]" for="nc-cport">
							Container Port
						</label>
						<input
							id="nc-cport"
							type="number"
							min="1"
							max="65535"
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
						<span class="block text-[11.5px] text-[var(--k-muted)]">Network</span>
						<CustomDropdown
							options={NETWORK_OPTIONS}
							bind:value={network}
							ariaLabel="Network"
							disabled={submitting}
							class="w-full"
						/>
					</div>
				</div>

				<!-- Collapsible Advanced Options (Command & Mounts) -->
				{#if showAdvanced}
					<div class="space-y-3 border-t border-[var(--k-border)] pt-3">
							<div class="space-y-1">
								<label class="block text-[11.5px] text-[var(--k-muted)]" for="nc-cmd">
									Command Override
								</label>
								<input
									id="nc-cmd"
									type="text"
									placeholder="Leave blank to use image CMD"
									bind:value={commandText}
									disabled={submitting}
									class="font-keel-code w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[12px] text-[var(--k-text)] outline-none focus:border-[var(--k-text)]"
								/>
							</div>

							<div class="space-y-2">
								<div class="flex items-center justify-between">
									<span class="text-[11.5px] text-[var(--k-muted)]">Mounts</span>
									<button
										type="button"
										class="btn-calm h-[24px] px-2 py-0 text-[11px]"
										disabled={submitting}
										onclick={addMountRow}
									>
										<Plus size={11} />
										<span>Add Mount</span>
									</button>
								</div>
								{#if mountRows.length > 0}
									<div class="space-y-2">
										{#each mountRows as row (row.id)}
											{@const isNtfs = isNtfsBindMount({
												mountType: row.mountType,
												source: row.source,
												isWindowsNtfsPath: false
											})}
											<div class="space-y-1">
												<div class="flex items-center gap-1.5">
													<CustomDropdown
														options={MOUNT_TYPE_OPTIONS}
														bind:value={row.mountType}
														ariaLabel="Mount type"
														disabled={submitting}
														class="w-[96px]"
													/>
													<input
														type="text"
														placeholder={row.mountType === 'volume' ? 'Volume name' : '/path/on/host'}
														bind:value={row.source}
														disabled={submitting}
														aria-label="Mount source"
														class="font-keel-code h-[30px] min-w-0 flex-1 rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 text-[12px] text-[var(--k-text)] outline-none focus:border-[var(--k-text)]"
													/>
													<input
														type="text"
														placeholder="/container/path"
														bind:value={row.destination}
														disabled={submitting}
														aria-label="Mount destination"
														class="font-keel-code h-[30px] min-w-0 flex-1 rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 text-[12px] text-[var(--k-text)] outline-none focus:border-[var(--k-text)]"
													/>
													<button
														type="button"
														class="btn-danger h-[30px] px-2 py-0"
														aria-label="Remove mount"
														disabled={submitting}
														onclick={() => removeMountRow(row.id)}
													>
														<Trash2 size={12} />
													</button>
												</div>
												{#if isNtfs}
													<div
														class="inline-flex items-center gap-1 rounded bg-[var(--k-paused-bg)] px-2 py-0.5 text-[11px] text-[var(--k-paused)]"
													>
														<AlertTriangle size={11} />
														<span>NTFS mount detected - slower I/O than a WSL2 ext4 path or Named Volume.</span>
													</div>
												{/if}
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
						{submitting ? 'Creating…' : 'Create & Start'}
					</button>
				</div>
			</div>
			</form>
		</div>
	</div>
{/if}
