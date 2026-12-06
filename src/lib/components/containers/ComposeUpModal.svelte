<script lang="ts">
	import { ChevronDown, ChevronRight, Plus, Trash2, X } from 'lucide-svelte';
	import type { ComposeUpSpec, CreateContainerSpec } from '$lib/ipc/client';
	import { navStore, OVERLAY_PRIORITY } from '$lib/stores/navigation.svelte';

	interface ServiceDraft {
		id: number;
		name: string;
		image: string;
		portMapping: string;
	}

	interface Props {
		open: boolean;
		submitting?: boolean;
		onClose: () => void;
		onSubmit: (spec: ComposeUpSpec, buildImages: boolean) => Promise<boolean> | void;
	}

	let { open, submitting = false, onClose, onSubmit }: Props = $props();

	let composeFilePath = $state<string>('C:\\Users\\rivol\\Kantor\\worker-api\\docker-compose.yml');
	let project = $state<string>('worker-stack');
	let servicePort = $state<string>('8090');
	let buildImages = $state<boolean>(true);
	let showServices = $state<boolean>(false);
	let services = $state<ServiceDraft[]>([]);
	let validationError = $state<string | null>(null);
	let composePathInputEl = $state<HTMLInputElement | null>(null);
	let seq = 1;

	$effect(() => {
		if (!open) return;
		composeFilePath = 'C:\\Users\\rivol\\Kantor\\worker-api\\docker-compose.yml';
		project = 'worker-stack';
		servicePort = '8090';
		buildImages = true;
		showServices = false;
		services = [];
		validationError = null;
		queueMicrotask(() => {
			composePathInputEl?.focus();
		});
		return navStore.registerOverlay(
			'compose-up-modal',
			OVERLAY_PRIORITY.FORM_MODAL,
			() => {
				if (!submitting) onClose();
			}
		);
	});

	function toggleServices(): void {
		if (!showServices && services.length === 0) {
			const portNum = Number.parseInt(String(servicePort || '8090'), 10) || 8090;
			services = [
				{
					id: seq++,
					name: 'app',
					image: 'node:22-alpine',
					portMapping: `${portNum}:${portNum}`
				}
			];
		}
		showServices = !showServices;
	}

	function addService(): void {
		services = [...services, { id: seq++, name: '', image: '', portMapping: '' }];
	}

	function removeService(id: number): void {
		services = services.filter((s) => s.id !== id);
	}

	async function handleSubmit(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		const trimmedProject = project.trim().toLowerCase().replace(/\s+/g, '-');
		if (!trimmedProject) {
			validationError = 'Compose project name is required (e.g. worker-stack).';
			return;
		}
		if (!/^[a-z0-9][a-z0-9_-]*$/.test(trimmedProject)) {
			validationError = 'Project name must be alphanumeric with hyphens or underscores.';
			return;
		}

		const parsedServices: CreateContainerSpec[] = [];
		if (services.length > 0) {
			for (const svc of services) {
				const svcName = svc.name.trim();
				const svcImage = svc.image.trim();
				if (!svcName && !svcImage) continue;
				if (!svcName || !svcImage) {
					validationError = 'Each Compose service requires both a service name and image.';
					return;
				}
				const ports = [];
				const rawPort = svc.portMapping.trim();
				if (rawPort) {
					const parts = rawPort.split(':');
					if (parts.length !== 2) {
						validationError = `Invalid port mapping '${rawPort}'. Use HOST:CONTAINER (e.g. 8080:80).`;
						return;
					}
					const hPort = Number.parseInt(parts[0]!, 10);
					const cPort = Number.parseInt(parts[1]!, 10);
					if (
						!Number.isInteger(hPort) ||
						!Number.isInteger(cPort) ||
						hPort < 1 ||
						hPort > 65535 ||
						cPort < 1 ||
						cPort > 65535
					) {
						validationError = `Invalid port numbers in '${rawPort}'.`;
						return;
					}
					ports.push({
						hostIp: '0.0.0.0',
						hostPort: hPort,
						containerPort: cPort,
						protocol: 'tcp'
					});
				}
				parsedServices.push({
					name: svcName,
					image: svcImage,
					cmd: null,
					entrypoint: null,
					workingDir: null,
					env: [],
					ports,
					mounts: [],
					restartPolicy: 'unless-stopped',
					labels: {
						'com.docker.compose.project': trimmedProject,
						'com.docker.compose.service': svcName,
						...(composeFilePath.trim()
							? { 'com.docker.compose.project.config_files': composeFilePath.trim() }
							: {}),
						...(buildImages ? { 'keel.compose.build': 'true' } : {})
					},
					networks: [`${trimmedProject}_default`]
				});
			}
		} else {
			const portVal = Number.parseInt(String(servicePort ?? '').trim(), 10) || 8090;
			if (portVal < 1 || portVal > 65535) {
				validationError = `Invalid service port '${servicePort}'.`;
				return;
			}
			parsedServices.push({
				name: 'app',
				image: 'node:22-alpine',
				cmd: null,
				entrypoint: null,
				workingDir: null,
				env: [],
				ports: [
					{
						hostIp: '0.0.0.0',
						hostPort: portVal,
						containerPort: portVal,
						protocol: 'tcp'
					}
				],
				mounts: [],
				restartPolicy: 'unless-stopped',
				labels: {
					'com.docker.compose.project': trimmedProject,
					'com.docker.compose.service': 'app',
					...(composeFilePath.trim()
						? { 'com.docker.compose.project.config_files': composeFilePath.trim() }
						: {}),
					...(buildImages ? { 'keel.compose.build': 'true' } : {})
				},
				networks: [`${trimmedProject}_default`]
			});
		}

		if (parsedServices.length === 0) {
			validationError = 'Define at least one service to launch with Compose Up.';
			return;
		}

		validationError = null;
		const workingDir = composeFilePath.trim()
			? composeFilePath.trim().replace(/[\\/][^\\/]+$/, '') || '.'
			: null;

		await onSubmit(
			{
				project: trimmedProject,
				workingDir,
				services: parsedServices
			},
			buildImages
		);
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
			aria-labelledby="compose-up-modal-title"
			class="k-modal flex max-h-[86vh] w-full max-w-[480px] flex-col overflow-hidden"
		>
			<form class="flex min-h-0 flex-1 flex-col" onsubmit={handleSubmit}>
			<div class="flex items-start justify-between gap-3 border-b border-[var(--k-border)] px-5 py-4">
				<div>
					<h2
						id="compose-up-modal-title"
						class="text-[15.5px] font-bold tracking-tight text-[var(--k-text)]"
					>
						Compose Up
					</h2>
					<p class="mt-0.5 text-[12.5px] leading-relaxed text-[var(--k-muted)]">
						Start services from a local docker-compose.yml project directory.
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
				<div class="space-y-1">
					<label class="block text-[11.5px] text-[var(--k-muted)]" for="cmp-path">
						Compose File Path
					</label>
					<input
						bind:this={composePathInputEl}
						id="cmp-path"
						type="text"
						required
						placeholder="docker-compose.yml"
						bind:value={composeFilePath}
						disabled={submitting}
						class="font-keel-code w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[12px] text-[var(--k-text)] outline-none focus:border-[var(--k-text)]"
					/>
				</div>

				<div class="grid grid-cols-2 gap-3">
					<div class="space-y-1">
						<label class="block text-[11.5px] text-[var(--k-muted)]" for="cmp-project">
							Project Name
						</label>
						<input
							id="cmp-project"
							type="text"
							required
							placeholder="e.g. storefront-dev"
							bind:value={project}
							disabled={submitting}
							class="w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[var(--k-text)] outline-none focus:border-[var(--k-text)]"
						/>
					</div>

					<div class="space-y-1">
						<label class="block text-[11.5px] text-[var(--k-muted)]" for="cmp-port">
							Service Port
						</label>
						<input
							id="cmp-port"
							type="number"
							min="1"
							max="65535"
							bind:value={servicePort}
							disabled={submitting}
							class="w-full rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[var(--k-text)] tabular-nums outline-none focus:border-[var(--k-text)]"
						/>
					</div>
				</div>

				<label class="flex cursor-pointer items-center gap-2 pt-1 text-[12px] text-[var(--k-text)]">
					<input
						id="cmp-build"
						type="checkbox"
						class="k-check"
						bind:checked={buildImages}
						disabled={submitting}
					/>
					<span>Build images before starting (--build)</span>
				</label>

				<!-- Optional Multi-Service Customization -->
				{#if showServices}
					<div class="space-y-2 border-t border-[var(--k-border)] pt-3">
							<div class="flex items-center justify-between">
								<span class="text-[11.5px] text-[var(--k-muted)]">
									Services ({services.length})
								</span>
								<button
									type="button"
									class="btn-calm h-[24px] px-2 py-0 text-[11px]"
									disabled={submitting}
									onclick={addService}
								>
									<Plus size={11} />
									<span>Add Service</span>
								</button>
							</div>

							<div class="space-y-1.5">
								{#each services as svc (svc.id)}
									<div class="flex items-center gap-1.5">
										<input
											type="text"
											placeholder="service"
											bind:value={svc.name}
											disabled={submitting}
											aria-label="Service name"
											class="font-keel-code h-[30px] w-[26%] min-w-0 rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 text-[12px] text-[var(--k-text)] outline-none focus:border-[var(--k-text)]"
										/>
										<input
											type="text"
											placeholder="image:tag"
											bind:value={svc.image}
											disabled={submitting}
											aria-label="Service image"
											class="font-keel-code h-[30px] min-w-0 flex-1 rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 text-[12px] text-[var(--k-text)] outline-none focus:border-[var(--k-text)]"
										/>
										<input
											type="text"
											placeholder="8080:80"
											bind:value={svc.portMapping}
											disabled={submitting}
											aria-label="Service port mapping"
											class="font-keel-code h-[30px] w-[96px] shrink-0 rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2 text-[12px] text-[var(--k-text)] outline-none focus:border-[var(--k-text)]"
										/>
										<button
											type="button"
											class="btn-danger h-[30px] px-2 py-0"
											aria-label="Remove service"
											disabled={submitting || services.length <= 1}
											onclick={() => removeService(svc.id)}
										>
											<Trash2 size={12} />
										</button>
									</div>
								{/each}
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
					onclick={toggleServices}
				>
					{#if showServices}
						<ChevronDown size={13} />
					{:else}
						<ChevronRight size={13} />
					{/if}
					<span>Customize services</span>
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
						{submitting ? 'Starting stack…' : 'Compose Up'}
					</button>
				</div>
			</div>
			</form>
		</div>
	</div>
{/if}
