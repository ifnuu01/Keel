<script lang="ts">
	import '@xterm/xterm/css/xterm.css';
	import type { FitAddon } from '@xterm/addon-fit';
	import type { ITheme, Terminal } from '@xterm/xterm';
	import { listen, type UnlistenFn } from '@tauri-apps/api/event';
	import { untrack } from 'svelte';
	import {
		AlertTriangle,
		Check,
		Copy,
		Eraser,
		FileText,
		Maximize2,
		Minimize2,
		RotateCcw,
		Terminal as TerminalIcon,
		X
	} from 'lucide-svelte';
	import SegmentedControl, {
		type SegmentOption
	} from '$lib/components/shared/SegmentedControl.svelte';
	import {
		EXEC_OUTPUT_EVENT,
		EXEC_STATUS_EVENT,
		keelClient,
		normalizeKeelError,
		type ExecOutputEvent,
		type ExecStatusEvent
	} from '$lib/ipc/client';
	import type { ContainerState } from '$lib/ipc/contracts';
	import { navStore, OVERLAY_PRIORITY } from '$lib/stores/navigation.svelte';
	import { themeStore } from '$lib/stores/theme.svelte';

	type ShellOption = '/bin/sh' | '/bin/bash';

	interface Props {
		open: boolean;
		containerId: string;
		containerName: string;
		containerState?: ContainerState;
		onClose: () => void;
		onOpenLogs?: () => void;
	}

	let {
		open,
		containerId,
		containerName,
		containerState = 'running',
		onClose,
		onOpenLogs
	}: Props = $props();

	const shellOptions: readonly SegmentOption<ShellOption>[] = [
		{ value: '/bin/sh', label: 'sh' },
		{ value: '/bin/bash', label: 'bash' }
	];

	const LIGHT_XTERM_THEME: ITheme = {
		background: '#f8fafc',
		foreground: '#1e293b',
		cursor: '#0284c7',
		cursorAccent: '#f8fafc',
		selectionBackground: 'rgba(14, 165, 233, 0.2)',
		black: '#1e293b',
		red: '#dc2626',
		green: '#059669',
		yellow: '#d97706',
		blue: '#2563eb',
		magenta: '#9333ea',
		cyan: '#0891b2',
		white: '#64748b',
		brightBlack: '#64748b',
		brightRed: '#ef4444',
		brightGreen: '#10b981',
		brightYellow: '#f59e0b',
		brightBlue: '#3b82f6',
		brightMagenta: '#a855f7',
		brightCyan: '#06b6d4',
		brightWhite: '#0f172a'
	};

	const DARK_XTERM_THEME: ITheme = {
		background: '#0f1218',
		foreground: '#e2e8f0',
		cursor: '#38bdf8',
		cursorAccent: '#0f1218',
		selectionBackground: 'rgba(56, 189, 248, 0.24)',
		black: '#1e2430',
		red: '#f7768e',
		green: '#73daca',
		yellow: '#e0af68',
		blue: '#7aa2f7',
		magenta: '#bb9af7',
		cyan: '#7dcfff',
		white: '#c0caf5',
		brightBlack: '#64748b',
		brightRed: '#ff9e9e',
		brightGreen: '#9ece6a',
		brightYellow: '#f5d08a',
		brightBlue: '#89b4fa',
		brightMagenta: '#d4b8ff',
		brightCyan: '#a4e4ff',
		brightWhite: '#f8fafc'
	};

	let selectedShell = $state<ShellOption>('/bin/sh');
	let sessionStatus = $state<'idle' | 'connecting' | 'running' | 'exited' | 'error'>('idle');
	let errorCode = $state<string | null>(null);
	let errorMessage = $state<string | null>(null);
	let reconnectSeq = $state<number>(0);
	let isMaximized = $state<boolean>(false);
	let justCopied = $state<boolean>(false);
	let termCols = $state<number>(80);
	let termRows = $state<number>(24);

	let terminalHostEl = $state<HTMLDivElement | null>(null);
	let termRef: Terminal | null = null;
	let sessionIdRef: string | null = null;
	let fitAddonRef: FitAddon | null = null;
	let copyTimer: ReturnType<typeof setTimeout> | null = null;

	const isContainerRunning = $derived<boolean>(containerState === 'running');
	const shortShell = $derived(selectedShell === '/bin/bash' ? 'bash' : 'sh');
	const shortCid = $derived(containerId ? containerId.slice(0, 12) : '-');
	const surfaceBg = $derived(themeStore.isDark ? '#0f1218' : '#f8fafc');

	function handleBackdropClick(event: MouseEvent): void {
		if (event.target === event.currentTarget) {
			onClose();
		}
	}

	function handleReconnect(): void {
		reconnectSeq += 1;
	}

	function clearTerminalOutput(): void {
		termRef?.clear();
		termRef?.focus();
	}

	async function copySelection(): Promise<void> {
		const sel = termRef?.getSelection() ?? '';
		if (!sel) {
			navStore.pushToast({
				tone: 'info',
				title: 'Select text in terminal to copy'
			});
			return;
		}
		try {
			await navigator.clipboard.writeText(sel);
			justCopied = true;
			if (copyTimer) clearTimeout(copyTimer);
			copyTimer = setTimeout(() => {
				justCopied = false;
				copyTimer = null;
			}, 1400);
		} catch {
			// Clipboard unavailable
		}
		termRef?.focus();
	}

	function focusTerminal(): void {
		termRef?.focus();
	}

	$effect(() => {
		const isDark = themeStore.isDark;
		if (termRef) {
			termRef.options.theme = isDark ? DARK_XTERM_THEME : LIGHT_XTERM_THEME;
		}
	});

	$effect(() => {
		void isMaximized;
		if (typeof requestAnimationFrame === 'undefined') return;
		const id = requestAnimationFrame(() => {
			fitAddonRef?.fit();
			if (termRef) {
				termCols = Math.max(20, termRef.cols);
				termRows = Math.max(6, termRef.rows);
				if (sessionIdRef) {
					void keelClient.resizeExecSession(sessionIdRef, termCols, termRows).catch(() => {});
				}
			}
		});
		return () => cancelAnimationFrame(id);
	});

	$effect(() => {
		if (!open) return;

		const unregister = navStore.registerOverlay(
			'exec-terminal-modal',
			OVERLAY_PRIORITY.LOGS_EXEC_MODAL,
			() => {
				const active = document.activeElement;
				if (active instanceof HTMLElement && active.closest('.xterm')) {
					return;
				}
				onClose();
			}
		);

		return () => {
			unregister();
			if (copyTimer) {
				clearTimeout(copyTimer);
				copyTimer = null;
			}
			justCopied = false;
		};
	});

	$effect(() => {
		if (!open || !containerId) return;
		const shell = selectedShell;
		const running = isContainerRunning;
		void reconnectSeq;

		if (!running) {
			sessionStatus = 'idle';
			errorCode = 'CONTAINER_NOT_RUNNING';
			errorMessage =
				containerState === 'paused'
					? 'Container is paused. Unpause the container or open Logs instead.'
					: 'Container is not running. Start the container or open Logs instead.';
			return;
		}

		const host = terminalHostEl;
		if (!host) return;

		type PendingExecEvent =
			| { kind: 'output'; payload: ExecOutputEvent }
			| { kind: 'status'; payload: ExecStatusEvent };

		let disposed = false;
		let activeSessionId: string | null = null;
		let pendingEvents: PendingExecEvent[] = [];
		let unlistenOutput: UnlistenFn | null = null;
		let unlistenStatus: UnlistenFn | null = null;
		let resizeObserver: ResizeObserver | null = null;
		let term: Terminal | null = null;
		let fitAddon: FitAddon | null = null;
		let dataDisposable: { dispose(): void } | null = null;
		let resizeListenerAttached = false;
		let lastCols = 0;
		let lastRows = 0;

		sessionStatus = 'connecting';
		errorCode = null;
		errorMessage = null;

		const syncTerminalSize = (notifyBackend: boolean): void => {
			if (disposed || !term || !fitAddon) return;
			try {
				fitAddon.fit();
			} catch {
				return;
			}
			const nextCols = Math.max(20, term.cols);
			const nextRows = Math.max(6, term.rows);
			termCols = nextCols;
			termRows = nextRows;

			if (notifyBackend && activeSessionId && (nextCols !== lastCols || nextRows !== lastRows)) {
				lastCols = nextCols;
				lastRows = nextRows;
				void keelClient.resizeExecSession(activeSessionId, nextCols, nextRows).catch(() => {});
			}
		};

		const applyStatusEvent = (payload: ExecStatusEvent): void => {
			if (payload.status === 'running') {
				sessionStatus = 'running';
			} else if (payload.status === 'error') {
				sessionStatus = 'error';
				errorCode = payload.code ?? 'EXEC_ERROR';
				errorMessage = payload.message ?? 'Interactive terminal session failed.';
			} else if (payload.status === 'exited' || payload.status === 'stopped') {
				sessionStatus = 'exited';
				term?.writeln('\r\n\x1b[90m[Process exited]\x1b[0m');
			}
		};

		const handleWindowResize = (): void => {
			syncTerminalSize(true);
		};

		const startPty = async (): Promise<void> => {
			try {
				const [{ Terminal: XtermTerminal }, { FitAddon: XtermFitAddon }] = await Promise.all([
					import('@xterm/xterm'),
					import('@xterm/addon-fit')
				]);
				if (disposed) return;

				const createdTerm = new XtermTerminal({
					rows: 24,
					cursorStyle: 'bar',
					cursorWidth: 2,
					cursorBlink: true,
					convertEol: false,
					fontFamily:
						"'Cascadia Code', 'JetBrains Mono', 'Fira Code', 'Consolas', ui-monospace, SFMono-Regular, Menlo, monospace",
					fontSize: 13,
					lineHeight: 1.45,
					letterSpacing: 0.2,
					scrollback: 5_000,
					theme: untrack(() => themeStore.isDark) ? DARK_XTERM_THEME : LIGHT_XTERM_THEME
				});

				const createdFitAddon = new XtermFitAddon();
				createdTerm.loadAddon(createdFitAddon);
				createdTerm.open(host);
				term = createdTerm;
				fitAddon = createdFitAddon;
				termRef = createdTerm;
				fitAddonRef = createdFitAddon;

				createdTerm.attachCustomKeyEventHandler((event: KeyboardEvent) => {
					if (event.key === 'Escape') {
						event.stopPropagation();
						return true;
					}
					if (event.type === 'keydown' && event.ctrlKey && event.shiftKey) {
						const lower = event.key.toLowerCase();
						if (lower === 'c') {
							const sel = createdTerm.getSelection();
							if (sel) {
								void navigator.clipboard.writeText(sel).catch(() => {});
							}
							return false;
						}
						if (lower === 'v') {
							void navigator.clipboard
								.readText()
								.then((text) => {
									if (text && activeSessionId) {
										void keelClient.writeExecStdin(activeSessionId, text).catch(() => {});
									}
								})
								.catch(() => {});
							return false;
						}
					}
					return true;
				});

				syncTerminalSize(false);

				dataDisposable = createdTerm.onData((chunk) => {
					if (disposed || !activeSessionId) return;
					void keelClient.writeExecStdin(activeSessionId, chunk).catch(() => {});
				});

				window.addEventListener('resize', handleWindowResize);
				resizeListenerAttached = true;
				if (typeof ResizeObserver !== 'undefined') {
					resizeObserver = new ResizeObserver(() => {
						syncTerminalSize(true);
					});
					resizeObserver.observe(host);
				}

				const fnOutput = await listen<ExecOutputEvent>(EXEC_OUTPUT_EVENT, (event) => {
					if (disposed) return;
					if (!activeSessionId) {
						pendingEvents.push({ kind: 'output', payload: event.payload });
						return;
					}
					if (event.payload.sessionId !== activeSessionId) {
						return;
					}
					createdTerm.write(event.payload.data);
				});
				if (disposed) {
					fnOutput();
					return;
				}
				unlistenOutput = fnOutput;

				const fnStatus = await listen<ExecStatusEvent>(EXEC_STATUS_EVENT, (event) => {
					if (disposed) return;
					if (!activeSessionId) {
						pendingEvents.push({ kind: 'status', payload: event.payload });
						return;
					}
					if (event.payload.sessionId !== activeSessionId) {
						return;
					}
					applyStatusEvent(event.payload);
				});
				if (disposed) {
					fnStatus();
					return;
				}
				unlistenStatus = fnStatus;

				const initialCols = Math.max(20, createdTerm.cols);
				const initialRows = Math.max(6, createdTerm.rows);
				const session = await keelClient.startExecSession(
					containerId,
					shell,
					initialCols,
					initialRows
				);

				if (disposed) {
					void keelClient.stopStream(session.sessionId).catch(() => {});
					return;
				}

				activeSessionId = session.sessionId;
				sessionIdRef = session.sessionId;
				lastCols = initialCols;
				lastRows = initialRows;
				sessionStatus = 'running';

				const buffered = pendingEvents;
				pendingEvents = [];
				for (const item of buffered) {
					if (item.payload.sessionId !== activeSessionId) continue;
					if (item.kind === 'output') {
						createdTerm.write(item.payload.data);
					} else {
						applyStatusEvent(item.payload);
					}
				}

				syncTerminalSize(true);
				createdTerm.focus();
			} catch (rawErr: unknown) {
				pendingEvents = [];
				if (disposed) return;
				const err = normalizeKeelError(rawErr);
				sessionStatus = 'error';
				errorCode = err.code;
				errorMessage =
					err.code === 'SHELL_NOT_FOUND'
						? 'Shell binary not found in container'
						: err.message;
			}
		};

		void startPty();

		return () => {
			disposed = true;
			pendingEvents = [];
			termRef = null;
			fitAddonRef = null;
			sessionIdRef = null;
			if (resizeListenerAttached) {
				window.removeEventListener('resize', handleWindowResize);
				resizeListenerAttached = false;
			}
			if (resizeObserver) {
				resizeObserver.disconnect();
				resizeObserver = null;
			}
			if (dataDisposable) {
				dataDisposable.dispose();
				dataDisposable = null;
			}
			if (unlistenOutput) {
				unlistenOutput();
				unlistenOutput = null;
			}
			if (unlistenStatus) {
				unlistenStatus();
				unlistenStatus = null;
			}
			if (activeSessionId) {
				const sid = activeSessionId;
				activeSessionId = null;
				void keelClient.stopStream(sid).catch(() => {});
			}
			if (term) {
				term.dispose();
				term = null;
			}
			fitAddon = null;
		};
	});
