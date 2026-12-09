<script lang="ts">
	import '../app.css';
	import { onMount, type Snippet } from 'svelte';
	import CommandPalette from '$lib/components/layout/CommandPalette.svelte';
	import Sidebar from '$lib/components/layout/Sidebar.svelte';
	import StatusBar from '$lib/components/layout/StatusBar.svelte';
	import Topbar from '$lib/components/layout/Topbar.svelte';
	import ConfirmDialog from '$lib/components/shared/ConfirmDialog.svelte';
	import OnboardingWizardModal from '$lib/components/shared/OnboardingWizardModal.svelte';
	import ToastHost from '$lib/components/shared/ToastHost.svelte';
	import { keelClient } from '$lib/ipc/client';
	import type { WslStatus } from '$lib/ipc/contracts';
	import { buildsNetworksStore } from '$lib/stores/buildsNetworks.svelte';
	import { engineStore } from '$lib/stores/engine.svelte';
	import { navStore } from '$lib/stores/navigation.svelte';
	import { themeStore } from '$lib/stores/theme.svelte';

	interface Props {
		children: Snippet;
	}

	let { children }: Props = $props();

	let onboardingOpen = $state(false);
	let onboardingResumedAfterReboot = $state(false);
	let onboardingChecked = false;

	const ONBOARDING_DISMISSED_KEY = 'keel:onboarding-dismissed';

	function isDesktopTauriSession(): boolean {
		if (typeof window === 'undefined') return false;
		if (!('__TAURI_INTERNALS__' in window)) return false;
		const mockParam = new URLSearchParams(window.location.search).get('mock');
		return !mockParam;
	}

	async function evaluateFirstRunOnboarding(): Promise<void> {
		if (onboardingChecked || !isDesktopTauriSession()) return;
		onboardingChecked = true;

		const [cfg, wsl, eng] = await Promise.all([
			keelClient.getAppConfig().catch(() => null),
			keelClient.getWslStatus().catch(() => null),
			keelClient.getEngineStatus().catch(() => null)
		]);

		if (cfg?.onboardingResumePending) {
			onboardingResumedAfterReboot = true;
			onboardingOpen = true;
			return;
		}

		let dismissed = false;
		try {
			dismissed = localStorage.getItem(ONBOARDING_DISMISSED_KEY) === '1';
		} catch {
			dismissed = false;
		}

		if (wsl && !wsl.distroExists && !eng?.connected && !dismissed) {
			onboardingResumedAfterReboot = false;
			onboardingOpen = true;
		}
	}

	function handleOnboardingClose(): void {
		onboardingOpen = false;
		try {
			localStorage.setItem(ONBOARDING_DISMISSED_KEY, '1');
		} catch {
			// ignore storage failure
		}
		if (onboardingResumedAfterReboot && isDesktopTauriSession()) {
			onboardingResumedAfterReboot = false;
			void keelClient
				.getAppConfig()
				.then((cfg) => keelClient.updateAppConfig({ ...cfg, onboardingResumePending: false }))
				.catch(() => null);
		}
	}

	function handleOnboardingComplete(status: WslStatus): void {
		onboardingOpen = false;
		onboardingResumedAfterReboot = false;
		try {
			localStorage.setItem(ONBOARDING_DISMISSED_KEY, '1');
		} catch {
			// ignore storage failure
		}
		engineStore.setWslMemoryLimitGb(status.memoryLimitGb);
		void engineStore.refresh();
		navStore.pushToast({
			tone: 'success',
			title: `${status.distroName} provisioned`,
			detail: `WSL2 configured with ${status.memoryLimitGb} GB limit.`
		});
	}

	function isEditableElement(target: EventTarget | null): boolean {
		if (!(target instanceof HTMLElement)) return false;
		const tag = target.tagName;
		if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return true;
		if (target.isContentEditable) return true;
		return false;
	}

	function isTerminalFocused(target: EventTarget | null): boolean {
		if (!(target instanceof HTMLElement)) return false;
		return Boolean(target.closest('.xterm, [data-pty-focus="true"]'));
	}

	async function checkUpdatesOnStartup(): Promise<void> {
		if (!isDesktopTauriSession()) return;
		try {
			const res = await keelClient.checkForUpdates(false);
			if (res.status === 'available' && res.latestVersion) {
				navStore.pushToast({
					tone: 'info',
					title: `Keel v${res.latestVersion} available`,
					detail: res.isPortable
						? 'Portable build: open Settings -> Updates & About to download the release.'
						: 'Open Settings -> Updates & About to view release notes and install.'
				});
			}
		} catch {
			// Offline, rate-limited, or missing manifest on startup stays quiet until user clicks Check
		}
	}

	onMount(() => {
		const cleanupTheme = themeStore.init();
		navStore.initSidebar();
		const cleanupEngine = engineStore.startPolling(5000);
		// Live CLI/UI builds drive the sidebar pulse + `Active (N)` badge on every page.
		const cleanupActiveBuilds = buildsNetworksStore.subscribeActiveBuildsGlobal();
		void evaluateFirstRunOnboarding();
		void checkUpdatesOnStartup();

		const onKeyDown = (event: KeyboardEvent): void => {
			if (event.key === 'Escape') {
				if (navStore.handleEscape()) {
					event.preventDefault();
				}
				return;
			}

			const mod = event.ctrlKey || event.metaKey;
			if (!mod || event.altKey) return;

			const key = event.key.toLowerCase();

			// Ctrl+K: Open/toggle Command Palette (never steal focus from xterm.js PTY)
			if (key === 'k') {
				if (isTerminalFocused(event.target)) return;
				event.preventDefault();
				navStore.toggleCmdk();
				return;
			}

			// Ctrl+B: Toggle Icon-Rail sidebar (isolated while typing or inside PTY)
			if (key === 'b') {
				if (isEditableElement(event.target) || isTerminalFocused(event.target)) return;
				event.preventDefault();
				navStore.toggleSidebar();
			}
		};

		window.addEventListener('keydown', onKeyDown);

		return () => {
			window.removeEventListener('keydown', onKeyDown);
			cleanupTheme();
			cleanupEngine();
			cleanupActiveBuilds();
		};
	});
</script>

<div class="fixed inset-0 flex h-screen w-screen flex-col overflow-hidden bg-[var(--k-canvas)] text-[var(--k-text-primary)]">
	<div class="flex min-h-0 flex-1 overflow-hidden">
		<Sidebar />

		<div class="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
			<Topbar />

			<main
				id="keel-main"
				class="flex min-h-0 flex-1 overflow-hidden"
			>
				{@render children()}
			</main>
		</div>
	</div>

	<StatusBar />
</div>

<CommandPalette />
<ToastHost />
<ConfirmDialog />
<OnboardingWizardModal
	open={onboardingOpen}
	resumedAfterReboot={onboardingResumedAfterReboot}
	onClose={handleOnboardingClose}
	onComplete={handleOnboardingComplete}
/>
