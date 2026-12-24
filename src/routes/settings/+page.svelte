<script lang="ts">
	import { onMount } from 'svelte';
	import { page } from '$app/stores';
	import { listen, type UnlistenFn } from '@tauri-apps/api/event';
	import type {
		AppConfig,
		AutoMemoryReclaimMode,
		DiagnosticCheck,
		DiagnosticSeverity,
		DiagnosticsReport,
		DockerDaemonConfig,
		DockerDesktopImportInventory,
		DockerDesktopImportProgressEvent,
		DockerDesktopImportSummary,
		UpdateCheckResult,
		UpdateProgressEvent,
		EngineMode,
		EnginePackageVersions,
		RegistryProfile,
		ThemePreference,
		TrayCloseBehavior,
		WslConfigUpdate,
		WslStatus
	} from '$lib/ipc/contracts';
	import {
		ENGINE_STATUS_EVENT,
		keelClient,
		normalizeKeelError,
		type EngineStatus,
		type RegistryLoginInput
	} from '$lib/ipc/client';
	import PageHeader from '$lib/components/layout/PageHeader.svelte';
	import CustomDropdown, {
		type DropdownOption
	} from '$lib/components/shared/CustomDropdown.svelte';
	import OnboardingWizardModal from '$lib/components/shared/OnboardingWizardModal.svelte';
	import SegmentedControl, {
		type SegmentOption
	} from '$lib/components/shared/SegmentedControl.svelte';
	import SkeletonRows from '$lib/components/shared/SkeletonRows.svelte';
	import ToggleSwitch from '$lib/components/shared/ToggleSwitch.svelte';
	import { buildsNetworksStore, formatBytes } from '$lib/stores/buildsNetworks.svelte';
	import { engineStore } from '$lib/stores/engine.svelte';
	import { formatReclaimedSpace } from '$lib/stores/imagesVolumes.svelte';
	import { navStore } from '$lib/stores/navigation.svelte';
	import { themeStore } from '$lib/stores/theme.svelte';
	import { restartWsl2WithConsent } from '$lib/utils/wsl';
	import RegistryLoginModal from './RegistryLoginModal.svelte';

	function isTauriRuntime(): boolean {
		return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
	}

	function hasStoredThemePreference(): boolean {
		if (typeof window === 'undefined') return false;
		try {
			const stored = window.localStorage.getItem('keel.theme');
			return stored === 'light' || stored === 'dark' || stored === 'system';
		} catch {
			return false;
		}
	}

	const themeOptions: readonly SegmentOption<ThemePreference>[] = [
		{ value: 'light', label: 'Light' },
		{ value: 'dark', label: 'Dark' },
		{ value: 'system', label: 'System' }
	];

	const engineModeOptions: readonly SegmentOption<EngineMode>[] = [
		{ value: 'keel-isolated', label: 'Keel Isolated' },
		{ value: 'auto', label: 'Auto Compatible' }
	];

	const DEFAULT_MEMORY_PRESETS = [2, 4, 6, 8] as const;

	function memoryHint(gb: number, recGb: number | undefined): string {
		if (recGb !== undefined && gb === recGb) {
			return 'Recommended for this PC';
		}
		if (gb <= 2) return 'Lightweight workloads';
		if (gb <= 4) return 'Balanced default';
		if (gb <= 8) return 'Multi-container Compose';
		return 'Heavy local builds & DBs';
	}

	const memoryOptions = $derived.by<DropdownOption<string>[]>(() => {
		const rec = wslStatus?.recommended;
		const base = rec?.memoryOptionsGb.length ? rec.memoryOptionsGb : [...DEFAULT_MEMORY_PRESETS];
		const currentGb = Number(wslMemory);
		const values =
			Number.isFinite(currentGb) && currentGb >= 1 && !base.includes(currentGb)
				? [...base, currentGb].sort((a, b) => a - b)
				: base;
		return values.map((gb) => ({
			value: String(gb),
			label: `${gb} GB limit`,
			hint: memoryHint(gb, rec?.memoryLimitGb)
		}));
	});

	const reclaimOptions: readonly DropdownOption<AutoMemoryReclaimMode>[] = [
		{ value: 'disabled', label: 'Disabled', hint: 'Keep cached pages in WSL2' },
		{ value: 'gradual', label: 'Gradual', hint: 'Reclaim idle pages smoothly' },
		{ value: 'dropcache', label: 'Drop Cache', hint: 'Aggressive page-cache reclaim' }
	];

	const idleSleepOptions: readonly DropdownOption<string>[] = [
		{ value: 'off', label: 'Off', hint: 'Keep keel-wsl running' },
		{ value: '10', label: '10 minutes', hint: 'Sleep when 0 containers active' },
		{ value: '15', label: '15 minutes', hint: 'Balanced battery & RAM' },
		{ value: '30', label: '30 minutes', hint: 'Extended dev sessions' },
		{ value: '60', label: '60 minutes', hint: 'Long idle grace window' }
	];

	let themeValue = $derived<ThemePreference>(themeStore.preference);
	let engineMode = $state<EngineMode>('auto');
	let wslMemory = $state<string>(String(engineStore.wslMemoryLimitGb));
	let wslSwapGb = $state<number>(2);
	let minimizeToTray = $state<boolean>(true);
	let destroyWebviewOnTray = $state<boolean>(true);
	let launchAtLogin = $state<boolean>(false);
	let cliShimEnabled = $state<boolean>(true);
	let autoMemoryReclaim = $state<AutoMemoryReclaimMode>('gradual');
	let sparseVhd = $state<boolean>(true);
	let dnsTunnelingAndProxy = $state<boolean>(true);
	let guiApplications = $state<boolean>(false);
	let idleSleepOption = $state<string>('10');
	let sleepingEngine = $state<boolean>(false);

	let wslStatus = $state<WslStatus | null>(null);
	let engineStatus = $state<EngineStatus | null>(null);
	let startingEngine = $state<boolean>(false);
	let stoppingEngine = $state<boolean>(false);
	let restartingWsl = $state<boolean>(false);
	let configuringContext = $state<boolean>(false);
	let savingConfig = $state<boolean>(false);
	let savingWsl = $state<boolean>(false);
	let togglingShim = $state<boolean>(false);
	let compactingVhdx = $state<boolean>(false);
	let enginePackages = $state<EnginePackageVersions | null>(null);
	let upgradingEngine = $state<boolean>(false);

	const activeEndpointLabel = $derived(
		engineStatus?.activePipe || engineStatus?.endpoint || '//./pipe/keel_docker_engine'
	);

	let registryModalOpen = $state<boolean>(false);
	let registryInitialHost = $state<string>('');
	let onboardingOpen = $state<boolean>(false);
	let onboardingResumePending = $state<boolean>(false);
	let hydrated = false;

	function currentIdleSleepMinutes(): number | null {
		if (idleSleepOption === 'off') return null;
		const parsed = Number(idleSleepOption);
		return Number.isFinite(parsed) && parsed > 0 ? parsed : null;
	}

	// Docker Daemon & Local Registries (daemon.json + custom CA certs + BuildKit GC)
	let daemonConfig = $state<DockerDaemonConfig>({
		insecureRegistries: [],
		registryMirrors: [],
		customCaHosts: [],
		buildkitGcEnabled: false,
		buildkitGcKeepStorageGb: 6
	});
	const BUILDKIT_GC_MIN_GB = 2;
	const BUILDKIT_GC_MAX_GB = 32;
	const gcKeepPresets: readonly DropdownOption<string>[] = [
		{ value: '2', label: '2 GB keep', hint: 'Minimal disk footprint' },
		{ value: '4', label: '4 GB keep', hint: 'Tight disk footprint' },
		{ value: '6', label: '6 GB keep', hint: 'Balanced default' },
		{ value: '8', label: '8 GB keep', hint: 'Node / Rust multi-stage' },
		{ value: '12', label: '12 GB keep', hint: 'Large monorepo builds' },
		{ value: '16', label: '16 GB keep', hint: 'Heavy multi-project cache' },
		{ value: '24', label: '24 GB keep', hint: 'Large local build farm' },
		{ value: '32', label: '32 GB keep', hint: 'Maximum retention cap' }
	];
	let gcKeepSelection = $derived(String(daemonConfig.buildkitGcKeepStorageGb ?? 6));
	const gcKeepDropdownOptions = $derived.by<DropdownOption<string>[]>(() => {
		const current = daemonConfig.buildkitGcKeepStorageGb ?? 6;
		const exists = gcKeepPresets.some((opt) => Number(opt.value) === current);
		if (exists || current < BUILDKIT_GC_MIN_GB || current > BUILDKIT_GC_MAX_GB) {
			return [...gcKeepPresets];
		}
		return [
			...gcKeepPresets,
			{ value: String(current), label: `${current} GB keep`, hint: 'Custom daemon.json value' }
		].sort((a, b) => Number(a.value) - Number(b.value));
	});
	const lowWslMemoryGuardrail = $derived(
		Number(wslMemory) <= 2 && (wslStatus?.recommended?.hostRamGb ?? 0) >= 12
	);
	let loadingDaemonConfig = $state<boolean>(false);
	let savingDaemonConfig = $state<boolean>(false);
	let uploadingCaCert = $state<boolean>(false);
	let daemonConfigDirty = $state<boolean>(false);
	let newInsecureHost = $state<string>('');
	let newMirrorUrl = $state<string>('');
	let caCertHost = $state<string>('');
	let caCertPem = $state<string>('');
	let caCertFileName = $state<string>('');
	let daemonValidationError = $state<string | null>(null);
	let caValidationError = $state<string | null>(null);
	let daemonSectionEl = $state<HTMLElement | null>(null);
	let registriesSectionEl = $state<HTMLElement | null>(null);
	let diagnosticsReport = $state<DiagnosticsReport | null>(null);
	let runningDiagnostics = $state<boolean>(false);
	let exportingDiagnostics = $state<boolean>(false);
	let fixingDiagnosticId = $state<string | null>(null);

	// Import from Docker Desktop (TKT-KEEL-85)
	const DOCKER_IMPORT_PROGRESS_EVENT = 'docker:import-progress';
	const IMPORT_DISK_HEADROOM_BYTES = 1024 * 1024 * 1024;
	let importInventory = $state<DockerDesktopImportInventory | null>(null);
	let scanningImport = $state<boolean>(false);
	let selectedImportImages = $state<Record<string, boolean>>({});
	let selectedImportVolumes = $state<Record<string, boolean>>({});
	let overwriteExistingVolumes = $state<boolean>(false);
	let ignoreImportDiskWarning = $state<boolean>(false);
	let importingDesktop = $state<boolean>(false);
	let activeImportId = $state<string | null>(null);
	let importProgress = $state<DockerDesktopImportProgressEvent | null>(null);
	let importSummary = $state<DockerDesktopImportSummary | null>(null);

	// Signed Auto-Updater (TKT-KEEL-84)
	const UPDATER_PROGRESS_EVENT = 'updater:progress';
	let autoCheckUpdates = $state<boolean>(true);
	let includePrereleases = $state<boolean>(false);
	let lastUpdateCheckEpochMs = $state<number | null>(null);
	let checkingUpdates = $state<boolean>(false);
	let installingUpdate = $state<boolean>(false);
	let updateResult = $state<UpdateCheckResult | null>(null);
	let updateProgress = $state<UpdateProgressEvent | null>(null);
	let blockedBuildsCount = $state<number>(0);

	const selectedImportImageKeys = $derived(
		Object.entries(selectedImportImages)
			.filter(([, checked]) => checked)
			.map(([key]) => key)
	);
	const selectedImportVolumeKeys = $derived(
		Object.entries(selectedImportVolumes)
			.filter(([, checked]) => checked)
			.map(([key]) => key)
	);
	const selectedImportEstimatedBytes = $derived.by(() => {
		if (!importInventory) return 0;
		let sum = 0;
		for (const img of importInventory.images) {
			if (selectedImportImages[img.primaryRef]) {
				sum += img.sizeBytes;
			}
		}
		for (const vol of importInventory.volumes) {
			if (selectedImportVolumes[vol.name] && vol.sizeBytes !== null) {
				sum += vol.sizeBytes;
			}
		}
		return sum;
	});
	const importLowDiskWarning = $derived.by(() => {
		if (!importInventory || importInventory.keelFreeBytes === null) return false;
		if (selectedImportEstimatedBytes === 0) return false;
		return selectedImportEstimatedBytes + IMPORT_DISK_HEADROOM_BYTES > importInventory.keelFreeBytes;
	});

	function currentConfigSnapshot(overrides?: Partial<AppConfig>): AppConfig {
		const trayBehavior: TrayCloseBehavior =
			overrides?.trayCloseBehavior ??
			(destroyWebviewOnTray ? 'destroy-webview' : 'hide-window');
		return {
			theme: overrides?.theme ?? themeStore.preference,
			minimizeToTray: overrides?.minimizeToTray ?? minimizeToTray,
			trayCloseBehavior: trayBehavior,
			launchAtLogin: overrides?.launchAtLogin ?? launchAtLogin,
			cliShimEnabled: overrides?.cliShimEnabled ?? cliShimEnabled,
			wslMemoryGb: overrides?.wslMemoryGb ?? Number(wslMemory),
			engineMode: overrides?.engineMode ?? engineMode,
			idleSleepMinutes:
				overrides && 'idleSleepMinutes' in overrides
					? overrides.idleSleepMinutes
					: currentIdleSleepMinutes(),
			onboardingResumePending: overrides?.onboardingResumePending ?? onboardingResumePending,
			autoCheckUpdates: overrides?.autoCheckUpdates ?? autoCheckUpdates,
			includePrereleases: overrides?.includePrereleases ?? includePrereleases,
			lastUpdateCheckEpochMs:
				overrides && 'lastUpdateCheckEpochMs' in overrides
					? overrides.lastUpdateCheckEpochMs
					: lastUpdateCheckEpochMs
		};
	}

	function currentWslConfigSnapshot(overrides?: Partial<WslConfigUpdate>): WslConfigUpdate {
		return {
			memoryLimitGb: overrides?.memoryLimitGb ?? Number(wslMemory),
			swapGb: overrides?.swapGb ?? wslSwapGb,
			autoMemoryReclaim: overrides?.autoMemoryReclaim ?? autoMemoryReclaim,
			sparseVhd: overrides?.sparseVhd ?? sparseVhd,
			dnsTunneling: overrides?.dnsTunneling ?? dnsTunnelingAndProxy,
			autoProxy: overrides?.autoProxy ?? dnsTunnelingAndProxy,
			guiApplications: overrides?.guiApplications ?? guiApplications
		};
	}

	async function hydrateSettings(): Promise<void> {
		if (!isTauriRuntime()) return;
		try {
			const [cfg, wsl, shim, eng] = await Promise.all([
				keelClient.getAppConfig(),
				keelClient.getWslStatus().catch(() => null),
				keelClient.getCliShimStatus().catch(() => null),
				keelClient.getEngineStatus().catch(() => null)
			]);
			if (eng) {
				engineStatus = eng;
				void loadEnginePackages();
			}

			// Preserve an explicit user/session theme preference in localStorage
			// (e.g. dark mode parity capture or recent header toggle) instead of
			// resetting to cfg.theme on mount.
			if (!hasStoredThemePreference()) {
				themeStore.setPreference(cfg.theme);
			}
			minimizeToTray = cfg.minimizeToTray;
			destroyWebviewOnTray = (cfg.trayCloseBehavior ?? 'destroy-webview') === 'destroy-webview';
			launchAtLogin = cfg.launchAtLogin;
			cliShimEnabled = shim ? shim.installed : cfg.cliShimEnabled;
			wslMemory = String(cfg.wslMemoryGb);
			engineMode = cfg.engineMode ?? 'auto';
			idleSleepOption = cfg.idleSleepMinutes ? String(cfg.idleSleepMinutes) : 'off';
			onboardingResumePending = Boolean(cfg.onboardingResumePending);
			autoCheckUpdates = cfg.autoCheckUpdates ?? true;
			includePrereleases = cfg.includePrereleases ?? false;
			lastUpdateCheckEpochMs = cfg.lastUpdateCheckEpochMs ?? null;
			engineStore.setWslMemoryLimitGb(cfg.wslMemoryGb);

			if (wsl) {
				wslStatus = wsl;
				wslMemory = String(wsl.memoryLimitGb);
				wslSwapGb = wsl.swapGb ?? 2;
				autoMemoryReclaim = wsl.autoMemoryReclaim;
				sparseVhd = wsl.sparseVhd;
				dnsTunnelingAndProxy = Boolean(wsl.dnsTunneling && wsl.autoProxy);
				guiApplications = wsl.guiApplications ?? false;
				engineStore.setWslMemoryLimitGb(wsl.memoryLimitGb);
			}
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'warning',
				title: 'Could not load saved settings',
				detail: normalized.detail ?? normalized.message
			});
		}
	}

	async function hydrateDaemonConfig(): Promise<void> {
		if (!isTauriRuntime()) {
			daemonConfig = {
				insecureRegistries: ['192.168.1.50:5000'],
				registryMirrors: [],
				customCaHosts: [],
				buildkitGcEnabled: true,
				buildkitGcKeepStorageGb: 6
			};
			return;
		}
		loadingDaemonConfig = true;
		try {
			daemonConfig = await keelClient.getDockerDaemonConfig();
			daemonConfigDirty = false;
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'warning',
				title: 'Could not read /etc/docker/daemon.json',
				detail: normalized.detail ?? normalized.message
			});
		} finally {
			loadingDaemonConfig = false;
		}
	}

	function applyQueryDeepLinks(): void {
		const params = $page.url.searchParams;
		const addInsecure = params.get('addInsecure');
		const addCaHost = params.get('addCaHost');
		const loginHost = params.get('loginHost');
		const section = params.get('section');

		if (addInsecure) {
			newInsecureHost = addInsecure;
		}
		if (addCaHost) {
			caCertHost = addCaHost;
		}
		if (loginHost) {
			openRegistryLogin(loginHost);
		}
		if (section === 'daemon') {
			queueMicrotask(() => daemonSectionEl?.scrollIntoView({ behavior: 'smooth', block: 'start' }));
		} else if (section === 'registries') {
			queueMicrotask(() =>
				registriesSectionEl?.scrollIntoView({ behavior: 'smooth', block: 'start' })
			);
		}
	}

	onMount(() => {
		void buildsNetworksStore.loadRegistries();
		if (!hydrated) {
			hydrated = true;
			void hydrateSettings();
			void hydrateDaemonConfig();
		}
		applyQueryDeepLinks();

		let unlistenEngineStatus: UnlistenFn | null = null;
		let active = true;
		if (isTauriRuntime()) {
			void listen<EngineStatus>(ENGINE_STATUS_EVENT, (event) => {
				if (!active) return;
				engineStatus = event.payload;
			})
				.then((unlisten) => {
					if (!active) {
						unlisten();
					} else {
						unlistenEngineStatus = unlisten;
					}
				})
				.catch(() => {});
		}

		return () => {
			active = false;
			if (unlistenEngineStatus) {
				unlistenEngineStatus();
			}
		};
	});

	async function handleStartOrReconnectEngine(): Promise<void> {
		if (startingEngine || engineStore.reconnecting) return;
		startingEngine = true;
		try {
			const status = await keelClient.startEngine();
			engineStatus = status;
			if (isTauriRuntime()) {
				await engineStore.refresh();
			} else {
				await engineStore.reconnect();
			}
			if (status.connected) {
				const endpoint = status.activePipe || status.endpoint || '//./pipe/docker_engine';
				navStore.pushToast({
					tone: 'success',
					title: 'Docker Engine connected',
					detail: status.wslDistro
						? `${endpoint} via WSL2 (${status.wslDistro})`
						: endpoint
				});
			}
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'warning',
				title: 'Could not start Docker Engine',
				detail: normalized.detail ?? normalized.message
			});
		} finally {
			startingEngine = false;
		}
	}

	async function persistAppConfig(
		overrides: Partial<AppConfig>,
		toast?: { title: string; detail?: string }
	): Promise<boolean> {
		const nextConfig = currentConfigSnapshot(overrides);
		if (!isTauriRuntime()) {
			if (toast) {
				navStore.pushToast({ tone: 'info', title: toast.title, detail: toast.detail });
			}
			return true;
		}

		savingConfig = true;
		try {
			const saved = await keelClient.updateAppConfig(nextConfig);
			minimizeToTray = saved.minimizeToTray;
			destroyWebviewOnTray =
				(saved.trayCloseBehavior ?? 'destroy-webview') === 'destroy-webview';
			launchAtLogin = saved.launchAtLogin;
			cliShimEnabled = saved.cliShimEnabled;
			wslMemory = String(saved.wslMemoryGb);
			engineMode = saved.engineMode ?? engineMode;
			idleSleepOption = saved.idleSleepMinutes ? String(saved.idleSleepMinutes) : 'off';
			autoCheckUpdates = saved.autoCheckUpdates ?? autoCheckUpdates;
			includePrereleases = saved.includePrereleases ?? includePrereleases;
			lastUpdateCheckEpochMs = saved.lastUpdateCheckEpochMs ?? lastUpdateCheckEpochMs;
			engineStore.setWslMemoryLimitGb(saved.wslMemoryGb);
			if (toast) {
				navStore.pushToast({ tone: 'success', title: toast.title, detail: toast.detail });
			}
			return true;
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Failed to save configuration',
				detail: normalized.detail ?? normalized.message
			});
			return false;
		} finally {
			savingConfig = false;
		}
	}

	async function persistWslConfig(
		next: WslConfigUpdate,
		toastTitle: string,
		toastDetail: string
	): Promise<boolean> {
		if (!isTauriRuntime()) {
			navStore.pushToast({ tone: 'info', title: toastTitle, detail: toastDetail });
			return true;
		}

		savingWsl = true;
		try {
			const updated = await keelClient.updateWslConfig(next);
			if (wslStatus) {
				wslStatus = {
					...wslStatus,
					memoryLimitGb: updated.memoryLimitGb,
					swapGb: updated.swapGb,
					autoMemoryReclaim: updated.autoMemoryReclaim,
					sparseVhd: updated.sparseVhd,
					dnsTunneling: updated.dnsTunneling,
					autoProxy: updated.autoProxy,
					guiApplications: updated.guiApplications
				};
			}
			navStore.pushToast({ tone: 'success', title: toastTitle, detail: toastDetail });
			return true;
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Failed to update .wslconfig',
				detail: normalized.detail ?? normalized.message
			});
			return false;
		} finally {
			savingWsl = false;
		}
	}

	async function handleThemeChange(next: ThemePreference): Promise<void> {
		themeStore.setPreference(next);
		await persistAppConfig({ theme: next });
	}

	async function handleEngineModeChange(next: EngineMode): Promise<void> {
		const prev = engineMode;
		engineMode = next;
		const ok = await persistAppConfig(
			{ engineMode: next },
			{
				title:
					next === 'keel-isolated'
						? 'Switched to Keel Isolated mode'
						: 'Switched to Auto Compatible mode',
				detail:
					next === 'keel-isolated'
						? 'Connects exclusively to Alpine keel-wsl (ignores Docker Desktop & Ubuntu).'
						: 'Probes Docker Desktop pipes, local DOCKER_HOST, and WSL2 distros.'
			}
		);
		if (!ok) {
			engineMode = prev;
			return;
		}
		if (isTauriRuntime()) {
			try {
				engineStatus = await keelClient.getEngineStatus();
				await engineStore.refresh();
			} catch {
				// Status will refresh on next poll or manual start
			}
		}
	}

	async function handleSleepEngine(): Promise<void> {
		if (sleepingEngine) return;
		const running = engineStore.runningContainers;
		if (running > 0) {
			const accepted = await navStore.confirm({
				title: `Sleep with ${running} running container${running === 1 ? '' : 's'}?`,
				message:
					'Sleeping shuts the engine down, so running containers are stopped. Containers with a restart policy start again when the engine wakes; the others stay stopped.',
				confirmLabel: 'Stop Containers & Sleep',
				cancelLabel: 'Keep Running',
				danger: true
			});
			if (!accepted) return;
		}
		sleepingEngine = true;
		try {
			const status = await keelClient.sleepEngine();
			engineStatus = status;
			engineStore.applyEngineStatus(status);
			if (isTauriRuntime()) {
				await engineStore.refresh();
			}
			navStore.pushToast({
				tone: 'info',
				title: 'Engine sleeping',
				detail: 'WSL2 VM stopped to reclaim RAM; Named Pipe stays open and wakes on next CLI call.'
			});
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Failed to sleep engine',
				detail: normalized.detail ?? normalized.message
			});
		} finally {
			sleepingEngine = false;
		}
	}

	async function handleStopEngine(): Promise<void> {
		if (stoppingEngine) return;
		stoppingEngine = true;
		try {
			const status = await keelClient.stopEngine();
			engineStatus = status;
			engineStore.applyEngineStatus(status);
			if (isTauriRuntime()) {
				await engineStore.refresh();
			} else {
				engineStore.simulateOffline();
			}
			navStore.pushToast({
				tone: 'info',
				title: 'Engine and CLI pipe stopped',
				detail: 'WSL2 VM and Named Pipe bridge were both shut down.'
			});
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Failed to stop Docker Engine',
				detail: normalized.detail ?? normalized.message
			});
		} finally {
			stoppingEngine = false;
		}
	}

	async function handleMinimizeToTrayChange(next: boolean): Promise<void> {
		const prev = !next;
		const ok = await persistAppConfig(
			{ minimizeToTray: next },
			{
				title: next ? 'Minimize to tray enabled' : 'Minimize to tray disabled',
				detail: next
					? 'Closing the window keeps Keel resident in the tray.'
					: 'Closing the window exits Keel immediately.'
			}
		);
		if (!ok) minimizeToTray = prev;
	}

	async function handleLaunchAtLoginChange(next: boolean): Promise<void> {
		const prev = !next;
		const ok = await persistAppConfig(
			{ launchAtLogin: next },
			{
				title: next ? 'Launch at login enabled' : 'Launch at login disabled',
				detail: next
					? 'Keel will start automatically when you sign into Windows.'
					: 'Keel will only start when launched manually.'
			}
		);
		if (!ok) launchAtLogin = prev;
	}

	async function handleDestroyWebviewOnTrayChange(next: boolean): Promise<void> {
		const prev = !next;
		const behavior: TrayCloseBehavior = next ? 'destroy-webview' : 'hide-window';
		const ok = await persistAppConfig(
			{ trayCloseBehavior: behavior },
			{
				title: next
					? 'Destroy WebView on tray minimize enabled'
					: 'Hide window on tray minimize enabled',
				detail: next
					? 'Releases WebView2 RAM (< 15 MB idle) and recreates the window on tray click.'
					: 'Keeps WebView2 hidden in memory for instant reopen.'
			}
		);
		if (!ok) destroyWebviewOnTray = prev;
	}

	async function handleIdleSleepChange(val: string): Promise<void> {
		const prev = idleSleepOption;
		idleSleepOption = val;
		const minutes = val === 'off' ? null : Number(val);
		const ok = await persistAppConfig(
			{ idleSleepMinutes: minutes },
			{
				title: minutes
					? `Auto-idle engine sleep set to ${minutes} min`
					: 'Auto-idle engine sleep disabled',
				detail: minutes
					? 'Stops keel-wsl automatically when 0 containers and 0 CLI/pipe sessions are active.'
					: 'keel-wsl will remain running until stopped manually.'
			}
		);
		if (!ok) idleSleepOption = prev;
	}

	async function handleWslMemoryChange(val: string): Promise<void> {
		const prev = wslMemory;
		const gb = Number(val);
		wslMemory = val;
		engineStore.setWslMemoryLimitGb(gb);
		const ok = await persistWslConfig(
			currentWslConfigSnapshot({ memoryLimitGb: gb }),
			`Updated .wslconfig memory=${gb}GB`,
			'Saved to .wslconfig. Click Apply & Restart WSL2 to take effect.'
		);
		if (!ok) {
			wslMemory = prev;
			engineStore.setWslMemoryLimitGb(Number(prev));
		}
	}

	async function handleApplyRecommendedWsl(): Promise<void> {
		const rec = wslStatus?.recommended ?? (await keelClient.getWslRecommendedProfile());
		const prevMemory = wslMemory;
		const prevSwap = wslSwapGb;
		const prevReclaim = autoMemoryReclaim;
		const prevGui = guiApplications;

		wslMemory = String(rec.memoryLimitGb);
		wslSwapGb = rec.swapGb;
		autoMemoryReclaim = rec.autoMemoryReclaim;
		guiApplications = rec.guiApplications;
		engineStore.setWslMemoryLimitGb(rec.memoryLimitGb);

		const ok = await persistWslConfig(
			currentWslConfigSnapshot({
				memoryLimitGb: rec.memoryLimitGb,
				swapGb: rec.swapGb,
				autoMemoryReclaim: rec.autoMemoryReclaim,
				guiApplications: rec.guiApplications
			}),
			`Applied recommended ${rec.hostRamGb} GB PC profile`,
			`${rec.memoryLimitGb} GB RAM, ${rec.swapGb} GB swap, headless WSLg off. Click Apply & Restart WSL2 to activate.`
		);
		if (!ok) {
			wslMemory = prevMemory;
			wslSwapGb = prevSwap;
			autoMemoryReclaim = prevReclaim;
			guiApplications = prevGui;
			engineStore.setWslMemoryLimitGb(Number(prevMemory));
		}
	}

	async function handleWslSwapChange(event: Event): Promise<void> {
		const input = event.currentTarget as HTMLInputElement;
		const parsed = Math.max(0, Math.min(32, Math.round(Number(input.value) || 0)));
		wslSwapGb = parsed;
		await persistWslConfig(
			currentWslConfigSnapshot({ swapGb: parsed }),
			`Updated .wslconfig swap=${parsed === 0 ? '0' : `${parsed}GB`}`,
			'Saved to .wslconfig. Click Apply & Restart WSL2 to take effect.'
		);
	}

	async function handleAutoMemoryReclaimChange(next: AutoMemoryReclaimMode): Promise<void> {
		const prev = autoMemoryReclaim;
		autoMemoryReclaim = next;
		const ok = await persistWslConfig(
			currentWslConfigSnapshot({ autoMemoryReclaim: next }),
			`Set autoMemoryReclaim=${next}`,
			`Updated .wslconfig with autoMemoryReclaim=${next}.`
		);
		if (!ok) autoMemoryReclaim = prev;
	}

	async function handleSparseVhdChange(next: boolean): Promise<void> {
		const prev = !next;
		const ok = await persistWslConfig(
			currentWslConfigSnapshot({ sparseVhd: next }),
			next ? 'Sparse VHDX enabled' : 'Sparse VHDX disabled',
			next ? 'Set sparseVhd=true in .wslconfig.' : 'Set sparseVhd=false in .wslconfig.'
		);
		if (!ok) sparseVhd = prev;
	}

	async function handleDnsTunnelingAndProxyChange(next: boolean): Promise<void> {
		const prev = !next;
		const ok = await persistWslConfig(
			currentWslConfigSnapshot({ dnsTunneling: next, autoProxy: next }),
			next ? 'DNS Tunneling & Auto Proxy enabled' : 'DNS Tunneling & Auto Proxy disabled',
			`Set dnsTunneling=${next} and autoProxy=${next} in .wslconfig.`
		);
		if (!ok) dnsTunnelingAndProxy = prev;
	}

	async function handleGuiApplicationsChange(next: boolean): Promise<void> {
		const prev = !next;
		const ok = await persistWslConfig(
			currentWslConfigSnapshot({ guiApplications: next }),
			next ? 'Linux GUI Apps (WSLg) enabled' : 'Linux GUI Apps (WSLg) disabled',
			next
				? 'Set guiApplications=true in [wsl2]. Restart WSL2 to launch WSLg GUI apps (~200-350 MB extra RAM).'
				: 'Set guiApplications=false in [wsl2] and migrated [experimental] keys. Click Restart WSL2 to reclaim ~200-350 MB RAM.'
		);
		if (!ok) guiApplications = prev;
	}

	async function handleApplyAndRestartWsl2(): Promise<void> {
		if (restartingWsl) return;
		const accepted = await navStore.confirm({
			title: 'Apply & Restart WSL2?',
			message:
				'Saves .wslconfig and runs wsl --shutdown before reconnecting Keel. Running containers will briefly stop.',
			confirmLabel: 'Apply & Restart WSL2',
			cancelLabel: 'Cancel',
			danger: false
		});
		if (!accepted) return;

		restartingWsl = true;
		try {
			await persistWslConfig(
				currentWslConfigSnapshot(),
				'Saved .wslconfig',
				'Restarting WSL2 to apply updated limits...'
			);
			const status = await restartWsl2WithConsent();
			if (!status) {
				navStore.pushToast({
					tone: 'info',
					title: 'Settings saved, WSL2 not restarted',
					detail: 'The new .wslconfig limits apply after the next WSL2 restart.'
				});
				return;
			}
			engineStatus = status;
			if (isTauriRuntime()) {
				await engineStore.refresh();
			}
			navStore.pushToast({
				tone: 'success',
				title: 'WSL2 restarted cleanly',
				detail: status.activePipe || status.endpoint || 'New .wslconfig settings are active.'
			});
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Failed to restart WSL2',
				detail: normalized.detail ?? normalized.message
			});
		} finally {
			restartingWsl = false;
		}
	}

	async function handleSetupDockerContextKeel(): Promise<void> {
		if (configuringContext) return;
		configuringContext = true;
		try {
			const result = await keelClient.setupDockerContextKeel(true);
			navStore.pushToast({
				tone: 'success',
				title: `Docker context '${result.contextName}' ready`,
				detail: result.message
			});
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Failed to configure docker context keel',
				detail: normalized.detail ?? normalized.message
			});
		} finally {
			configuringContext = false;
		}
	}

	function diagnosticBadgeClass(severity: DiagnosticSeverity): string {
		switch (severity) {
			case 'OK':
				return 'border-emerald-500/35 bg-emerald-500/15 text-emerald-400';
			case 'INFO':
				return 'border-sky-500/35 bg-sky-500/15 text-sky-400';
			case 'WARN':
				return 'border-amber-500/35 bg-amber-500/15 text-amber-400';
			case 'FAIL':
				return 'border-rose-500/35 bg-rose-500/15 text-rose-400';
		}
	}

	function formatDiagnosticsReportText(report: DiagnosticsReport): string {
		const header = `Keel Doctor Report — OK: ${report.okCount} | INFO: ${report.infoCount} | WARN: ${report.warnCount} | FAIL: ${report.failCount}`;
		const body = report.checks.map((check, index) => {
			const parts = [`${index + 1}. [${check.severity}] ${check.title} — ${check.summary}`];
			if (check.detail) parts.push(`   Detail: ${check.detail}`);
			if (check.fixCommand) parts.push(`   Fix: ${check.fixCommand.replace(/\n+/g, ' / ')}`);
			return parts.join('\n');
		});
		return [header, '', ...body].join('\n');
	}

	async function handleRunDiagnostics(): Promise<void> {
		if (runningDiagnostics) return;
		runningDiagnostics = true;
		try {
			diagnosticsReport = await keelClient.runDiagnostics();
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Keel Doctor failed',
				detail: normalized.detail ?? normalized.message
			});
		} finally {
			runningDiagnostics = false;
		}
	}

	async function handleCopyDiagnosticsReport(): Promise<void> {
		if (!diagnosticsReport) return;
		try {
			await navigator.clipboard.writeText(formatDiagnosticsReportText(diagnosticsReport));
			navStore.pushToast({
				tone: 'success',
				title: 'Diagnostics report copied',
				detail: 'Sensitive values redacted'
			});
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'warning',
				title: 'Could not copy report to clipboard',
				detail: normalized.detail ?? normalized.message
			});
		}
	}

	async function handleExportDiagnostics(): Promise<void> {
		if (exportingDiagnostics) return;
		exportingDiagnostics = true;
		try {
			navStore.pushToast({
				tone: 'success',
				title: 'Diagnostics saved to Downloads',
				detail: await keelClient.exportDiagnostics()
			});
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Could not export diagnostics',
				detail: normalized.detail ?? normalized.message
			});
		} finally {
			exportingDiagnostics = false;
		}
	}

	async function handleDiagnosticFix(check: DiagnosticCheck): Promise<void> {
		if (!check.fixKind || fixingDiagnosticId) return;
		if (check.fixKind === 'copyCommand') {
			if (!check.fixCommand) return;
			try {
				await navigator.clipboard.writeText(check.fixCommand);
				navStore.pushToast({
					tone: 'success',
					title: 'Fix command copied',
					detail: check.title
				});
			} catch {
				navStore.pushToast({
					tone: 'warning',
					title: 'Clipboard unavailable'
				});
			}
			return;
		}

		fixingDiagnosticId = check.id;
		try {
			if (check.fixKind === 'switchContextKeel') {
				await handleSetupDockerContextKeel();
			} else if (check.fixKind === 'startEngine') {
				await handleStartOrReconnectEngine();
			}
			await handleRunDiagnostics();
		} finally {
			fixingDiagnosticId = null;
		}
	}

	async function handleAutoCheckUpdatesChange(next: boolean): Promise<void> {
		autoCheckUpdates = next;
		const ok = await persistAppConfig(
			{ autoCheckUpdates: next },
			{
				title: next ? 'Automatic update checks enabled' : 'Automatic update checks disabled',
				detail: next ? 'Checks GitHub Releases at most once every 24h' : undefined
			}
		);
		if (!ok) autoCheckUpdates = !next;
	}

	async function handleIncludePrereleasesChange(next: boolean): Promise<void> {
		includePrereleases = next;
		const ok = await persistAppConfig(
			{ includePrereleases: next },
			{
				title: next ? 'Pre-release update channel enabled' : 'Pre-release update channel disabled'
			}
		);
		if (!ok) includePrereleases = !next;
	}

	async function handleCheckForUpdates(): Promise<void> {
		if (checkingUpdates || installingUpdate) return;
		checkingUpdates = true;
		blockedBuildsCount = 0;
		updateProgress = null;
		try {
			const res = await keelClient.checkForUpdates(true);
			updateResult = res;
			navStore.pushToast({
				tone: res.status === 'available' ? 'info' : 'success',
				title: res.message
			});
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Update check failed',
				detail: normalized.detail ?? normalized.message
			});
		} finally {
			checkingUpdates = false;
		}
	}

	async function handleInstallUpdate(forceCancelBuilds = false): Promise<void> {
		if (installingUpdate) return;
		installingUpdate = true;
		blockedBuildsCount = 0;
		updateProgress = null;

		let unlisten: UnlistenFn | null = null;
		try {
			if (isTauriRuntime()) {
				unlisten = await listen<UpdateProgressEvent>(UPDATER_PROGRESS_EVENT, (event) => {
					updateProgress = event.payload;
				});
			}
			const outcome = await keelClient.installAvailableUpdate(forceCancelBuilds);
			if (outcome.status === 'blockedByActiveBuilds') {
				blockedBuildsCount = outcome.activeBuilds;
				navStore.pushToast({
					tone: 'warning',
					title: 'Builds are currently running',
					detail: outcome.message
				});
			} else if (outcome.status === 'portableOnly') {
				navStore.pushToast({
					tone: 'info',
					title: 'Portable installation',
					detail: outcome.message
				});
			} else if (outcome.status === 'upToDate') {
				navStore.pushToast({
					tone: 'success',
					title: outcome.message
				});
			}
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Update installation aborted',
				detail: normalized.detail ?? normalized.message
			});
		} finally {
			unlisten?.();
			installingUpdate = false;
		}
	}

	async function handleScanDockerDesktopImport(): Promise<void> {
		if (scanningImport || importingDesktop) return;
		scanningImport = true;
		importSummary = null;
		try {
			const inv = await keelClient.inspectDockerDesktopImport();
			importInventory = inv;
			const nextImgs: Record<string, boolean> = {};
			for (const img of inv.images) {
				if (!img.existsInKeel) {
					nextImgs[img.primaryRef] = true;
				}
			}
			const nextVols: Record<string, boolean> = {};
			for (const vol of inv.volumes) {
				if (!vol.existsInKeel) {
					nextVols[vol.name] = true;
				}
			}
			selectedImportImages = nextImgs;
			selectedImportVolumes = nextVols;
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Failed to scan Docker Desktop',
				detail: normalized.detail ?? normalized.message
			});
		} finally {
			scanningImport = false;
		}
	}

	function setAllImportImages(checked: boolean): void {
		if (!importInventory) return;
		const next: Record<string, boolean> = {};
		for (const img of importInventory.images) {
			next[img.primaryRef] = checked;
		}
		selectedImportImages = next;
	}

	function setAllImportVolumes(checked: boolean): void {
		if (!importInventory) return;
		const next: Record<string, boolean> = {};
		for (const vol of importInventory.volumes) {
			next[vol.name] = checked;
		}
		selectedImportVolumes = next;
	}

	async function handleStartDockerDesktopImport(): Promise<void> {
		if (importingDesktop) return;
		const images = selectedImportImageKeys;
		const volumes = selectedImportVolumeKeys;
		if (images.length === 0 && volumes.length === 0) return;

		const importId = `ui-import-${Date.now()}`;
		activeImportId = importId;
		importingDesktop = true;
		importSummary = null;
		importProgress = null;

		let unlisten: UnlistenFn | null = null;
		try {
			if (isTauriRuntime()) {
				unlisten = await listen<DockerDesktopImportProgressEvent>(
					DOCKER_IMPORT_PROGRESS_EVENT,
					(event) => {
						if (event.payload.importId === importId) {
							importProgress = event.payload;
						}
					}
				);
			}
			const summary = await keelClient.startDockerDesktopImport({
				importId,
				images,
				volumes,
				overwriteExistingVolumes,
				ignoreDiskWarning: ignoreImportDiskWarning
			});
			importSummary = summary;
			navStore.pushToast({
				tone: summary.failed > 0 ? 'warning' : summary.cancelled ? 'info' : 'success',
				title: summary.cancelled
					? 'Docker Desktop import cancelled'
					: `Imported ${summary.imagesImported} image(s) and ${summary.volumesImported} volume(s)`,
				detail:
					summary.failed > 0 || summary.skipped > 0
						? `${summary.skipped} skipped · ${summary.failed} failed`
						: `${formatBytes(summary.totalBytesTransferred)} streamed cleanly`
			});
			await handleScanDockerDesktopImport();
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Docker Desktop import failed',
				detail: normalized.detail ?? normalized.message
			});
		} finally {
			unlisten?.();
			importingDesktop = false;
			activeImportId = null;
		}
	}

	async function handleCancelDockerDesktopImport(): Promise<void> {
		if (!activeImportId) return;
		try {
			await keelClient.cancelDockerDesktopImport(activeImportId);
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'warning',
				title: 'Failed to send import cancellation',
				detail: normalized.detail ?? normalized.message
			});
		}
	}

	async function handleCliShimChange(next: boolean): Promise<void> {
		const prev = !next;
		if (!isTauriRuntime()) {
			navStore.pushToast({
				tone: 'success',
				title: next ? 'Enabled Windows docker CLI & pipe alias' : 'Disabled Windows docker CLI shim'
			});
			return;
		}

		togglingShim = true;
		try {
			await keelClient.setCliShimEnabled(next);
			await persistAppConfig(
				{ cliShimEnabled: next },
				{
					title: next ? 'Enabled Windows docker CLI & pipe alias' : 'Disabled Windows docker CLI shim',
					detail: next
						? 'docker and docker-compose shims are active on user PATH.'
						: 'CLI shims removed from user PATH.'
				}
			);
		} catch (err: unknown) {
			cliShimEnabled = prev;
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Failed to toggle CLI shim',
				detail: normalized.detail ?? normalized.message
			});
		} finally {
			togglingShim = false;
		}
	}

	async function loadEnginePackages(): Promise<void> {
		// Reading versions starts the distro, so leave a sleeping engine alone.
		if (!isTauriRuntime() || engineStatus?.wslDistro !== 'keel-wsl' || !engineStatus.connected) {
			return;
		}
		enginePackages = await keelClient.getEnginePackageVersions().catch(() => null);
	}

	async function handleUpgradeEnginePackages(): Promise<void> {
		if (upgradingEngine) return;
		const accepted = await navStore.confirm({
			title: 'Update engine packages?',
			message:
				'Updates Alpine, Docker Engine, containerd and runc inside keel-wsl, then restarts the engine. Running containers stop briefly and are started again. Images, volumes and containers are kept.',
			confirmLabel: 'Update & Restart Engine',
			cancelLabel: 'Cancel',
			danger: false
		});
		if (!accepted) return;

		upgradingEngine = true;
		try {
			enginePackages = await keelClient.upgradeEnginePackages();
			await engineStore.refresh();
			navStore.pushToast({
				tone: 'success',
				title: 'Engine packages updated',
				detail: `Docker ${enginePackages.docker} on Alpine ${enginePackages.alpine}.`
			});
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Engine update failed',
				detail: normalized.detail ?? normalized.message
			});
		} finally {
			upgradingEngine = false;
		}
	}

	async function runCompactVhdx(forceShutdownOtherDistros: boolean): Promise<boolean> {
		if (!isTauriRuntime()) {
			await new Promise((resolve) => setTimeout(resolve, 450));
			const reclaimed = 312 * 1024 * 1024;
			engineStore.reduceReclaimableBytes(reclaimed);
			navStore.pushToast({
				tone: 'success',
				title: 'Compacted ext4.vhdx · Reclaimed 312 MB on Windows NTFS'
			});
			return true;
		}

		try {
			const result = await keelClient.compactKeelVhdx(forceShutdownOtherDistros);
			if (wslStatus) {
				wslStatus = { ...wslStatus, vhdxSizeBytes: result.afterBytes };
			}
			void engineStore.refresh();
			navStore.pushToast({
				tone: 'success',
				title: `Compacted ext4.vhdx · Reclaimed ${formatReclaimedSpace(result.reclaimedBytes)} on Windows NTFS`,
				detail: `${formatBytes(result.beforeBytes)} → ${formatBytes(result.afterBytes)} in ${(result.durationMs / 1000).toFixed(1)}s.`
			});
			return true;
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			if (!forceShutdownOtherDistros && normalized.code === 'WSL_OTHER_DISTROS_RUNNING') {
				const distros = normalized.detail ?? 'other running distro(s)';
				const forceAccepted = await navStore.confirm({
					title: 'Other WSL2 distros are running',
					message: `Compacting ext4.vhdx requires wsl --shutdown, which will also stop: ${distros}. Save work inside those distros before continuing.`,
					confirmLabel: 'Force Shutdown & Compact',
					cancelLabel: 'Cancel',
					danger: true
				});
				if (!forceAccepted) {
					navStore.pushToast({
						tone: 'info',
						title: 'VHDX compaction cancelled',
						detail: `Left running WSL2 distro(s) untouched: ${distros}.`
					});
					return false;
				}
				return runCompactVhdx(true);
			}

			if (
				normalized.code === 'VHDX_ALREADY_SPARSE' ||
				normalized.code === 'VHDX_ELEVATION_CANCELLED'
			) {
				navStore.pushToast({
					tone: 'info',
					title:
						normalized.code === 'VHDX_ALREADY_SPARSE'
							? 'Nothing to compact'
							: 'VHDX compaction cancelled',
					detail: normalized.message
				});
				return false;
			}

			navStore.pushToast({
				tone: 'danger',
				title: 'VHDX compaction failed',
				detail: normalized.detail ?? normalized.message
			});
			return false;
		}
	}

	async function handleCompactVhdx(): Promise<void> {
		if (compactingVhdx) return;
		const accepted = await navStore.confirm({
			title: 'Compact WSL2 VHDX?',
			message:
				'Temporarily stops the keel-wsl distro to reclaim unused blocks from ext4.vhdx. Running containers will briefly pause.',
			confirmLabel: 'Compact VHDX',
			cancelLabel: 'Cancel',
			danger: false
		});
		if (!accepted) return;

		compactingVhdx = true;
		try {
			await runCompactVhdx(false);
		} finally {
			compactingVhdx = false;
		}
	}

	function handleOnboardingComplete(status: WslStatus): void {
		wslStatus = status;
		wslMemory = String(status.memoryLimitGb);
		wslSwapGb = status.swapGb ?? 2;
		autoMemoryReclaim = status.autoMemoryReclaim;
		sparseVhd = status.sparseVhd;
		dnsTunnelingAndProxy = Boolean(status.dnsTunneling && status.autoProxy);
		guiApplications = status.guiApplications ?? false;
		cliShimEnabled = status.cliShimInstalled;
		engineStore.setWslMemoryLimitGb(status.memoryLimitGb);
		void engineStore.refresh();
		navStore.pushToast({
			tone: 'success',
			title: `${status.distroName} provisioned`,
			detail: `WSL2 configured with ${status.memoryLimitGb} GB limit.`
		});
	}

	function openRegistryLogin(prefillHost = ''): void {
		registryInitialHost = prefillHost;
		registryModalOpen = true;
	}

	async function handleRegistryLogin(input: RegistryLoginInput): Promise<void> {
		const saved = await buildsNetworksStore.loginRegistry(input);
		if (saved) {
			registryModalOpen = false;
		}
	}

	async function handleRegistryLogout(profile: RegistryProfile): Promise<void> {
		const accepted = await navStore.confirm({
			title: `Sign out of ${profile.label}?`,
			message: `Remove stored credentials for ${profile.username} (${profile.serverAddress}) from Windows Credential Manager?`,
			confirmLabel: 'Sign Out',
			cancelLabel: 'Cancel',
			danger: true
		});
		if (!accepted) return;
		await buildsNetworksStore.logoutRegistry(profile);
	}

	const REGISTRY_HOST_PATTERN = /^[a-zA-Z0-9._-]+(?::[0-9]{1,5})?$/;

	function handleAddInsecureRegistry(): void {
		const candidate = newInsecureHost.trim().toLowerCase();
		if (!candidate) return;
		if (
			candidate.includes('..') ||
			!REGISTRY_HOST_PATTERN.test(candidate)
		) {
			daemonValidationError =
				'Invalid registry host. Use host or IPv4 with optional port (e.g. 192.168.1.50:5000).';
			return;
		}
		daemonValidationError = null;
		if (!daemonConfig.insecureRegistries.includes(candidate)) {
			daemonConfig = {
				...daemonConfig,
				insecureRegistries: [...daemonConfig.insecureRegistries, candidate]
			};
			daemonConfigDirty = true;
		}
		newInsecureHost = '';
	}

	function handleRemoveInsecureRegistry(host: string): void {
		daemonConfig = {
			...daemonConfig,
			insecureRegistries: daemonConfig.insecureRegistries.filter((item) => item !== host)
		};
		daemonConfigDirty = true;
	}

	function handleAddRegistryMirror(): void {
		const candidate = newMirrorUrl.trim().replace(/\/+$/, '');
		if (!candidate) return;
		if (!/^https?:\/\/[^\s]+$/i.test(candidate) || candidate.includes('..')) {
			daemonValidationError =
				'Invalid mirror URL. Must start with https:// or http:// (e.g. https://mirror.gcr.io).';
			return;
		}
		daemonValidationError = null;
		if (!daemonConfig.registryMirrors.includes(candidate)) {
			daemonConfig = {
				...daemonConfig,
				registryMirrors: [...daemonConfig.registryMirrors, candidate]
			};
			daemonConfigDirty = true;
		}
		newMirrorUrl = '';
	}

	function handleRemoveRegistryMirror(url: string): void {
		daemonConfig = {
			...daemonConfig,
			registryMirrors: daemonConfig.registryMirrors.filter((item) => item !== url)
		};
		daemonConfigDirty = true;
	}

	async function handleSaveDaemonConfig(restartDaemon: boolean): Promise<void> {
		if (savingDaemonConfig) return;
		const keepStorageGb = daemonConfig.buildkitGcKeepStorageGb ?? 6;
		if (
			!Number.isInteger(keepStorageGb) ||
			keepStorageGb < BUILDKIT_GC_MIN_GB ||
			keepStorageGb > BUILDKIT_GC_MAX_GB
		) {
			daemonValidationError = `BuildKit GC retention must be an integer between ${BUILDKIT_GC_MIN_GB} and ${BUILDKIT_GC_MAX_GB} GB.`;
			return;
		}
		if (restartDaemon) {
			const accepted = await navStore.confirm({
				title: 'Apply daemon.json & reload dockerd?',
				message:
					'Updates /etc/docker/daemon.json inside keel-wsl (preserving storage-driver, log-opts, and buildkit gc) and reloads dockerd so registry changes take effect immediately.',
				confirmLabel: 'Apply & Reload',
				cancelLabel: 'Cancel'
			});
			if (!accepted) return;
		}

		if (!isTauriRuntime()) {
			daemonConfigDirty = false;
			navStore.pushToast({
				tone: 'success',
				title: restartDaemon
					? 'Saved daemon.json & reloaded dockerd (preview)'
					: 'Saved daemon.json (preview)',
				detail: `${daemonConfig.insecureRegistries.length} insecure registr${daemonConfig.insecureRegistries.length === 1 ? 'y' : 'ies'}, ${daemonConfig.registryMirrors.length} mirror(s).`
			});
			return;
		}

		savingDaemonConfig = true;
		daemonValidationError = null;
		try {
			const updated = await keelClient.updateDockerDaemonConfig({
				insecureRegistries: daemonConfig.insecureRegistries,
				registryMirrors: daemonConfig.registryMirrors,
				restartDaemon,
				buildkitGcEnabled: daemonConfig.buildkitGcEnabled,
				buildkitGcKeepStorageGb: keepStorageGb
			});
			daemonConfig = updated;
			daemonConfigDirty = false;
			if (restartDaemon) {
				await engineStore.refresh();
			}
			navStore.pushToast({
				tone: 'success',
				title: restartDaemon ? 'Docker daemon reloaded' : 'Saved /etc/docker/daemon.json',
				detail: restartDaemon
					? 'Local registry settings are now active.'
					: 'Reload dockerd when ready to activate changes.'
			});
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			daemonValidationError = normalized.detail
				? `${normalized.message} (${normalized.detail})`
				: normalized.message;
			navStore.pushToast({
				tone: 'danger',
				title: 'Failed to update daemon.json',
				detail: normalized.message
			});
		} finally {
			savingDaemonConfig = false;
		}
	}

	async function handleCaCertFileSelect(event: Event): Promise<void> {
		const input = event.currentTarget as HTMLInputElement;
		const file = input.files?.[0];
		if (!file) return;
		if (file.size > 64 * 1024) {
			caValidationError = 'Certificate file exceeds maximum allowed size (64 KiB).';
			input.value = '';
			return;
		}
		caValidationError = null;
		caCertFileName = file.name;
		caCertPem = await file.text();
		input.value = '';
	}

	async function handleUploadCaCert(): Promise<void> {
		if (uploadingCaCert) return;
		const host = caCertHost.trim().toLowerCase();
		const pem = caCertPem.trim();
		if (!host || host.includes('..') || !REGISTRY_HOST_PATTERN.test(host)) {
			caValidationError = 'Enter a valid registry host (e.g. registry.office.local:5000).';
			return;
		}
		if (!pem.includes('-----BEGIN CERTIFICATE-----') || !pem.includes('-----END CERTIFICATE-----')) {
			caValidationError = 'Certificate must be a valid PEM-encoded X.509 certificate (.crt / .pem).';
			return;
		}

		caValidationError = null;
		if (!isTauriRuntime()) {
			if (!daemonConfig.customCaHosts.includes(host)) {
				daemonConfig = {
					...daemonConfig,
					customCaHosts: [...daemonConfig.customCaHosts, host].sort()
				};
			}
			caCertHost = '';
			caCertPem = '';
			caCertFileName = '';
			navStore.pushToast({
				tone: 'success',
				title: `Installed CA certificate for ${host} (preview)`,
				detail: `/etc/docker/certs.d/${host}/ca.crt`
			});
			return;
		}

		uploadingCaCert = true;
		try {
			daemonConfig = await keelClient.uploadRegistryCaCert(host, pem);
			caCertHost = '';
			caCertPem = '';
			caCertFileName = '';
			navStore.pushToast({
				tone: 'success',
				title: `Installed CA certificate for ${host}`,
				detail: `/etc/docker/certs.d/${host}/ca.crt`
			});
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			caValidationError = normalized.message;
			navStore.pushToast({
				tone: 'danger',
				title: 'Failed to install CA certificate',
				detail: normalized.message
			});
		} finally {
			uploadingCaCert = false;
		}
	}

	async function handleDeleteCaCert(host: string): Promise<void> {
		const accepted = await navStore.confirm({
			title: `Remove CA certificate for ${host}?`,
			message: `Deletes /etc/docker/certs.d/${host}/ca.crt inside keel-wsl.`,
			confirmLabel: 'Remove CA Cert',
			cancelLabel: 'Cancel',
			danger: true
		});
		if (!accepted) return;

		if (!isTauriRuntime()) {
			daemonConfig = {
				...daemonConfig,
				customCaHosts: daemonConfig.customCaHosts.filter((item) => item !== host)
			};
			navStore.pushToast({
				tone: 'success',
				title: `Removed CA certificate for ${host} (preview)`
			});
			return;
		}

		try {
			daemonConfig = await keelClient.deleteRegistryCaCert(host);
			navStore.pushToast({
				tone: 'success',
				title: `Removed CA certificate for ${host}`
			});
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Failed to remove CA certificate',
				detail: normalized.message
			});
		}
	}
