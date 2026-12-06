<script lang="ts">
	import { listen, type UnlistenFn } from '@tauri-apps/api/event';
	import {
		AlertTriangle,
		ArrowLeft,
		ArrowRight,
		Check,
		CheckCircle2,
		Copy,
		Cpu,
		HardDrive,
		Info,
		Layers,
		Loader2,
		RefreshCw,
		RotateCcw,
		ShieldCheck,
		Terminal,
		X
	} from 'lucide-svelte';
	import BrandMark from '$lib/components/shared/BrandMark.svelte';
	import SegmentedControl, { type SegmentOption } from '$lib/components/shared/SegmentedControl.svelte';
	import ToggleSwitch from '$lib/components/shared/ToggleSwitch.svelte';
	import {
		keelClient,
		normalizeKeelError,
		type ProvisionProgressEvent,
		type WslEnableOutcome,
		type WslPrerequisiteReport
	} from '$lib/ipc/client';
	import type { EngineMode, WslRecommendedProfile, WslStatus } from '$lib/ipc/contracts';
	import { engineStore } from '$lib/stores/engine.svelte';
	import { navStore, OVERLAY_PRIORITY } from '$lib/stores/navigation.svelte';

	interface Props {
		open: boolean;
		resumedAfterReboot?: boolean;
		onClose?: () => void;
		onComplete?: (status: WslStatus) => void;
	}

	let { open, resumedAfterReboot = false, onClose, onComplete }: Props = $props();

	type WizardStep = 'system-check' | 'engine-setup' | 'ready';

	const DEFAULT_MEMORY_PRESETS = [2, 4, 6, 8] as const;

	const SWAP_OPTIONS: readonly SegmentOption<string>[] = [
		{ value: '0', label: '0 GB' },
		{ value: '1', label: '1 GB' },
		{ value: '2', label: '2 GB' },
		{ value: '4', label: '4 GB' }
	];

	const ISOLATION_OPTIONS: readonly SegmentOption<EngineMode>[] = [
		{ value: 'keel-isolated', label: 'Isolated (keel-wsl)' },
		{ value: 'auto', label: 'Auto Compatibility' }
	];

	const PROVISION_EVENT_CHANNEL = 'wsl:provision-progress';

	let step = $state<WizardStep>('system-check');
	let checkingPrereqs = $state(false);
	let prereqReport = $state<WslPrerequisiteReport | null>(null);
	let prereqError = $state<string | null>(null);
	let recommendedProfile = $state<WslRecommendedProfile | null>(null);
	let appliedInitialRecommendation = $state(false);

	let enablingWsl = $state(false);
	let enableOutcome = $state<WslEnableOutcome | null>(null);
	let enableMessage = $state<string | null>(null);
	let enableError = $state<string | null>(null);

	let engineMode = $state<EngineMode>('keel-isolated');
	let memoryLimitGb = $state<number>(4);
	let swapGb = $state<number>(2);
	let autoMemoryReclaim = $state<boolean>(true);
	let sparseVhd = $state<boolean>(true);
	let guiApplications = $state<boolean>(false);
	let enableCliShim = $state<boolean>(true);
	let customRootfsPath = $state<string>('');

	const memoryOptions = $derived.by<SegmentOption<string>[]>(() => {
		const base = recommendedProfile?.memoryOptionsGb.length
			? recommendedProfile.memoryOptionsGb
			: [...DEFAULT_MEMORY_PRESETS];
		const values = base.includes(memoryLimitGb) ? base : [...base, memoryLimitGb].sort((a, b) => a - b);
		return values.map((gb) => ({ value: String(gb), label: `${gb} GB` }));
	});

	let provisioning = $state(false);
	let showProvisionLog = $state(false);
	let progressPercent = $state(0);
	let progressEvents = $state<ProvisionProgressEvent[]>([]);
	let provisionError = $state<string | null>(null);
	let finalStatus = $state<WslStatus | null>(null);
	let contextNote = $state<string | null>(null);

	let copiedCommand = $state<string | null>(null);

	const canProceedFromPrereqs = $derived(
		Boolean(prereqReport?.wsl2Ready) && !checkingPrereqs && !enablingWsl
	);

	const canOfferOneClickEnable = $derived(
		Boolean(prereqReport && !prereqReport.wsl2Ready) && enableOutcome !== 'rebootRequired'
	);

	const hasVirtualizationIssue = $derived(
		Boolean(prereqReport?.issues.some((i) => i.code === 'WSL_VIRTUALIZATION_DISABLED'))
	);

	const canClose = $derived(!provisioning && !enablingWsl);

	const stepOrder: Record<WizardStep, number> = {
		'system-check': 0,
		'engine-setup': 1,
		ready: 2
	};

	async function runPrerequisiteCheck(): Promise<void> {
		checkingPrereqs = true;
		prereqError = null;
		try {
			prereqReport = await keelClient.checkWslPrerequisites();
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			prereqError = normalized.detail
				? `${normalized.message}: ${normalized.detail}`
				: normalized.message;
		} finally {
			checkingPrereqs = false;
		}
	}

	async function loadRecommendedProfile(): Promise<void> {
		try {
			const profile = await keelClient.getWslRecommendedProfile();
			recommendedProfile = profile;
			if (!appliedInitialRecommendation) {
				memoryLimitGb = profile.memoryLimitGb;
				swapGb = profile.swapGb;
				autoMemoryReclaim = profile.autoMemoryReclaim !== 'disabled';
				guiApplications = profile.guiApplications;
				appliedInitialRecommendation = true;
			}
		} catch {
			// Best-effort hardware recommendation; keep defaults if probe fails
		}
	}

	async function handleEnableWsl2Elevated(): Promise<void> {
		enablingWsl = true;
		enableError = null;
		enableMessage = null;
		try {
			const result = await keelClient.enableWsl2Elevated();
			enableOutcome = result.outcome;
			enableMessage = result.message;
			prereqReport = result.prerequisites;
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			enableError = normalized.detail
				? `${normalized.message}: ${normalized.detail}`
				: normalized.message;
		} finally {
			enablingWsl = false;
		}
	}

	async function startProvisioning(): Promise<void> {
		step = 'engine-setup';
		provisioning = true;
		showProvisionLog = true;
		provisionError = null;
		contextNote = null;
		progressPercent = 5;
		progressEvents = [];

		let unlisten: UnlistenFn | null = null;
		try {
			unlisten = await listen<ProvisionProgressEvent>(PROVISION_EVENT_CHANNEL, (event) => {
				const payload = event.payload;
				progressPercent = payload.percent;
				const idx = progressEvents.findIndex((item) => item.stage === payload.stage);
				if (idx >= 0) {
					progressEvents = progressEvents.map((item, i) => (i === idx ? payload : item));
				} else {
					progressEvents = [...progressEvents, payload];
				}
			});
		} catch {
			// Running outside Tauri event runtime (e.g. browser preview)
		}

		try {
			const trimmedRootfs = customRootfsPath.trim();
			const reclaimMode = !autoMemoryReclaim
				? 'disabled'
				: recommendedProfile && recommendedProfile.autoMemoryReclaim !== 'disabled'
					? recommendedProfile.autoMemoryReclaim
					: 'gradual';
			const status = await keelClient.provisionKeelWsl({
				rootfsPath: trimmedRootfs.length > 0 ? trimmedRootfs : null,
				memoryLimitGb,
				swapGb,
				autoMemoryReclaim: reclaimMode,
				sparseVhd,
				guiApplications,
				enableCliShim,
				engineMode
			});

			if (enableCliShim) {
				try {
					const ctx = await keelClient.setupDockerContextKeel(true);
					contextNote = ctx.message;
				} catch {
					contextNote = 'CLI shims installed (docker context keel can be activated in Settings).';
				}
			}

			await keelClient.startEngine();
			await engineStore.refresh();

			finalStatus = status;
			progressPercent = 100;
			step = 'ready';
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			provisionError = normalized.detail
				? `${normalized.message}: ${normalized.detail}`
				: normalized.message;
		} finally {
			provisioning = false;
			if (unlisten) {
				unlisten();
			}
		}
	}

	async function copyFixCommand(command: string): Promise<void> {
		try {
			await navigator.clipboard.writeText(command);
			copiedCommand = command;
			setTimeout(() => {
				if (copiedCommand === command) {
					copiedCommand = null;
				}
			}, 1800);
		} catch {
			// Clipboard unavailable
		}
	}

	function handleFinish(): void {
		if (finalStatus) {
			onComplete?.(finalStatus);
		}
		onClose?.();
	}

	$effect(() => {
		if (!open) return;
		return navStore.registerOverlay(
			'onboarding-wizard-modal',
			OVERLAY_PRIORITY.FORM_MODAL,
			() => {
				if (canClose) {
					onClose?.();
				}
			}
		);
	});

	$effect(() => {
		if (open) {
			step = 'system-check';
			showProvisionLog = false;
			provisionError = null;
			enableOutcome = null;
			enableMessage = null;
			enableError = null;
			contextNote = null;
			appliedInitialRecommendation = false;
			guiApplications = false;
			void runPrerequisiteCheck();
			void loadRecommendedProfile();
		}
	});