</script>

{#if open}
	<!-- svelte-ignore a11y_click_events_have_key_events -->
	<!-- svelte-ignore a11y_no_static_element_interactions -->
	<div class="k-modal-backdrop px-4" onclick={handleBackdropClick}>
		<div
			role="dialog"
			aria-modal="true"
			aria-labelledby="exec-terminal-modal-title"
			class="k-modal flex flex-col overflow-hidden transition-[width,max-width,height] duration-150 {isMaximized
				? 'h-[88vh] w-full max-w-[96vw]'
				: 'h-[68vh] min-h-[420px] w-full max-w-[920px]'}"
		>
			<!-- Modern Native Terminal Titlebar -->
			<div
				class="flex h-11 shrink-0 items-center justify-between gap-3 border-b border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] px-4"
			>
				<div class="flex min-w-0 items-center gap-2.5">
					<span
						class="flex h-6 w-6 shrink-0 items-center justify-center rounded-[6px] border border-[var(--k-border)] bg-[var(--k-surface)] text-[var(--k-text-secondary)]"
					>
						<TerminalIcon size={12.5} strokeWidth={2} />
					</span>
					<span
						class="h-2 w-2 shrink-0 rounded-full {sessionStatus === 'running'
							? 'bg-[var(--k-running)]'
							: sessionStatus === 'connecting'
								? 'bg-[var(--k-paused)] animate-pulse'
								: sessionStatus === 'error'
									? 'bg-[var(--k-danger)]'
									: 'bg-[var(--k-text-muted)]/50'}"
						aria-hidden="true"
					></span>
					<h3
						id="exec-terminal-modal-title"
						class="truncate text-[13px] font-semibold tracking-tight text-[var(--k-text)]"
					>
						{containerName || 'Container'}
					</h3>

					<SegmentedControl
						options={shellOptions}
						bind:value={selectedShell}
						ariaLabel="Select container shell"
					/>
				</div>

				<div class="flex shrink-0 items-center gap-1">
					{#if isContainerRunning && (sessionStatus === 'exited' || sessionStatus === 'error')}
						<button
							type="button"
							class="k-btn btn-calm mr-1 h-7 px-2.5 text-[11.5px]"
							onclick={handleReconnect}
						>
							<RotateCcw size={11.5} />
							Reconnect
						</button>
					{/if}
					<button
						type="button"
						title="Copy selection (Ctrl+Shift+C)"
						aria-label="Copy selection"
						onclick={() => void copySelection()}
						class="flex h-7 w-7 items-center justify-center rounded-[6px] text-[var(--k-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)]"
					>
						{#if justCopied}
							<Check size={13} class="text-[var(--k-running)]" />
						{:else}
							<Copy size={13} />
						{/if}
					</button>
					<button
						type="button"
						title="Clear terminal (Ctrl+L)"
						aria-label="Clear terminal"
						onclick={clearTerminalOutput}
						class="flex h-7 w-7 items-center justify-center rounded-[6px] text-[var(--k-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)]"
					>
						<Eraser size={13} />
					</button>
					{#if onOpenLogs}
						<button
							type="button"
							title="Open Container Logs"
							aria-label="Open Container Logs"
							onclick={onOpenLogs}
							class="flex h-7 w-7 items-center justify-center rounded-[6px] text-[var(--k-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)]"
						>
							<FileText size={13} />
						</button>
					{/if}
					<button
						type="button"
						title={isMaximized ? 'Restore terminal size' : 'Maximize terminal'}
						aria-label={isMaximized ? 'Restore terminal size' : 'Maximize terminal'}
						onclick={() => {
							isMaximized = !isMaximized;
						}}
						class="flex h-7 w-7 items-center justify-center rounded-[6px] text-[var(--k-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)]"
					>
						{#if isMaximized}
							<Minimize2 size={13} />
						{:else}
							<Maximize2 size={13} />
						{/if}
					</button>
					<button
						type="button"
						title="Close terminal"
						aria-label="Close terminal"
						class="flex h-7 w-7 items-center justify-center rounded-[6px] text-[var(--k-muted)] transition-colors hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)]"
						onclick={onClose}
					>
						<X size={14} />
					</button>
				</div>
			</div>

			<!-- Main xterm.js Canvas / Guard States -->
			<div
				class="relative flex min-h-0 flex-1 flex-col"
				style="background-color: {surfaceBg};"
				onclick={focusTerminal}
			>
				{#if !isContainerRunning}
					<div
						class="flex flex-1 flex-col items-center justify-center gap-3 bg-[var(--k-surface-solid)] p-6 text-center"
					>
						<span
							class="flex h-11 w-11 items-center justify-center rounded-xl bg-[var(--k-warning-soft)] text-[var(--k-warning)]"
						>
							<AlertTriangle size={20} />
						</span>
						<div class="max-w-[400px] space-y-1">
							<h3 class="text-[14px] font-semibold text-[var(--k-text-primary)]">
								Terminal Unavailable ({containerState})
							</h3>
							<p class="text-[12.5px] text-[var(--k-text-secondary)]">
								{errorMessage ?? 'Interactive exec requires a running container.'}
							</p>
						</div>
						<div class="flex items-center gap-2">
							{#if onOpenLogs}
								<button type="button" class="btn-primary" onclick={onOpenLogs}>
									<FileText size={14} />
									Open Container Logs
								</button>
							{/if}
							<button type="button" class="btn-calm" onclick={onClose}>Close</button>
						</div>
					</div>
				{:else}
					<div
						bind:this={terminalHostEl}
						data-pty-focus="true"
						class="h-full min-h-0 w-full flex-1 overflow-hidden px-4 py-3.5"
					></div>

					{#if sessionStatus === 'error' && errorMessage}
						<div
							role="alert"
							class="absolute inset-0 flex flex-col items-center justify-center gap-3 bg-[var(--k-surface-solid)] p-6 text-center"
						>
							<span
								class="flex h-11 w-11 items-center justify-center rounded-xl bg-[var(--k-danger-soft)] text-[var(--k-danger)]"
							>
								<AlertTriangle size={20} />
							</span>
							<div class="max-w-[440px] space-y-1">
								<h3 class="text-[14px] font-semibold text-[var(--k-text-primary)]">
									{errorCode === 'SHELL_NOT_FOUND'
										? 'Shell binary not found in container'
										: 'Failed to start interactive shell'}
								</h3>
								<p class="text-[12.5px] text-[var(--k-text-secondary)]">
									{#if errorCode === 'SHELL_NOT_FOUND'}
										<code>{selectedShell}</code> is not installed in this image (for example, a
										distroless or scratch container). Try switching shells or inspecting container
										logs instead.
									{:else}
										{errorMessage}
									{/if}
								</p>
							</div>
							<div class="flex flex-wrap items-center justify-center gap-2">
								{#if selectedShell === '/bin/bash'}
									<button
										type="button"
										class="btn-primary"
										onclick={() => {
											selectedShell = '/bin/sh';
										}}
									>
										Try sh
									</button>
								{:else}
									<button
										type="button"
										class="btn-calm"
										onclick={() => {
											selectedShell = '/bin/bash';
										}}
									>
										Try bash
									</button>
								{/if}
								{#if onOpenLogs}
									<button type="button" class="btn-calm" onclick={onOpenLogs}>
										<FileText size={14} />
										Open Logs
									</button>
								{/if}
								<button type="button" class="btn-calm" onclick={onClose}>Close</button>
							</div>
						</div>
					{/if}
				{/if}
			</div>

			<!-- Subtle Native PTY Status Bar -->
			<div
				class="font-keel-code flex h-7 shrink-0 items-center justify-between border-t border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] px-4 text-[11px] text-[var(--k-muted)] select-none"
			>
				<div class="flex items-center gap-2.5 truncate">
					<span>
						{sessionStatus === 'running'
							? `Connected · ${shortShell}`
							: sessionStatus === 'connecting'
								? `Connecting · ${shortShell}…`
								: sessionStatus === 'exited'
									? `Exited · ${shortShell}`
									: shortShell}
					</span>
					<span class="opacity-40">&middot;</span>
					<span class="tabular-nums opacity-75">{shortCid}</span>
				</div>
				<div class="hidden items-center gap-2.5 tabular-nums sm:flex">
					<span class="opacity-75">Ctrl+Shift+C Copy · Ctrl+Shift+V Paste</span>
					<span class="opacity-40">&middot;</span>
					<span>{termCols}&times;{termRows}</span>
				</div>
			</div>
		</div>
	</div>
{/if}