</script>

<PageHeader title="Settings" description="Theme, tray behavior, WSL2 limits, and registries." />

<div class="k-vscroll min-h-0 flex-1 overflow-y-auto px-6 py-7 md:px-10">
	<div class="w-full space-y-7">
		<!-- Appearance -->
		<section class="space-y-3">
			<h2 class="text-[13px] font-bold">Appearance</h2>
			<div class="k-card flex flex-wrap items-center justify-between gap-4 px-5 py-4">
				<div class="flex items-center gap-3.5">
					<div class="flex h-8 w-8 shrink-0 items-center justify-center rounded-[8px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] text-[var(--k-muted)]">
						<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9">
							<circle cx="12" cy="12" r="4" />
							<path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41" />
						</svg>
					</div>
					<div>
						<div class="text-[13.5px] font-semibold">Theme</div>
						<div class="text-[12px] text-[var(--k-muted)]">Light, dark, or match Windows theme.</div>
					</div>
				</div>
				<SegmentedControl
					options={themeOptions}
					value={themeValue}
					ariaLabel="Theme preference"
					onchange={(next) => void handleThemeChange(next)}
				/>
			</div>
		</section>

		<!-- Startup -->
		<section class="space-y-3">
			<h2 class="text-[13px] font-bold">Startup</h2>
			<div class="k-card divide-y divide-[var(--k-border)] overflow-hidden">
				<div class="flex items-center justify-between gap-4 px-5 py-4">
					<div class="flex items-center gap-3.5">
						<div class="flex h-8 w-8 shrink-0 items-center justify-center rounded-[8px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] text-[var(--k-muted)]">
							<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8">
								<rect x="3" y="4" width="18" height="16" rx="2" />
								<path d="M3 14h18" />
							</svg>
						</div>
						<div>
							<div class="text-[13.5px] font-semibold">Minimize to system tray</div>
							<div class="text-[12px] text-[var(--k-muted)]">
								Close window to tray (&lt; 15 MB idle RAM).
							</div>
						</div>
					</div>
					<ToggleSwitch
						bind:checked={minimizeToTray}
						disabled={savingConfig}
						ariaLabel="Minimize to system tray"
						onchange={(next) => void handleMinimizeToTrayChange(next)}
					/>
				</div>

				<div class="flex items-center justify-between gap-4 px-5 py-4">
					<div class="flex items-center gap-3.5">
						<div class="flex h-8 w-8 shrink-0 items-center justify-center rounded-[8px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] text-[var(--k-muted)]">
							<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8">
								<path d="M13 2L3 14h9l-1 8 10-12h-9l1-8z" />
							</svg>
						</div>
						<div>
							<div class="text-[13.5px] font-semibold">Destroy WebView on Tray Minimize</div>
							<div class="text-[12px] text-[var(--k-muted)]">
								Tear down WebView2 on close-to-tray (&lt; 15 MB idle RAM) and recreate cleanly on reopen.
							</div>
						</div>
					</div>
					<ToggleSwitch
						bind:checked={destroyWebviewOnTray}
						disabled={savingConfig || !minimizeToTray}
						ariaLabel="Destroy WebView on Tray Minimize"
						onchange={(next) => void handleDestroyWebviewOnTrayChange(next)}
					/>
				</div>

				<div class="flex items-center justify-between gap-4 px-5 py-4">
					<div class="flex items-center gap-3.5">
						<div class="flex h-8 w-8 shrink-0 items-center justify-center rounded-[8px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] text-[var(--k-muted)]">
							<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8">
								<path d="M18.36 6.64a9 9 0 1 1-12.73 0" />
								<line x1="12" y1="2" x2="12" y2="12" />
							</svg>
						</div>
						<div>
							<div class="text-[13.5px] font-semibold">Launch Keel at login</div>
							<div class="text-[12px] text-[var(--k-muted)]">
								Start automatically when signing in to Windows.
							</div>
						</div>
					</div>
					<ToggleSwitch
						bind:checked={launchAtLogin}
						disabled={savingConfig}
						ariaLabel="Launch Keel at login"
						onchange={(next) => void handleLaunchAtLoginChange(next)}
					/>
				</div>
			</div>
		</section>

		<!-- Docker Engine & WSL2 -->
		<section class="space-y-3">
			<h2 class="text-[13px] font-bold">Docker Engine &amp; WSL2</h2>
			<div class="k-card divide-y divide-[var(--k-border)] overflow-hidden text-[13px]">
				<div class="flex flex-wrap items-center justify-between gap-4 px-5 py-4">
					<div>
						<div class="font-semibold">Engine Isolation Mode</div>
						<div class="mt-0.5 text-[12px] text-[var(--k-muted)]">
							{#if engineMode === 'keel-isolated'}
								Strictly isolated Alpine <span class="font-keel-code text-[11.5px]">keel-wsl</span> via
								<span class="font-keel-code text-[11.5px]">socat</span>. Never touches Docker Desktop or Ubuntu.
							{:else}
								Auto-detects Docker Desktop pipes, local <span class="font-keel-code text-[11.5px]">DOCKER_HOST</span>, or WSL2 distros.
							{/if}
						</div>
					</div>
					<SegmentedControl
						options={engineModeOptions}
						value={engineMode}
						ariaLabel="Engine Isolation Mode"
						onchange={(next) => void handleEngineModeChange(next)}
					/>
				</div>

				<div class="flex flex-wrap items-center justify-between gap-4 px-5 py-4">
					<div>
						<div class="font-semibold">Connection Endpoint</div>
						<div class="font-keel-code mt-0.5 text-[12px] text-[var(--k-muted)]">
							{activeEndpointLabel} &middot; {engineStore.engineOnline
								? 'Connected'
								: engineStore.engineState === 'sleeping'
									? 'Sleeping (CLI pipe open)'
									: engineStore.engineState === 'waking'
										? 'Waking...'
										: 'Offline'}
							{#if engineStatus?.wslDistro}
								&middot; wsl://{engineStatus.wslDistro}
							{/if}
						</div>
					</div>
					<div class="flex flex-wrap items-center gap-2">
						{#if engineStore.engineOnline}
							{#if isTauriRuntime()}
								<button
									type="button"
									disabled={sleepingEngine || stoppingEngine}
									onclick={() => void handleSleepEngine()}
									class="k-btn btn-calm h-8 px-3 text-[12px]"
								>
									{sleepingEngine ? 'Sleeping...' : 'Sleep'}
								</button>
								<button
									type="button"
									disabled={stoppingEngine || sleepingEngine}
									onclick={() => void handleStopEngine()}
									class="k-btn btn-danger h-8 px-3 text-[12px]"
								>
									{stoppingEngine ? 'Stopping...' : 'Stop Engine & CLI'}
								</button>
							{:else}
								<button
									type="button"
									onclick={() => engineStore.simulateOffline()}
									class="k-btn btn-calm h-8 px-3 text-[12px]"
								>
									Simulate Offline
								</button>
							{/if}
						{:else if engineStore.engineState === 'sleeping'}
							<button
								type="button"
								disabled={startingEngine || engineStore.reconnecting}
								onclick={() => void handleStartOrReconnectEngine()}
								class="k-btn btn-calm h-8 px-3 text-[12px]"
							>
								{startingEngine ? 'Waking...' : 'Wake Engine'}
							</button>
							<button
								type="button"
								disabled={stoppingEngine}
								onclick={() => void handleStopEngine()}
								class="k-btn btn-danger h-8 px-3 text-[12px]"
							>
								{stoppingEngine ? 'Stopping...' : 'Stop Engine & CLI'}
							</button>
						{:else}
							<button
								type="button"
								disabled={startingEngine || engineStore.reconnecting}
								onclick={() => void handleStartOrReconnectEngine()}
								class="k-btn btn-calm h-8 px-3 text-[12px]"
							>
								{startingEngine ? 'Starting...' : 'Start Engine'}
							</button>
						{/if}
						<button
							type="button"
							disabled={startingEngine || engineStore.reconnecting}
							onclick={() => void handleStartOrReconnectEngine()}
							class="k-btn btn-primary h-8 px-3 text-[12px]"
						>
							{startingEngine || engineStore.reconnecting ? 'Connecting...' : 'Reconnect'}
						</button>
					</div>
				</div>

				<div class="flex flex-wrap items-center justify-between gap-4 px-5 py-3.5">
					<div>
						<div class="font-medium">WSL2 Memory Limit</div>
						<div class="font-keel-code mt-0.5 text-[11.5px] text-[var(--k-muted)]">
							memory={wslMemory}GB &middot; autoMemoryReclaim={autoMemoryReclaim} (.wslconfig)
						</div>
					</div>
					<div class="inline-flex h-8 items-center overflow-hidden rounded-[7px] border border-[var(--k-border)] bg-[var(--k-surface-sub)]">
						<CustomDropdown
							variant="inline"
							align="right"
							options={memoryOptions}
							bind:value={wslMemory}
							disabled={savingConfig || savingWsl}
							ariaLabel="WSL2 Memory Limit"
							onchange={(val) => void handleWslMemoryChange(val)}
						/>
					</div>
				</div>

				{#if lowWslMemoryGuardrail}
					<div class="flex flex-wrap items-center justify-between gap-3 bg-[var(--k-warning-soft)] px-5 py-3 text-[12px] text-[var(--k-warning)]">
						<span>
							Current <strong>{wslMemory} GB</strong> cap risks OOM failures (exit 137/134) during Node/TypeScript Docker builds. Recommended ceiling is <strong>{wslStatus?.recommended?.memoryLimitGb ?? 4} GB</strong> (idle RAM stays low via <span class="font-keel-code">autoMemoryReclaim={wslStatus?.recommended?.autoMemoryReclaim ?? 'dropcache'}</span>).
						</span>
						<button
							type="button"
							disabled={savingConfig || savingWsl}
							onclick={() => void handleWslMemoryChange(String(wslStatus?.recommended?.memoryLimitGb ?? 4))}
							class="k-btn btn-calm h-7 px-3 text-[11.5px]"
						>
							Raise to {wslStatus?.recommended?.memoryLimitGb ?? 4} GB
						</button>
					</div>
				{/if}

				<div class="flex flex-wrap items-center justify-between gap-4 px-5 py-3.5">
					<div>
						<div class="font-medium">Auto-Idle Engine Sleep</div>
						<div class="mt-0.5 text-[12px] text-[var(--k-muted)]">
							Automatically stop <span class="font-keel-code text-[11.5px]">keel-wsl</span> when 0 containers &amp; 0 CLI sessions are active.
						</div>
					</div>
					<div class="inline-flex h-8 items-center overflow-hidden rounded-[7px] border border-[var(--k-border)] bg-[var(--k-surface-sub)]">
						<CustomDropdown
							variant="inline"
							align="right"
							options={idleSleepOptions}
							bind:value={idleSleepOption}
							disabled={savingConfig}
							ariaLabel="Auto-Idle Engine Sleep"
							onchange={(val) => void handleIdleSleepChange(val)}
						/>
					</div>
				</div>

				<div class="flex flex-wrap items-center justify-between gap-4 px-5 py-3.5">
					<div>
						<div class="font-medium">Zero-Collision CLI Context</div>
						<div class="font-keel-code mt-0.5 text-[11.5px] text-[var(--k-muted)]">
							docker context keel &rarr; npipe:////./pipe/keel_docker_engine
						</div>
					</div>
					<button
						type="button"
						disabled={configuringContext}
						onclick={() => void handleSetupDockerContextKeel()}
						class="k-btn btn-calm h-8 px-3 text-[12px]"
					>
						{configuringContext ? 'Configuring...' : 'Configure docker context keel'}
					</button>
				</div>

				{#if enginePackages}
					<div class="flex flex-wrap items-center justify-between gap-4 px-5 py-3.5">
						<div>
							<div class="font-medium">Engine Packages</div>
							<div class="font-keel-code mt-0.5 text-[11.5px] text-[var(--k-muted)]">
								Docker {enginePackages.docker} &middot; containerd {enginePackages.containerd}
								&middot; runc {enginePackages.runc} &middot; Alpine {enginePackages.alpine}
							</div>
						</div>
						<button
							type="button"
							disabled={upgradingEngine}
							onclick={() => void handleUpgradeEnginePackages()}
							class="k-btn {enginePackages.updateAvailable
								? 'btn-primary'
								: 'btn-calm'} h-8 px-3 text-[12px]"
						>
							{upgradingEngine
								? 'Updating...'
								: enginePackages.updateAvailable
									? 'Update Engine'
									: 'Check for Fixes'}
						</button>
					</div>
				{/if}

				<div class="flex flex-wrap items-center justify-between gap-4 px-5 py-3.5">
					<div>
						<div class="font-medium">Disk Compaction</div>
						<div class="font-keel-code mt-0.5 text-[11.5px] text-[var(--k-muted)]">
							sparseVhd=true (ext4.vhdx)
						</div>
					</div>
					<button
						type="button"
						disabled={compactingVhdx}
						onclick={() => void handleCompactVhdx()}
						class="k-btn btn-calm h-8 px-3 text-[12px]"
					>
						{compactingVhdx ? 'Compacting...' : 'Compact VHDX'}
					</button>
				</div>

				<div class="flex items-center justify-between gap-4 px-5 py-4">
					<div>
						<div class="font-semibold">Docker CLI &amp; Pipe Shim</div>
						<div class="mt-0.5 text-[12px] text-[var(--k-muted)]">
							Expose <span class="font-keel-code text-[11.5px]">//./pipe/docker_engine</span> and
							<span class="font-keel-code text-[11.5px]">docker</span> in Windows PATH.
						</div>
					</div>
					<ToggleSwitch
						bind:checked={cliShimEnabled}
						disabled={togglingShim || savingConfig}
						ariaLabel="Docker CLI and Pipe Shim"
						onchange={(next) => void handleCliShimChange(next)}
					/>
				</div>
			</div>
		</section>

		<!-- Container Registries -->
		<section bind:this={registriesSectionEl} class="space-y-3">
			<div class="flex items-center justify-between">
				<h2 class="text-[13px] font-bold">Container Registries</h2>
				<button
					type="button"
					onclick={() => openRegistryLogin('')}
					class="k-btn btn-calm h-7 px-3 text-[11.5px]"
				>
					+ Sign In to Registry
				</button>
			</div>
			<div class="k-card divide-y divide-[var(--k-border)] overflow-hidden text-[13px]">
				{#if (!buildsNetworksStore.hasLoadedRegistries || buildsNetworksStore.loadingRegistries) && buildsNetworksStore.registries.length === 0}
					<SkeletonRows variant="list" rows={2} />
				{:else if buildsNetworksStore.registries.length === 0}
					<div class="px-5 py-4 text-[12px] text-[var(--k-muted)]">
						No private container registries configured yet.
					</div>
				{:else}
					{#each buildsNetworksStore.registries as profile (profile.id)}
						{@const isSignedIn = profile.hasStoredSecret && Boolean(profile.username)}
						<div class="flex flex-wrap items-center justify-between gap-3 px-5 py-3.5">
							<div>
								<div class="flex items-center gap-2">
									<span class="font-semibold">{profile.label}</span>
									<span class="font-keel-code text-[11.5px] text-[var(--k-muted)]">
										{profile.serverAddress}
									</span>
								</div>
								<div class="mt-0.5 text-[12px] text-[var(--k-muted)]">
									{#if isSignedIn}
										Signed in as <span class="font-medium text-[var(--k-text)]">{profile.username}</span> (WinCred)
									{:else}
										Public pulls only
									{/if}
								</div>
							</div>
							{#if isSignedIn}
								<button
									type="button"
									onclick={() => void handleRegistryLogout(profile)}
									class="k-btn btn-calm h-8 px-3 text-[12px]"
								>
									Sign Out
								</button>
							{:else}
								<button
									type="button"
									onclick={() => openRegistryLogin(profile.serverAddress)}
									class="k-btn btn-primary h-8 px-3 text-[12px]"
								>
									Sign In
								</button>
							{/if}
						</div>
					{/each}
				{/if}
			</div>
		</section>

		<!-- Docker Daemon & Local Registries -->
		<section bind:this={daemonSectionEl} id="daemon-registries-section" class="space-y-3">
			<div class="flex flex-wrap items-center justify-between gap-2">
				<div>
					<h2 class="text-[13px] font-bold">Docker Daemon &amp; Local Registries</h2>
					<p class="mt-0.5 text-[11.5px] text-[var(--k-muted)]">
						Configure HTTP LAN registries (<span class="font-keel-code">insecure-registries</span>),
						mirrors, and self-signed CA certificates in <span class="font-keel-code">keel-wsl</span>.
					</p>
				</div>
				<button
					type="button"
					disabled={savingDaemonConfig || loadingDaemonConfig}
					onclick={() => void handleSaveDaemonConfig(true)}
					class="k-btn btn-primary h-8 px-3 text-[12px]"
				>
					{savingDaemonConfig
						? 'Applying...'
						: daemonConfigDirty
							? 'Apply & Reload dockerd'
							: 'Reload dockerd'}
				</button>
			</div>

			<div class="k-card divide-y divide-[var(--k-border)] overflow-hidden text-[13px]">
				{#if daemonValidationError}
					<div
						role="alert"
						class="bg-[var(--k-danger-bg)] px-5 py-2.5 text-[12px] text-[var(--k-danger)]"
					>
						{daemonValidationError}
					</div>
				{/if}

				<!-- BuildKit Cache Auto-GC -->
				<div class="flex flex-wrap items-center justify-between gap-4 px-5 py-4">
					<div>
						<div class="font-semibold">BuildKit Cache Auto-GC</div>
						<div class="mt-0.5 text-[12px] text-[var(--k-muted)]">
							Cap persistent layer cache retention in <span class="font-keel-code text-[11.5px]">builder.gc</span> so builds stay fast without bloating <span class="font-keel-code text-[11.5px]">ext4.vhdx</span>.
						</div>
					</div>
					<div class="flex items-center gap-2.5">
						{#if daemonConfig.buildkitGcEnabled}
							<div class="inline-flex h-8 items-center overflow-hidden rounded-[7px] border border-[var(--k-border)] bg-[var(--k-surface-sub)]">
								<CustomDropdown
									variant="inline"
									align="right"
									options={gcKeepDropdownOptions}
									value={gcKeepSelection}
									disabled={savingDaemonConfig}
									ariaLabel="BuildKit GC Keep Storage"
									onchange={(val) => {
										daemonConfig = {
											...daemonConfig,
											buildkitGcKeepStorageGb: Number(val)
										};
										daemonConfigDirty = true;
									}}
								/>
							</div>
						{/if}
						<ToggleSwitch
							checked={daemonConfig.buildkitGcEnabled}
							disabled={savingDaemonConfig}
							ariaLabel="BuildKit Cache Auto-GC"
							onchange={(next) => {
								daemonConfig = {
									...daemonConfig,
									buildkitGcEnabled: next,
									buildkitGcKeepStorageGb: daemonConfig.buildkitGcKeepStorageGb ?? 6
								};
								daemonConfigDirty = true;
							}}
						/>
					</div>
				</div>

				<!-- Insecure Registries -->
				<div class="space-y-3 px-5 py-4">
					<div>
						<div class="font-semibold">Insecure Registries (HTTP / LAN)</div>
						<div class="mt-0.5 text-[12px] text-[var(--k-muted)]">
							Allow pushing/pulling over plain HTTP (e.g. <span class="font-keel-code text-[11.5px]">192.168.1.50:5000</span>).
						</div>
					</div>
					<div class="flex flex-wrap items-center gap-2">
						<input
							type="text"
							bind:value={newInsecureHost}
							placeholder="192.168.1.50:5000"
							aria-label="Insecure registry host"
							onkeydown={(e) => {
								if (e.key === 'Enter') {
									e.preventDefault();
									handleAddInsecureRegistry();
								}
							}}
							class="font-keel-code min-w-[220px] flex-1 rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[12px] text-[var(--k-text-primary)] outline-none focus:border-[var(--k-text)]"
						/>
						<button
							type="button"
							onclick={handleAddInsecureRegistry}
							class="k-btn btn-calm h-8 px-3 text-[12px]"
						>
							+ Add Host
						</button>
					</div>
					{#if daemonConfig.insecureRegistries.length > 0}
						<div class="flex flex-wrap gap-1.5">
							{#each daemonConfig.insecureRegistries as host (host)}
								<span
									class="font-keel-code inline-flex items-center gap-1.5 rounded-[6px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-2.5 py-1 text-[11.5px]"
								>
									<span>{host}</span>
									<button
										type="button"
										aria-label="Remove insecure registry {host}"
										onclick={() => handleRemoveInsecureRegistry(host)}
										class="text-[var(--k-muted)] hover:text-[var(--k-danger)]"
									>
										&times;
									</button>
								</span>
							{/each}
						</div>
					{:else}
						<div class="text-[12px] text-[var(--k-muted)]">No insecure registries configured.</div>
					{/if}
				</div>

				<!-- Registry Mirrors -->
				<div class="space-y-3 px-5 py-4">
					<div>
						<div class="font-semibold">Registry Mirrors</div>
						<div class="mt-0.5 text-[12px] text-[var(--k-muted)]">
							Pull-through cache mirrors configured in <span class="font-keel-code text-[11.5px]">/etc/docker/daemon.json</span>.
						</div>
					</div>
					<div class="flex flex-wrap items-center gap-2">
						<input
							type="text"
							bind:value={newMirrorUrl}
							placeholder="https://mirror.gcr.io"
							aria-label="Registry mirror URL"
							onkeydown={(e) => {
								if (e.key === 'Enter') {
									e.preventDefault();
									handleAddRegistryMirror();
								}
							}}
							class="font-keel-code min-w-[220px] flex-1 rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[12px] text-[var(--k-text-primary)] outline-none focus:border-[var(--k-text)]"
						/>
						<button
							type="button"
							onclick={handleAddRegistryMirror}
							class="k-btn btn-calm h-8 px-3 text-[12px]"
						>
							+ Add Mirror
						</button>
					</div>
					{#if daemonConfig.registryMirrors.length > 0}
						<div class="flex flex-wrap gap-1.5">
							{#each daemonConfig.registryMirrors as mirror (mirror)}
								<span
									class="font-keel-code inline-flex items-center gap-1.5 rounded-[6px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-2.5 py-1 text-[11.5px]"
								>
									<span>{mirror}</span>
									<button
										type="button"
										aria-label="Remove registry mirror {mirror}"
										onclick={() => handleRemoveRegistryMirror(mirror)}
										class="text-[var(--k-muted)] hover:text-[var(--k-danger)]"
									>
										&times;
									</button>
								</span>
							{/each}
						</div>
					{:else}
						<div class="text-[12px] text-[var(--k-muted)]">No registry mirrors configured.</div>
					{/if}
				</div>

				<!-- Custom CA Certificates -->
				<div class="space-y-3 px-5 py-4">
					<div>
						<div class="font-semibold">Custom Registry CA Certificates</div>
						<div class="mt-0.5 text-[12px] text-[var(--k-muted)]">
							Install PEM-encoded <span class="font-keel-code text-[11.5px]">.crt</span>/<span class="font-keel-code text-[11.5px]">.pem</span>
							into <span class="font-keel-code text-[11.5px]">/etc/docker/certs.d/&lt;host&gt;/ca.crt</span> (max 64 KiB).
						</div>
					</div>
					{#if caValidationError}
						<div
							role="alert"
							class="rounded-[7px] border border-[var(--k-danger-border)] bg-[var(--k-danger-bg)] px-3 py-2 text-[12px] text-[var(--k-danger)]"
						>
							{caValidationError}
						</div>
					{/if}
					<div class="grid grid-cols-1 gap-2 sm:grid-cols-[1fr_auto_auto]">
						<input
							type="text"
							bind:value={caCertHost}
							placeholder="registry.office.local:5000"
							aria-label="Custom CA registry host"
							class="font-keel-code rounded-[7px] border border-[var(--k-border-strong)] bg-[var(--k-surface)] px-2.5 py-1.5 text-[12px] text-[var(--k-text-primary)] outline-none focus:border-[var(--k-text)]"
						/>
						<label class="k-btn btn-calm inline-flex h-8 cursor-pointer items-center justify-center px-3 text-[12px]">
							<span>{caCertFileName ? caCertFileName : 'Import .crt / .pem'}</span>
							<input
								type="file"
								accept=".crt,.pem,application/x-x509-ca-cert"
								class="sr-only"
								onchange={(e) => void handleCaCertFileSelect(e)}
							/>
						</label>
						<button
							type="button"
							disabled={uploadingCaCert || !caCertHost.trim() || !caCertPem.trim()}
							onclick={() => void handleUploadCaCert()}
							class="k-btn btn-primary h-8 px-3 text-[12px] disabled:opacity-45"
						>
							{uploadingCaCert ? 'Installing...' : 'Install CA'}
						</button>
					</div>

					{#if daemonConfig.customCaHosts.length > 0}
						<div class="divide-y divide-[var(--k-border)] rounded-[8px] border border-[var(--k-border)] bg-[var(--k-surface-sub)]">
							{#each daemonConfig.customCaHosts as host (host)}
								<div class="flex items-center justify-between gap-3 px-3.5 py-2 text-[12px]">
									<div class="min-w-0">
										<div class="font-keel-code font-medium text-[var(--k-text-primary)]">{host}</div>
										<div class="font-keel-code text-[11px] text-[var(--k-muted)]">
											/etc/docker/certs.d/{host}/ca.crt
										</div>
									</div>
									<button
										type="button"
										onclick={() => void handleDeleteCaCert(host)}
										class="k-btn btn-danger h-7 px-2.5 text-[11.5px]"
									>
										Remove
									</button>
								</div>
							{/each}
						</div>
					{:else}
						<div class="text-[12px] text-[var(--k-muted)]">No custom CA certificates installed.</div>
					{/if}
				</div>
			</div>
		</section>

		<!-- WSL2 Provisioning & Advanced Flags (below the fold; preserves full desktop controls) -->
		<section class="space-y-3 pb-2">
			<div class="flex flex-wrap items-center justify-between gap-2">
				<div class="flex flex-wrap items-center gap-2">
					<h2 class="text-[13px] font-bold">WSL2 Provisioning &amp; Tuning</h2>
					{#if wslStatus?.recommended}
						<span
							class="font-keel-code rounded-[5px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-2 py-0.5 text-[11px] text-[var(--k-muted)]"
							title={wslStatus.recommended.rationale}
						>
							Host: {wslStatus.recommended.hostRamGb} GB RAM &middot; Rec: {wslStatus.recommended.memoryLimitGb} GB / {wslStatus.recommended.swapGb} GB swap
						</span>
					{/if}
				</div>
				<div class="flex flex-wrap items-center gap-2">
					{#if wslStatus?.recommended}
						<button
							type="button"
							disabled={restartingWsl || savingWsl}
							onclick={() => void handleApplyRecommendedWsl()}
							class="k-btn btn-calm h-7 px-3 text-[11.5px]"
						>
							Use Recommended
						</button>
					{/if}
					<button
						type="button"
						disabled={restartingWsl || savingWsl}
						onclick={() => void handleApplyAndRestartWsl2()}
						class="k-btn btn-primary h-7 px-3 text-[11.5px]"
					>
						{restartingWsl ? 'Restarting WSL2...' : 'Apply & Restart WSL2'}
					</button>
					<button
						type="button"
						onclick={() => (onboardingOpen = true)}
						class="k-btn btn-calm h-7 px-3 text-[11.5px]"
					>
						Setup Wizard
					</button>
				</div>
			</div>
			<div class="k-card divide-y divide-[var(--k-border)] overflow-hidden text-[13px]">
				<div class="flex flex-wrap items-center justify-between gap-4 px-5 py-3.5">
					<div>
						<div class="font-medium">Auto Memory Reclaim</div>
						<div class="font-keel-code mt-0.5 text-[11.5px] text-[var(--k-muted)]">
							autoMemoryReclaim={autoMemoryReclaim} (.wslconfig)
						</div>
					</div>
					<div class="inline-flex h-8 items-center overflow-hidden rounded-[7px] border border-[var(--k-border)] bg-[var(--k-surface-sub)]">
						<CustomDropdown
							variant="inline"
							align="right"
							options={reclaimOptions}
							bind:value={autoMemoryReclaim}
							disabled={savingWsl}
							ariaLabel="Auto Memory Reclaim"
							onchange={(val) => void handleAutoMemoryReclaimChange(val)}
						/>
					</div>
				</div>

				<div class="flex flex-wrap items-center justify-between gap-4 px-5 py-3.5">
					<div>
						<div class="font-medium">Swap Size (GB)</div>
						<div class="font-keel-code mt-0.5 text-[11.5px] text-[var(--k-muted)]">
							swap={wslSwapGb === 0 ? '0' : `${wslSwapGb}GB`} (0-32 GB; prevents Exit 137 OOM during builds)
						</div>
					</div>
					<div class="inline-flex items-center gap-1.5">
						<input
							type="number"
							min="0"
							max="32"
							step="1"
							value={wslSwapGb}
							disabled={savingWsl}
							aria-label="Swap Size (GB)"
							onchange={(e) => void handleWslSwapChange(e)}
							class="h-8 w-20 rounded-[7px] border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-2.5 text-right text-[12.5px] font-medium text-[var(--k-text)] tabular-nums focus:border-[var(--k-accent)] focus:outline-none"
						/>
						<span class="text-[12px] text-[var(--k-muted)]">GB</span>
					</div>
				</div>

				<div class="flex items-center justify-between gap-4 px-5 py-3.5">
					<div>
						<div class="font-medium">DNS Tunneling &amp; Auto Proxy</div>
						<div class="font-keel-code mt-0.5 text-[11.5px] text-[var(--k-muted)]">
							dnsTunneling={dnsTunnelingAndProxy ? 'true' : 'false'} &middot; autoProxy={dnsTunnelingAndProxy ? 'true' : 'false'} (.wslconfig)
						</div>
					</div>
					<ToggleSwitch
						bind:checked={dnsTunnelingAndProxy}
						disabled={savingWsl}
						ariaLabel="DNS Tunneling and Auto Proxy"
						onchange={(next) => void handleDnsTunnelingAndProxyChange(next)}
					/>
				</div>

				<div class="flex items-center justify-between gap-4 px-5 py-3.5">
					<div>
						<div class="font-medium">Linux GUI Apps (WSLg)</div>
						<div class="font-keel-code mt-0.5 text-[11.5px] text-[var(--k-muted)]">
							{#if guiApplications}
								guiApplications=true &middot; Enables X11/Wayland GUI apps (~200-350 MB extra WSL2 RAM)
							{:else}
								guiApplications=false &middot; Headless engine mode saves ~200-350 MB RAM (restart WSL2 to apply)
							{/if}
						</div>
					</div>
					<ToggleSwitch
						bind:checked={guiApplications}
						disabled={savingWsl}
						ariaLabel="Linux GUI Apps (WSLg)"
						onchange={(next) => void handleGuiApplicationsChange(next)}
					/>
				</div>

				<div class="flex items-center justify-between gap-4 px-5 py-3.5">
					<div>
						<div class="font-medium">Sparse VHDX Disk</div>
						<div class="font-keel-code mt-0.5 text-[11.5px] text-[var(--k-muted)]">
							sparseVhd={sparseVhd ? 'true' : 'false'}
							{#if wslStatus?.distroName}
								&middot; {wslStatus.distroName}
							{/if}
							{#if wslStatus?.vhdxSizeBytes !== null && wslStatus?.vhdxSizeBytes !== undefined}
								&middot; {formatBytes(wslStatus.vhdxSizeBytes)}
							{/if}
						</div>
					</div>
					<ToggleSwitch
						bind:checked={sparseVhd}
						disabled={savingWsl}
						ariaLabel="Sparse VHDX Disk"
						onchange={(next) => void handleSparseVhdChange(next)}
					/>
				</div>
			</div>
		</section>

		<section class="space-y-2" aria-labelledby="settings-diagnostics-heading">
			<div class="flex flex-wrap items-center justify-between gap-3">
				<div>
					<h2 id="settings-diagnostics-heading" class="text-[13px] font-bold">
						Diagnostics (Keel Doctor)
					</h2>
					<p class="mt-0.5 text-[11.5px] text-[var(--k-muted)]">
						Non-destructive read-only check across WSL2, pipe health, context, and disk space. CLI:
						<span class="font-keel-code">keel doctor --json</span>
					</p>
				</div>
				<div class="flex flex-wrap items-center gap-2">
					{#if diagnosticsReport}
						<button
							type="button"
							onclick={() => void handleCopyDiagnosticsReport()}
							class="k-btn btn-calm h-8 px-3 text-[12px]"
						>
							Copy Report
						</button>
					{/if}
					<button
						type="button"
						disabled={exportingDiagnostics}
						title="Save the Doctor report and recent logs as one text file, without passwords"
						onclick={() => void handleExportDiagnostics()}
						class="k-btn btn-calm h-8 px-3 text-[12px]"
					>
						{exportingDiagnostics ? 'Exporting...' : 'Export File'}
					</button>
					<button
						type="button"
						disabled={runningDiagnostics}
						onclick={() => void handleRunDiagnostics()}
						class="k-btn btn-primary h-8 px-3 text-[12px]"
					>
						{runningDiagnostics ? 'Running Doctor...' : 'Run Doctor'}
					</button>
				</div>
			</div>

			<div class="k-card divide-y divide-[var(--k-border)] overflow-hidden text-[13px]">
				{#if !diagnosticsReport}
					<div class="px-5 py-4 text-[12.5px] text-[var(--k-muted)]">
						Click <span class="font-semibold text-[var(--k-text)]">Run Doctor</span> to inspect
						WSL2, <span class="font-keel-code">keel-wsl</span>, named pipe, active context,
						<span class="font-keel-code">DOCKER_HOST</span> overrides, and VHDX disk space.
					</div>
				{:else}
					<div class="flex flex-wrap items-center justify-between gap-3 px-5 py-3 text-[12px]">
						<div class="font-medium">
							{diagnosticsReport.passed
								? 'All critical checks passed'
								: 'One or more checks need attention'}
						</div>
						<div class="font-keel-code flex flex-wrap items-center gap-2 text-[11px]">
							<span class="rounded border border-emerald-500/35 bg-emerald-500/10 px-2 py-0.5 text-emerald-400">
								OK {diagnosticsReport.okCount}
							</span>
							<span class="rounded border border-sky-500/35 bg-sky-500/10 px-2 py-0.5 text-sky-400">
								INFO {diagnosticsReport.infoCount}
							</span>
							<span class="rounded border border-amber-500/35 bg-amber-500/10 px-2 py-0.5 text-amber-400">
								WARN {diagnosticsReport.warnCount}
							</span>
							<span class="rounded border border-rose-500/35 bg-rose-500/10 px-2 py-0.5 text-rose-400">
								FAIL {diagnosticsReport.failCount}
							</span>
						</div>
					</div>

					{#each diagnosticsReport.checks as check (check.id)}
						<div class="flex flex-wrap items-start justify-between gap-4 px-5 py-3.5">
							<div class="min-w-0 flex-1 space-y-1">
								<div class="flex flex-wrap items-center gap-2">
									<span
										class={`font-keel-code inline-flex items-center rounded border px-1.5 py-0.5 text-[10px] font-semibold tracking-wide ${diagnosticBadgeClass(check.severity)}`}
									>
										{check.severity}
									</span>
									<span class="font-medium text-[var(--k-text)]">{check.title}</span>
								</div>
								<div class="text-[12.5px] text-[var(--k-muted)]">{check.summary}</div>
								{#if check.detail}
									<div class="font-keel-code break-all text-[11px] text-[var(--k-muted)]">
										{check.detail}
									</div>
								{/if}
								{#if check.fixCommand}
									<div class="font-keel-code mt-1 overflow-x-auto rounded border border-[var(--k-border)] bg-[var(--k-surface-sub)] px-2.5 py-1.5 text-[11px] text-[var(--k-text)]">
										{check.fixCommand}
									</div>
								{/if}
							</div>

							{#if check.fixKind}
								<button
									type="button"
									disabled={fixingDiagnosticId === check.id || runningDiagnostics}
									onclick={() => void handleDiagnosticFix(check)}
									class="k-btn btn-calm h-8 shrink-0 px-3 text-[12px]"
								>
									{#if fixingDiagnosticId === check.id}
										Applying...
									{:else}
										{check.fixLabel ?? 'Fix'}
									{/if}
								</button>
							{/if}
						</div>
					{/each}
				{/if}
			</div>
		</section>

		<section class="space-y-2" aria-labelledby="settings-import-dd-heading">
			<div class="flex flex-wrap items-center justify-between gap-3">
				<div>
					<h2 id="settings-import-dd-heading" class="text-[13px] font-bold">
						Import from Docker Desktop
					</h2>
					<p class="mt-0.5 text-[11.5px] text-[var(--k-muted)]">
						Stream images and volumes directly from Docker Desktop into Keel without temp tar files. CLI:
						<span class="font-keel-code">keel import docker-desktop</span>
					</p>
				</div>
				<div class="flex flex-wrap items-center gap-2">
					{#if importingDesktop}
						<button
							type="button"
							onclick={() => void handleCancelDockerDesktopImport()}
							class="k-btn btn-danger h-8 px-3 text-[12px]"
						>
							Cancel Import
						</button>
					{/if}
					<button
						type="button"
						disabled={scanningImport || importingDesktop}
						onclick={() => void handleScanDockerDesktopImport()}
						class="k-btn btn-calm h-8 px-3 text-[12px]"
					>
						{scanningImport ? 'Scanning...' : 'Scan Docker Desktop'}
					</button>
					{#if importInventory?.sourceAvailable && importInventory.keelOnline}
						<button
							type="button"
							disabled={
								importingDesktop ||
								(selectedImportImageKeys.length === 0 && selectedImportVolumeKeys.length === 0) ||
								(importLowDiskWarning && !ignoreImportDiskWarning)
							}
							onclick={() => void handleStartDockerDesktopImport()}
							class="k-btn btn-primary h-8 px-3 text-[12px]"
						>
							{importingDesktop
								? 'Importing...'
								: `Import Selected (${selectedImportImageKeys.length + selectedImportVolumeKeys.length})`}
						</button>
					{/if}
				</div>
			</div>

			<div class="k-card divide-y divide-[var(--k-border)] overflow-hidden text-[13px]">
				{#if !importInventory}
					<div class="px-5 py-4 text-[12.5px] text-[var(--k-muted)]">
						Click <span class="font-semibold text-[var(--k-text)]">Scan Docker Desktop</span> to
						discover Docker Desktop images and volumes ready to migrate into <span class="font-keel-code">keel-wsl</span>.
					</div>
				{:else if !importInventory.sourceAvailable}
					<div class="px-5 py-4 text-[12.5px] text-[var(--k-muted)]">
						Docker Desktop engine is not reachable: {importInventory.sourceError ?? 'not running'}.
					</div>
				{:else}
					<div class="flex flex-wrap items-center justify-between gap-3 px-5 py-3 text-[12px]">
						<div class="font-keel-code text-[var(--k-muted)]">
							Source: {importInventory.sourceEndpoint}
							{#if importInventory.keelFreeBytes !== null}
								&middot; Drive Free: {formatBytes(importInventory.keelFreeBytes)}
							{/if}
							{#if !importInventory.keelOnline}
								&middot; <span class="text-amber-400">Start Keel Engine before importing</span>
							{/if}
						</div>
						<div class="font-keel-code text-[11.5px] text-[var(--k-text)]">
							Selected: {formatBytes(selectedImportEstimatedBytes)}
						</div>
					</div>

					{#if importLowDiskWarning}
						<div class="flex flex-wrap items-center justify-between gap-3 bg-amber-500/10 px-5 py-3 text-[12px] text-amber-300">
							<div>
								Selected items need ~{formatBytes(selectedImportEstimatedBytes + IMPORT_DISK_HEADROOM_BYTES)} (incl. 1 GB headroom), exceeding free space on Keel's drive.
							</div>
							<label class="inline-flex cursor-pointer items-center gap-2 text-[11.5px]">
								<input type="checkbox" bind:checked={ignoreImportDiskWarning} />
								Override disk guard
							</label>
						</div>
					{/if}

					{#if importProgress}
						<div class="space-y-1.5 bg-[var(--k-surface-sub)] px-5 py-3 text-[12px]">
							<div class="flex items-center justify-between gap-2">
								<span class="font-medium text-[var(--k-text)]">{importProgress.message}</span>
								<span class="font-keel-code text-[11px] text-[var(--k-muted)]">
									{importProgress.index}/{importProgress.total} &middot; {formatBytes(importProgress.bytesTransferred)}
								</span>
							</div>
						</div>
					{/if}

					{#if importSummary}
						<div class="space-y-1 px-5 py-3 text-[12px]">
							<div class="font-medium text-[var(--k-text)]">
								Last Import: {importSummary.imagesImported} image(s), {importSummary.volumesImported} volume(s) imported
								{#if importSummary.skipped > 0}&middot; {importSummary.skipped} skipped{/if}
								{#if importSummary.failed > 0}&middot; <span class="text-rose-400">{importSummary.failed} failed</span>{/if}
							</div>
						</div>
					{/if}

					<div class="px-5 py-3.5 space-y-2">
						<div class="flex items-center justify-between">
							<div class="text-[12px] font-semibold">Images ({importInventory.images.length})</div>
							{#if importInventory.images.length > 0}
								<div class="flex items-center gap-2 text-[11px]">
									<button type="button" onclick={() => setAllImportImages(true)} class="text-[var(--k-accent)] hover:underline">
										Select all
									</button>
									<button type="button" onclick={() => setAllImportImages(false)} class="text-[var(--k-muted)] hover:underline">
										Clear
									</button>
								</div>
							{/if}
						</div>
						{#if importInventory.images.length === 0}
							<div class="text-[12px] text-[var(--k-muted)]">No images found on Docker Desktop.</div>
						{:else}
							<div class="max-h-56 divide-y divide-[var(--k-border)] overflow-y-auto rounded border border-[var(--k-border)]">
								{#each importInventory.images as img (img.id + img.primaryRef)}
									<label class="flex cursor-pointer items-center justify-between gap-3 px-3 py-2 text-[12px] hover:bg-[var(--k-surface-sub)]">
										<div class="flex min-w-0 items-center gap-2.5">
											<input type="checkbox" bind:checked={selectedImportImages[img.primaryRef]} />
											<div class="min-w-0">
												<div class="font-keel-code truncate text-[var(--k-text)]">{img.primaryRef}</div>
												<div class="mt-0.5 flex flex-wrap items-center gap-1.5 text-[10.5px]">
													{#if img.existsInKeel}
														<span class="rounded border border-emerald-500/35 bg-emerald-500/10 px-1.5 py-0.2 text-emerald-400">In Keel</span>
													{/if}
													{#if img.platformWarning}
														<span class="rounded border border-amber-500/35 bg-amber-500/10 px-1.5 py-0.2 text-amber-400">
															{img.platformWarning}
														</span>
													{/if}
												</div>
											</div>
										</div>
										<span class="font-keel-code shrink-0 text-[11px] text-[var(--k-muted)]">
											{formatBytes(img.sizeBytes)}
										</span>
									</label>
								{/each}
							</div>
						{/if}
					</div>

					<div class="px-5 py-3.5 space-y-2">
						<div class="flex flex-wrap items-center justify-between gap-2">
							<div class="text-[12px] font-semibold">Volumes ({importInventory.volumes.length})</div>
							<div class="flex items-center gap-3 text-[11px]">
								<label class="inline-flex cursor-pointer items-center gap-1.5 text-[var(--k-muted)]">
									<input type="checkbox" bind:checked={overwriteExistingVolumes} />
									Overwrite existing in Keel
								</label>
								{#if importInventory.volumes.length > 0}
									<button type="button" onclick={() => setAllImportVolumes(true)} class="text-[var(--k-accent)] hover:underline">
										Select all
									</button>
									<button type="button" onclick={() => setAllImportVolumes(false)} class="text-[var(--k-muted)] hover:underline">
										Clear
									</button>
								{/if}
							</div>
						</div>
						{#if importInventory.volumes.length === 0}
							<div class="text-[12px] text-[var(--k-muted)]">No volumes found on Docker Desktop.</div>
						{:else}
							<div class="max-h-56 divide-y divide-[var(--k-border)] overflow-y-auto rounded border border-[var(--k-border)]">
								{#each importInventory.volumes as vol (vol.name)}
									<label class="flex cursor-pointer items-center justify-between gap-3 px-3 py-2 text-[12px] hover:bg-[var(--k-surface-sub)]">
										<div class="flex min-w-0 items-center gap-2.5">
											<input type="checkbox" bind:checked={selectedImportVolumes[vol.name]} />
											<div class="min-w-0">
												<div class="font-keel-code truncate text-[var(--k-text)]">{vol.name}</div>
												<div class="mt-0.5 flex flex-wrap items-center gap-1.5 text-[10.5px]">
													{#if vol.existsInKeel}
														<span class="rounded border border-emerald-500/35 bg-emerald-500/10 px-1.5 py-0.2 text-emerald-400">In Keel</span>
													{/if}
													{#if vol.inUseByContainers.length > 0}
														<span class="rounded border border-amber-500/35 bg-amber-500/10 px-1.5 py-0.2 text-amber-400">
															In use: {vol.inUseByContainers.join(', ')}
														</span>
													{/if}
												</div>
											</div>
										</div>
										<span class="font-keel-code shrink-0 text-[11px] text-[var(--k-muted)]">
											{vol.sizeBytes !== null ? formatBytes(vol.sizeBytes) : vol.driver}
										</span>
									</label>
								{/each}
							</div>
						{/if}
					</div>
				{/if}
			</div>
		</section>

		<section class="space-y-2" aria-labelledby="settings-updates-about-heading">
			<div class="flex flex-wrap items-center justify-between gap-3">
				<div>
					<h2 id="settings-updates-about-heading" class="text-[13px] font-bold">
						Updates &amp; About
					</h2>
					<p class="mt-0.5 text-[11.5px] text-[var(--k-muted)]">
						Signed GitHub Releases auto-updater (minisign verified) &middot; Current version
						<span class="font-keel-code text-[var(--k-text)]">
							v{updateResult?.currentVersion ?? '0.1.6'}
						</span>
					</p>
				</div>
				<button
					type="button"
					disabled={checkingUpdates || installingUpdate}
					onclick={() => void handleCheckForUpdates()}
					class="k-btn btn-primary h-8 px-3 text-[12px]"
				>
					{checkingUpdates ? 'Checking...' : 'Check for updates'}
				</button>
			</div>

			<div class="k-card divide-y divide-[var(--k-border)] overflow-hidden text-[13px]">
				<div class="flex items-center justify-between gap-4 px-5 py-3.5">
					<div>
						<div class="font-medium">Check for updates automatically</div>
						<div class="mt-0.5 text-[11.5px] text-[var(--k-muted)]">
							Quietly checks GitHub Releases on launch (at most once every 24 hours).
						</div>
					</div>
					<ToggleSwitch
						bind:checked={autoCheckUpdates}
						disabled={savingConfig}
						ariaLabel="Check for updates automatically"
						onchange={(next) => void handleAutoCheckUpdatesChange(next)}
					/>
				</div>

				<div class="flex items-center justify-between gap-4 px-5 py-3.5">
					<div>
						<div class="font-medium">Include pre-releases</div>
						<div class="mt-0.5 text-[11.5px] text-[var(--k-muted)]">
							Opt in to signed beta / release-candidate builds when available.
						</div>
					</div>
					<ToggleSwitch
						bind:checked={includePrereleases}
						disabled={savingConfig}
						ariaLabel="Include pre-releases"
						onchange={(next) => void handleIncludePrereleasesChange(next)}
					/>
				</div>

				{#if updateResult}
					<div class="space-y-2.5 px-5 py-4">
						<div class="flex flex-wrap items-center justify-between gap-3">
							<div class="space-y-0.5">
								<div class="flex flex-wrap items-center gap-2 font-medium text-[var(--k-text)]">
									<span>{updateResult.message}</span>
									{#if updateResult.isPrerelease}
										<span class="rounded border border-amber-500/35 bg-amber-500/10 px-1.5 py-0.2 text-[10.5px] text-amber-400">
											Pre-release
										</span>
									{/if}
									{#if updateResult.isPortable}
										<span class="rounded border border-sky-500/35 bg-sky-500/10 px-1.5 py-0.2 text-[10.5px] text-sky-400">
											Portable
										</span>
									{/if}
								</div>
								{#if updateResult.publishedAt}
									<div class="font-keel-code text-[11px] text-[var(--k-muted)]">
										Published: {updateResult.publishedAt}
									</div>
								{/if}
							</div>

							{#if updateResult.status === 'available'}
								{#if updateResult.isPortable}
									<a
										href={updateResult.releaseUrl ?? 'https://github.com/ifnuu01/Keel/releases'}
										target="_blank"
										rel="noreferrer"
										class="k-btn btn-calm inline-flex h-8 items-center px-3 text-[12px]"
									>
										Download Release
									</a>
								{:else}
									<button
										type="button"
										disabled={installingUpdate}
										onclick={() => void handleInstallUpdate(false)}
										class="k-btn btn-primary h-8 px-3 text-[12px]"
									>
										{installingUpdate ? 'Downloading & Verifying...' : 'Install and restart'}
									</button>
								{/if}
							{/if}
						</div>

						{#if updateResult.releaseNotes}
							<pre class="font-keel-code max-h-40 overflow-y-auto whitespace-pre-wrap rounded border border-[var(--k-border)] bg-[var(--k-surface-sub)] p-3 text-[11.5px] text-[var(--k-muted)]">{updateResult.releaseNotes}</pre>
						{/if}

						{#if blockedBuildsCount > 0}
							<div class="flex flex-wrap items-center justify-between gap-3 rounded border border-amber-500/35 bg-amber-500/10 px-3.5 py-2.5 text-[12px] text-amber-300">
								<div>
									{blockedBuildsCount} build(s) are currently running. Wait for them to finish or cancel before restarting.
								</div>
								<button
									type="button"
									disabled={installingUpdate}
									onclick={() => void handleInstallUpdate(true)}
									class="k-btn btn-danger h-7 px-2.5 text-[11.5px]"
								>
									Cancel builds &amp; install
								</button>
							</div>
						{/if}

						{#if updateProgress}
							<div class="space-y-1 text-[11.5px]">
								<div class="flex items-center justify-between gap-2 text-[var(--k-muted)]">
									<span>{updateProgress.message}</span>
									<span class="font-keel-code">
										{updateProgress.percent !== null ? `${updateProgress.percent}%` : formatBytes(updateProgress.downloadedBytes)}
									</span>
								</div>
							</div>
						{/if}
					</div>
				{/if}
			</div>
		</section>
	</div>
</div>

<RegistryLoginModal
	open={registryModalOpen}
	submitting={buildsNetworksStore.savingRegistry}
	initialHost={registryInitialHost}
	onClose={() => (registryModalOpen = false)}
	onSubmit={handleRegistryLogin}
/>

<OnboardingWizardModal
	open={onboardingOpen}
	onClose={() => (onboardingOpen = false)}
	onComplete={handleOnboardingComplete}
/>