</script>

{#if open}
	<div class="k-modal-backdrop p-4" role="presentation">
		<div
			class="k-modal flex w-full max-w-[580px] flex-col overflow-hidden"
			role="dialog"
			aria-modal="true"
			aria-labelledby="keel-onboarding-title"
		>
			<!-- Header -->
			<header
				class="flex items-center justify-between border-b border-[var(--k-divider)] px-5 py-4"
			>
				<div class="flex items-center gap-3">
					<div
						class="flex h-8 w-8 items-center justify-center rounded-lg border border-[var(--k-border)] bg-[var(--k-surface-subtle)]"
					>
						<BrandMark size={19} class="text-[var(--k-text-primary)]" />
					</div>
					<div>
						<h2
							id="keel-onboarding-title"
							class="text-[14px] font-semibold tracking-tight text-[var(--k-text-primary)]"
						>
							Keel One-Click Engine Setup
						</h2>
						<p class="text-[11.5px] text-[var(--k-text-muted)]">
							Isolated Alpine <code class="font-mono">keel-wsl</code> (SHA-256 verified) &amp;
							<code class="font-mono">.wslconfig</code>
						</p>
					</div>
				</div>

				{#if canClose}
					<button
						type="button"
						class="k-pane-toggle"
						aria-label="Close setup wizard"
						onclick={() => onClose?.()}
					>
						<X size={15} />
					</button>
				{/if}
			</header>

			<!-- 3-Step Indicator: System Check -> Engine Setup -> Ready -->
			<div
				class="flex items-center gap-2 border-b border-[var(--k-divider)] bg-[var(--k-surface-subtle)] px-5 py-2.5 text-[11.5px]"
			>
				{#each [
					{ id: 'system-check' as const, label: '1. System Check' },
					{ id: 'engine-setup' as const, label: '2. Engine Setup' },
					{ id: 'ready' as const, label: '3. Ready' }
				] as item (item.id)}
					{@const isCurrent = step === item.id}
					{@const isDone = stepOrder[step] > stepOrder[item.id]}
					<span
						class="inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 font-medium transition-colors"
						style:background={isCurrent ? 'var(--k-surface-active)' : 'transparent'}
						style:color={isCurrent
							? 'var(--k-text-primary)'
							: isDone
								? 'var(--k-success)'
								: 'var(--k-text-muted)'}
					>
						{#if isDone}
							<CheckCircle2 size={12} />
						{/if}
						{item.label}
					</span>
				{/each}
			</div>

			<!-- Body -->
			<div class="flex max-h-[68vh] flex-col gap-4 overflow-y-auto px-5 py-4">
				{#if step === 'system-check'}
					{#if resumedAfterReboot}
						<div
							class="flex items-start gap-2.5 rounded-lg border px-3.5 py-2.5 text-[12px]"
							style:border-color="var(--k-accent)"
							style:background="var(--k-accent-soft)"
						>
							<RotateCcw size={15} class="mt-0.5 shrink-0" style="color: var(--k-accent)" />
							<div>
								<div class="font-semibold text-[var(--k-text-primary)]">
									Resumed after Windows restart
								</div>
								<p class="mt-0.5 text-[11.5px] text-[var(--k-text-secondary)]">
									Verifying WSL2 activation so you can continue straight to installing
									<code class="font-mono">keel-wsl</code>.
								</p>
							</div>
						</div>
					{/if}

					<div class="flex items-center justify-between gap-3">
						<p class="text-[12.5px] text-[var(--k-text-secondary)]">
							Checking Windows Subsystem for Linux 2, virtualization, and kernel readiness.
						</p>
						<button
							type="button"
							class="k-btn btn-calm h-7 shrink-0 px-2.5 text-[11.5px]"
							disabled={checkingPrereqs || enablingWsl}
							onclick={runPrerequisiteCheck}
						>
							<RefreshCw size={12} class={checkingPrereqs ? 'animate-spin' : ''} />
							<span>Re-check</span>
						</button>
					</div>

					{#if checkingPrereqs && !prereqReport}
						<div
							class="flex items-center gap-2.5 rounded-lg border border-[var(--k-border)] bg-[var(--k-surface-subtle)] p-4 text-[12.5px] text-[var(--k-text-secondary)]"
						>
							<Loader2 size={15} class="animate-spin text-[var(--k-text-secondary)]" />
							<span>Inspecting host WSL2 environment...</span>
						</div>
					{:else if prereqError}
						<div
							class="rounded-lg border p-3.5 text-[12px]"
							style:border-color="var(--k-danger)"
							style:background="var(--k-danger-soft)"
							style:color="var(--k-danger)"
						>
							{prereqError}
						</div>
					{:else if prereqReport}
						<div
							class="divide-y divide-[var(--k-divider)] rounded-lg border border-[var(--k-border)] bg-[var(--k-surface-subtle)]"
						>
							{#each [
								{ label: 'WSL2 Subsystem Installed', ok: prereqReport.wslInstalled },
								{
									label: 'Hardware Virtualization & VMP',
									ok: prereqReport.virtualizationEnabled
								},
								{ label: 'WSL2 Linux Kernel Updated', ok: prereqReport.kernelReady },
								{
									label: prereqReport.distroExists
										? 'keel-wsl Distro Already Present'
										: 'keel-wsl Distro Ready to Provision',
									ok: true
								}
							] as row (row.label)}
								<div class="flex items-center justify-between px-3.5 py-2.5 text-[12.5px]">
									<span class="text-[var(--k-text-primary)]">{row.label}</span>
									{#if row.ok}
										<span
											class="inline-flex items-center gap-1 text-[11.5px] font-medium"
											style:color="var(--k-success)"
										>
											<CheckCircle2 size={14} />
											Ready
										</span>
									{:else}
										<span
											class="inline-flex items-center gap-1 text-[11.5px] font-medium"
											style:color="var(--k-warning)"
										>
											<AlertTriangle size={14} />
											Action Needed
										</span>
									{/if}
								</div>
							{/each}
						</div>

						<!-- One-click UAC elevation banner & outcome feedback -->
						{#if enableOutcome === 'rebootRequired' && enableMessage}
							<div
								class="flex items-start gap-2.5 rounded-lg border p-3.5 text-[12px]"
								style:border-color="var(--k-warning)"
								style:background="var(--k-warning-soft)"
							>
								<RotateCcw size={16} class="mt-0.5 shrink-0" style="color: var(--k-warning)" />
								<div>
									<div class="font-semibold text-[var(--k-text-primary)]">
										Restart Windows to Finish Enabling WSL2
									</div>
									<p class="mt-0.5 text-[11.5px] text-[var(--k-text-secondary)]">
										{enableMessage}
									</p>
								</div>
							</div>
						{:else if enableOutcome === 'userCancelled' && enableMessage}
							<div
								class="flex items-start gap-2.5 rounded-lg border p-3 text-[12px]"
								style:border-color="var(--k-border-strong)"
								style:background="var(--k-surface-subtle)"
							>
								<Info size={15} class="mt-0.5 shrink-0 text-[var(--k-text-secondary)]" />
								<div class="flex-1">
									<div class="font-medium text-[var(--k-text-primary)]">
										UAC Permission Cancelled
									</div>
									<p class="mt-0.5 text-[11.5px] text-[var(--k-text-secondary)]">
										{enableMessage}
									</p>
								</div>
							</div>
						{:else if enableOutcome === 'alreadyEnabled' && enableMessage}
							<div
								class="flex items-center gap-2 rounded-lg border p-3 text-[12px]"
								style:border-color="var(--k-success)"
								style:background="var(--k-success-soft)"
							>
								<CheckCircle2 size={15} style="color: var(--k-success)" />
								<span class="text-[var(--k-text-primary)]">{enableMessage}</span>
							</div>
						{/if}

						{#if enableError}
							<div
								class="rounded-lg border p-3 text-[12px]"
								style:border-color="var(--k-danger)"
								style:background="var(--k-danger-soft)"
								style:color="var(--k-danger)"
							>
								{enableError}
							</div>
						{/if}

						{#if prereqReport.issues.length > 0}
							<div class="flex flex-col gap-2.5">
								{#if canOfferOneClickEnable}
									<div
										class="flex items-center justify-between gap-3 rounded-lg border border-[var(--k-border)] bg-[var(--k-surface-subtle)] p-3"
									>
										<div class="min-w-0">
											<div class="text-[12.5px] font-semibold text-[var(--k-text-primary)]">
												1-Click WSL2 Setup (Administrator UAC)
											</div>
											<p class="mt-0.5 text-[11.5px] text-[var(--k-text-secondary)]">
												Automatically runs <code class="font-mono">wsl --install --no-distribution</code> and
												resumes Keel after Windows restarts.
											</p>
											{#if hasVirtualizationIssue}
												<p class="mt-1 text-[11px] text-[var(--k-text-muted)]">
													If hardware virtualization (VT-x / AMD-V) is off in BIOS/UEFI, enable it in firmware
													settings as well.
												</p>
											{/if}
										</div>
										<button
											type="button"
											class="k-btn btn-primary shrink-0 px-3 py-1.5 text-[12px]"
											disabled={enablingWsl}
											onclick={handleEnableWsl2Elevated}
										>
											{#if enablingWsl}
												<Loader2 size={13} class="animate-spin" />
												<span>Enabling...</span>
											{:else}
												<ShieldCheck size={13} />
												<span>Enable WSL2 Automatically</span>
											{/if}
										</button>
									</div>
								{/if}

								{#each prereqReport.issues as issue (issue.code)}
									<div
										class="flex flex-col gap-2 rounded-lg border p-3"
										style:border-color="var(--k-warning)"
										style:background="var(--k-warning-soft)"
									>
										<div class="flex items-start gap-2">
											<AlertTriangle
												size={15}
												class="mt-0.5 shrink-0"
												style="color: var(--k-warning)"
											/>
											<div class="min-w-0 flex-1">
												<div class="text-[12.5px] font-semibold text-[var(--k-text-primary)]">
													{issue.title}
												</div>
												<p class="mt-0.5 text-[11.5px] text-[var(--k-text-secondary)]">
													{issue.fixHint}
												</p>
											</div>
										</div>
										{#if issue.fixCommand}
											<div
												class="flex items-center justify-between gap-2 rounded-md border border-[var(--k-border)] bg-[var(--k-surface-solid)] px-2.5 py-1.5"
											>
												<code class="truncate font-mono text-[11.5px] text-[var(--k-text-primary)]">
													{issue.fixCommand}
												</code>
												<button
													type="button"
													class="k-pane-toggle shrink-0"
													aria-label="Copy fix command"
													onclick={() => {
														if (issue.fixCommand) {
															void copyFixCommand(issue.fixCommand);
														}
													}}
												>
													{#if copiedCommand === issue.fixCommand}
														<Check size={13} style="color: var(--k-success)" />
													{:else}
														<Copy size={13} />
													{/if}
												</button>
											</div>
										{/if}
									</div>
								{/each}
							</div>
						{/if}
					{/if}
				{:else if step === 'engine-setup'}
					{#if !showProvisionLog}
						<div class="flex flex-col gap-3.5">
							<!-- Isolation Mode -->
							<div class="flex flex-wrap items-center justify-between gap-3">
								<div class="flex items-start gap-2.5">
									<Layers size={16} class="mt-0.5 shrink-0 text-[var(--k-text-secondary)]" />
									<div>
										<div class="text-[12.5px] font-medium text-[var(--k-text-primary)]">
											Engine Isolation Mode
										</div>
										<p class="text-[11.5px] text-[var(--k-text-muted)]">
											Dedicated <code class="font-mono">keel-wsl</code> avoids Docker Desktop conflicts.
										</p>
									</div>
								</div>

								<SegmentedControl
									options={ISOLATION_OPTIONS}
									value={engineMode}
									ariaLabel="Engine Isolation Mode"
									onchange={(val) => {
										engineMode = val;
									}}
								/>
							</div>

							<!-- Memory Limit -->
							<div
								class="flex flex-wrap items-center justify-between gap-3 border-t border-[var(--k-divider)] pt-3"
							>
								<div class="flex items-start gap-2.5">
									<Cpu size={16} class="mt-0.5 shrink-0 text-[var(--k-text-secondary)]" />
									<div>
										<div class="text-[12.5px] font-medium text-[var(--k-text-primary)]">
											WSL2 Memory Limit
										</div>
										<p class="text-[11.5px] text-[var(--k-text-muted)]">
											{#if recommendedProfile}
												Detected {recommendedProfile.hostRamGb} GB host RAM &middot; Recommended: {recommendedProfile.memoryLimitGb} GB RAM, {recommendedProfile.swapGb} GB swap.
											{:else}
												Merged non-destructively into <code class="font-mono">.wslconfig</code>.
											{/if}
										</p>
									</div>
								</div>

								<SegmentedControl
									options={memoryOptions}
									value={String(memoryLimitGb)}
									ariaLabel="WSL2 Memory Limit"
									onchange={(val) => {
										memoryLimitGb = Number(val);
									}}
								/>
							</div>

							<!-- Swap Limit -->
							<div
								class="flex flex-wrap items-center justify-between gap-3 border-t border-[var(--k-divider)] pt-3"
							>
								<div class="flex items-start gap-2.5">
									<HardDrive size={16} class="mt-0.5 shrink-0 text-[var(--k-text-secondary)]" />
									<div>
										<div class="text-[12.5px] font-medium text-[var(--k-text-primary)]">
											WSL2 Swap Size
										</div>
										<p class="text-[11.5px] text-[var(--k-text-muted)]">
											Prevents Exit 137 OOM kills during container image builds.
										</p>
									</div>
								</div>

								<SegmentedControl
									options={SWAP_OPTIONS}
									value={String(swapGb)}
									ariaLabel="WSL2 Swap Size"
									onchange={(val) => {
										swapGb = Number(val);
									}}
								/>
							</div>

							<!-- Auto Memory Reclaim -->
							<div
								class="flex items-center justify-between gap-4 border-t border-[var(--k-divider)] pt-3"
							>
								<div class="flex items-start gap-2.5">
									<HardDrive size={16} class="mt-0.5 shrink-0 text-[var(--k-text-secondary)]" />
									<div>
										<div class="text-[12.5px] font-medium text-[var(--k-text-primary)]">
											Auto Memory Reclaim (<code class="font-mono">gradual</code>)
										</div>
										<p class="text-[11.5px] text-[var(--k-text-muted)]">
											Returns idle Linux page cache back to Windows automatically.
										</p>
									</div>
								</div>

								<ToggleSwitch
									bind:checked={autoMemoryReclaim}
									ariaLabel="Toggle auto memory reclaim"
								/>
							</div>

							<!-- Sparse VHD -->
							<div
								class="flex items-center justify-between gap-4 border-t border-[var(--k-divider)] pt-3"
							>
								<div class="flex items-start gap-2.5">
									<HardDrive size={16} class="mt-0.5 shrink-0 text-[var(--k-text-secondary)]" />
									<div>
										<div class="text-[12.5px] font-medium text-[var(--k-text-primary)]">
											Sparse VHDX (<code class="font-mono">sparseVhd=true</code>)
										</div>
										<p class="text-[11.5px] text-[var(--k-text-muted)]">
											Allows <code class="font-mono">ext4.vhdx</code> to shrink when images are pruned.
										</p>
									</div>
								</div>

								<ToggleSwitch bind:checked={sparseVhd} ariaLabel="Toggle sparse VHD" />
							</div>

							<!-- Linux GUI Apps (WSLg) -->
							<div
								class="flex items-center justify-between gap-4 border-t border-[var(--k-divider)] pt-3"
							>
								<div class="flex items-start gap-2.5">
									<Layers size={16} class="mt-0.5 shrink-0 text-[var(--k-text-secondary)]" />
									<div>
										<div class="text-[12.5px] font-medium text-[var(--k-text-primary)]">
											Linux GUI Apps (WSLg)
										</div>
										<p class="text-[11.5px] text-[var(--k-text-muted)]">
											Off by default (headless) to save ~200-350 MB RAM. Note: <code class="font-mono">.wslconfig</code> applies globally to all WSL2 distros.
										</p>
									</div>
								</div>

								<ToggleSwitch bind:checked={guiApplications} ariaLabel="Toggle Linux GUI Apps (WSLg)" />
							</div>

							<!-- Windows CLI & Pipe Compatibility -->
							<div
								class="flex items-center justify-between gap-4 border-t border-[var(--k-divider)] pt-3"
							>
								<div class="flex items-start gap-2.5">
									<Terminal size={16} class="mt-0.5 shrink-0 text-[var(--k-text-secondary)]" />
									<div>
										<div class="text-[12.5px] font-medium text-[var(--k-text-primary)]">
											Windows CLI &amp; Named Pipe Compatibility
										</div>
										<p class="text-[11.5px] text-[var(--k-text-muted)]">
											Configures <code class="font-mono">docker</code> /
											<code class="font-mono">docker-compose</code> PATH shim,
											<code class="font-mono">docker context keel</code>, and pipe bridge.
										</p>
									</div>
								</div>

								<ToggleSwitch
									bind:checked={enableCliShim}
									ariaLabel="Toggle Windows CLI shim"
								/>
							</div>

							<!-- Optional Local Alpine Rootfs Override -->
							<div class="flex flex-col gap-1.5 border-t border-[var(--k-divider)] pt-3">
								<label
									for="keel-custom-rootfs-path"
									class="text-[12.5px] font-medium text-[var(--k-text-primary)]"
								>
									Offline Rootfs Tarball Override
									<span class="font-normal text-[var(--k-text-muted)]">(Optional)</span>
								</label>
								<input
									id="keel-custom-rootfs-path"
									type="text"
									bind:value={customRootfsPath}
									placeholder="Leave empty to auto-download verified Alpine 3.21 minirootfs (~3.6 MB)"
									class="k-input h-8 w-full px-2.5 font-mono text-[11.5px]"
								/>
							</div>
						</div>
					{:else}
						<div class="flex flex-col gap-3">
							<div class="flex items-center justify-between text-[12px]">
								<span class="font-medium text-[var(--k-text-primary)]">
									{provisionError
										? 'Provisioning paused due to an error'
										: 'Installing & starting keel-wsl Docker Engine...'}
								</span>
								<span class="font-mono text-[var(--k-text-muted)]">{progressPercent}%</span>
							</div>

							<div class="h-1.5 w-full overflow-hidden rounded-full bg-[var(--k-seg-bg)]">
								<div
									class="h-full rounded-full transition-all duration-300"
									style:width={`${progressPercent}%`}
									style:background={provisionError ? 'var(--k-danger)' : 'var(--k-accent)'}
								></div>
							</div>

							<div
								class="flex flex-col gap-1.5 rounded-lg border border-[var(--k-border)] bg-[var(--k-surface-subtle)] p-3"
							>
								{#if progressEvents.length === 0 && !provisionError}
									<div class="flex items-center gap-2 text-[12px] text-[var(--k-text-secondary)]">
										<Loader2 size={13} class="animate-spin text-[var(--k-text-secondary)]" />
										<span>Starting silent WSL2 provisioning...</span>
									</div>
								{:else}
									{#each progressEvents as ev (ev.stage)}
										<div class="flex items-center gap-2 text-[12px]">
											{#if ev.status === 'completed'}
												<CheckCircle2
													size={13}
													class="shrink-0"
													style="color: var(--k-success)"
												/>
											{:else if ev.status === 'failed'}
												<AlertTriangle
													size={13}
													class="shrink-0"
													style="color: var(--k-danger)"
												/>
											{:else}
												<Loader2
													size={13}
													class="shrink-0 animate-spin text-[var(--k-text-secondary)]"
												/>
											{/if}
											<span class="text-[var(--k-text-primary)]">{ev.message}</span>
										</div>
									{/each}
								{/if}
							</div>

							{#if provisionError}
								<div
									class="flex flex-col gap-2 rounded-lg border p-3 text-[12px]"
									style:border-color="var(--k-danger)"
									style:background="var(--k-danger-soft)"
									style:color="var(--k-danger)"
								>
									<div>{provisionError}</div>
								</div>

								<div class="flex flex-col gap-1.5">
									<label
										for="keel-retry-rootfs-path"
										class="text-[12px] font-medium text-[var(--k-text-primary)]"
									>
										Offline Rootfs Tarball Fallback (if offline / no internet)
									</label>
									<input
										id="keel-retry-rootfs-path"
										type="text"
										bind:value={customRootfsPath}
										placeholder="C:\\path\\to\\alpine-minirootfs-3.21.3-x86_64.tar.gz"
										class="k-input h-8 w-full px-2.5 font-mono text-[11.5px]"
									/>
								</div>
							{/if}
						</div>
					{/if}
				{:else if step === 'ready'}
					<div class="flex flex-col gap-3">
						<div
							class="flex items-center gap-2.5 rounded-lg border p-3.5"
							style:border-color="var(--k-success)"
							style:background="var(--k-success-soft)"
						>
							<CheckCircle2 size={18} style="color: var(--k-success)" />
							<div>
								<div class="text-[13px] font-semibold text-[var(--k-text-primary)]">
									keel-wsl Engine is Ready
								</div>
								<p class="text-[11.5px] text-[var(--k-text-secondary)]">
									Your lightweight WSL2 Docker Engine, hygiene rules, and CLI integration are active.
								</p>
							</div>
						</div>

						{#if finalStatus}
							<div
								class="divide-y divide-[var(--k-divider)] rounded-lg border border-[var(--k-border)] bg-[var(--k-surface-subtle)] text-[12px]"
							>
								<div class="flex items-center justify-between px-3.5 py-2">
									<span class="text-[var(--k-text-muted)]">Distro</span>
									<code class="font-mono text-[var(--k-text-primary)]">
										{finalStatus.distroName}
									</code>
								</div>
								<div class="flex items-center justify-between px-3.5 py-2">
									<span class="text-[var(--k-text-muted)]">Isolation Mode</span>
									<span class="font-medium text-[var(--k-text-primary)]">
										{engineMode === 'keel-isolated' ? 'Isolated (keel-wsl)' : 'Auto Compatibility'}
									</span>
								</div>
								<div class="flex items-center justify-between px-3.5 py-2">
									<span class="text-[var(--k-text-muted)]">Memory &amp; Swap</span>
									<span class="font-medium text-[var(--k-text-primary)]">
										{finalStatus.memoryLimitGb} GB RAM / {finalStatus.swapGb} GB Swap ({finalStatus.autoMemoryReclaim})
									</span>
								</div>
								<div class="flex items-center justify-between px-3.5 py-2">
									<span class="text-[var(--k-text-muted)]">Sparse VHDX</span>
									<span class="font-medium text-[var(--k-text-primary)]">
										{finalStatus.sparseVhd ? 'Enabled' : 'Disabled'}
									</span>
								</div>
								<div class="flex items-center justify-between px-3.5 py-2">
									<span class="text-[var(--k-text-muted)]">Windows CLI Shim</span>
									<span class="font-medium text-[var(--k-text-primary)]">
										{finalStatus.cliShimInstalled ? 'Installed' : 'Not installed'}
									</span>
								</div>
							</div>
						{/if}

						{#if contextNote}
							<p class="text-[11.5px] text-[var(--k-text-muted)]">{contextNote}</p>
						{/if}
					</div>
				{/if}
			</div>

			<!-- Footer -->
			<footer
				class="flex items-center justify-between border-t border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] px-5 py-3.5"
			>
				<div>
					{#if step === 'system-check' && canClose}
						<button
							type="button"
							class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
							onclick={() => onClose?.()}
						>
							<span>Skip for now</span>
						</button>
					{:else if step === 'engine-setup' && !showProvisionLog}
						<button
							type="button"
							class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
							onclick={() => {
								step = 'system-check';
							}}
						>
							<ArrowLeft size={13} />
							<span>Back</span>
						</button>
					{:else if step === 'engine-setup' && provisionError}
						<button
							type="button"
							class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
							onclick={() => {
								showProvisionLog = false;
								provisionError = null;
							}}
						>
							<ArrowLeft size={13} />
							<span>Adjust Settings</span>
						</button>
					{/if}
				</div>

				<div class="flex items-center gap-2">
					{#if step === 'system-check'}
						{#if canOfferOneClickEnable && !canProceedFromPrereqs}
							<button
								type="button"
								class="k-btn btn-primary px-3.5 py-1.5 text-[12.5px]"
								disabled={enablingWsl || checkingPrereqs}
								onclick={handleEnableWsl2Elevated}
							>
								{#if enablingWsl}
									<Loader2 size={13} class="animate-spin" />
									<span>Enabling WSL2...</span>
								{:else}
									<ShieldCheck size={13} />
									<span>Enable WSL2 Automatically</span>
								{/if}
							</button>
						{/if}

						<button
							type="button"
							class={canProceedFromPrereqs
								? 'k-btn btn-primary px-3.5 py-1.5 text-[12.5px]'
								: 'k-btn btn-calm px-3.5 py-1.5 text-[12.5px]'}
							disabled={!canProceedFromPrereqs}
							onclick={() => {
								step = 'engine-setup';
							}}
						>
							<span>Continue</span>
							<ArrowRight size={13} />
						</button>
					{:else if step === 'engine-setup' && !showProvisionLog}
						<button
							type="button"
							class="k-btn btn-primary px-3.5 py-1.5 text-[12.5px]"
							onclick={startProvisioning}
						>
							<span>Install &amp; Start Engine</span>
							<ArrowRight size={13} />
						</button>
					{:else if step === 'engine-setup' && provisionError}
						<button
							type="button"
							class="k-btn btn-primary px-3.5 py-1.5 text-[12.5px]"
							onclick={startProvisioning}
						>
							<RefreshCw size={13} />
							<span>Retry Provisioning</span>
						</button>
					{:else if step === 'ready'}
						<button
							type="button"
							class="k-btn btn-primary px-3.5 py-1.5 text-[12.5px]"
							onclick={handleFinish}
						>
							<span>Launch Keel</span>
						</button>
					{/if}
				</div>
			</footer>
		</div>
	</div>
{/if}
