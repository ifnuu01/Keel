<script lang="ts">
	import { listen, type UnlistenFn } from '@tauri-apps/api/event';
	import { Search, X } from 'lucide-svelte';
	import { tick } from 'svelte';
	import SegmentedControl, {
		type SegmentOption
	} from '$lib/components/shared/SegmentedControl.svelte';
	import {
		CONTAINER_LOGS_EVENT,
		CONTAINER_LOGS_STATUS_EVENT,
		keelClient,
		normalizeKeelError,
		type LogBatchEvent,
		type LogLine,
		type LogSeverity,
		type LogStreamStatusEvent
	} from '$lib/ipc/client';
	import { navStore, OVERLAY_PRIORITY } from '$lib/stores/navigation.svelte';

	type SeverityFilter = 'all' | LogSeverity;

	interface Props {
		open: boolean;
		containerId: string;
		containerName: string;
		onClose: () => void;
	}

	let { open, containerId, containerName, onClose }: Props = $props();

	const MAX_RING_LINES = 1_000;
	const DEFAULT_TAIL_LINES = 500;

	const severityOptions: readonly SegmentOption<SeverityFilter>[] = [
		{ value: 'all', label: 'All' },
		{ value: 'info', label: 'Info' },
		{ value: 'warn', label: 'Warn' },
		{ value: 'error', label: 'Error' }
	];

	let lines = $state<LogLine[]>([]);
	let droppedCount = $state<number>(0);
	let severityFilter = $state<SeverityFilter>('all');
	let searchQuery = $state<string>('');
	let follow = $state<boolean>(true);
	let streamStatus = $state<'connecting' | 'streaming' | 'ended' | 'error'>('connecting');
	let streamError = $state<string | null>(null);
	let copied = $state<boolean>(false);

	let viewportEl = $state<HTMLDivElement | null>(null);
	let activeSessionId: string | null = null;
	let copyTimer: ReturnType<typeof setTimeout> | null = null;

	const filteredLines = $derived.by<LogLine[]>(() => {
		const query = searchQuery.trim().toLowerCase();
		return lines.filter((line) => {
			if (severityFilter !== 'all' && line.severity !== severityFilter) {
				return false;
			}
			if (query) {
				const ts = formatTimestamp(line.timestamp);
				const hay = `${ts} ${line.severity} ${line.message}`.toLowerCase();
				if (!hay.includes(query)) return false;
			}
			return true;
		});
	});

	function formatTimestamp(ts: string | null): string {
		if (!ts) return '';
		const tIndex = ts.indexOf('T');
		if (tIndex === -1) return ts.slice(0, 8);
		const timePart = ts.slice(tIndex + 1).replace(/Z$/i, '');
		const dotIndex = timePart.indexOf('.');
		return dotIndex === -1 ? timePart.slice(0, 8) : timePart.slice(0, Math.min(8, dotIndex));
	}

	async function scrollToBottom(): Promise<void> {
		await tick();
		if (!viewportEl) return;
		viewportEl.scrollTop = viewportEl.scrollHeight;
	}

	function handleViewportScroll(): void {
		if (!viewportEl) return;
		const distanceFromBottom =
			viewportEl.scrollHeight - viewportEl.scrollTop - viewportEl.clientHeight;
		if (distanceFromBottom > 28) {
			if (follow) follow = false;
		} else if (!follow) {
			follow = true;
		}
	}

	function toggleFollow(): void {
		follow = !follow;
		if (follow) {
			void scrollToBottom();
		}
		navStore.pushToast({
			tone: 'info',
			title: follow ? 'Following live log tail' : 'Paused log tail follow'
		});
	}

	function clearBuffer(): void {
		lines = [];
		droppedCount = 0;
		navStore.pushToast({
			tone: 'info',
			title: `Cleared log buffer for ${containerName || 'container'}`
		});
	}

	async function copyVisibleLogs(): Promise<void> {
		if (filteredLines.length === 0) {
			navStore.pushToast({ tone: 'info', title: 'No logs to copy' });
			return;
		}
		const content = filteredLines
			.map((line) => {
				const ts = formatTimestamp(line.timestamp);
				return `${ts ? `${ts} ` : ''}[${line.severity}] ${line.message}`;
			})
			.join('\n');

		try {
			await navigator.clipboard.writeText(content);
			copied = true;
			if (copyTimer) clearTimeout(copyTimer);
			copyTimer = setTimeout(() => {
				copied = false;
			}, 1800);
			navStore.pushToast({
				tone: 'success',
				title: `Copied ${filteredLines.length} log line${filteredLines.length === 1 ? '' : 's'}`
			});
		} catch {
			navStore.pushToast({
				tone: 'warning',
				title: 'Clipboard unavailable',
				detail: 'Could not write log lines to clipboard.'
			});
		}
	}

	function handleBackdropClick(event: MouseEvent): void {
		if (event.target === event.currentTarget) {
			onClose();
		}
	}

	$effect(() => {
		if (!open || !containerId) return;

		let disposed = false;
		let unlistenLogs: UnlistenFn | null = null;
		let unlistenStatus: UnlistenFn | null = null;
		type PendingLogEvent =
			| { kind: 'logs'; payload: LogBatchEvent }
			| { kind: 'status'; payload: LogStreamStatusEvent };
		let pendingEvents: PendingLogEvent[] = [];

		lines = [];
		droppedCount = 0;
		severityFilter = 'all';
		searchQuery = '';
		follow = true;
		streamStatus = 'connecting';
		streamError = null;
		activeSessionId = null;

		const unregisterOverlay = navStore.registerOverlay(
			'logs-modal',
			OVERLAY_PRIORITY.LOGS_EXEC_MODAL,
			onClose
		);

		const applyLogBatch = (payload: LogBatchEvent): void => {
			const incoming = payload.lines;
			if (incoming.length === 0) return;

			const merged = [...lines, ...incoming];
			if (merged.length > MAX_RING_LINES) {
				const overflow = merged.length - MAX_RING_LINES;
				lines = merged.slice(overflow);
				droppedCount = Math.max(droppedCount + overflow, payload.droppedCount);
			} else {
				lines = merged;
				droppedCount = Math.max(droppedCount, payload.droppedCount);
			}

			if (follow) {
				void scrollToBottom();
			}
		};

		const applyLogStatus = (payload: LogStreamStatusEvent): void => {
			if (payload.status === 'started') {
				streamStatus = 'streaming';
			} else if (payload.status === 'error') {
				streamStatus = 'error';
				streamError = payload.message ?? 'Log stream encountered an error.';
			} else if (payload.status === 'ended' || payload.status === 'stopped') {
				streamStatus = 'ended';
			}
		};

		const startStream = async (): Promise<void> => {
			try {
				const fnLogs = await listen<LogBatchEvent>(CONTAINER_LOGS_EVENT, (event) => {
					if (disposed) return;
					if (!activeSessionId) {
						pendingEvents.push({ kind: 'logs', payload: event.payload });
						return;
					}
					if (event.payload.sessionId !== activeSessionId) {
						return;
					}
					applyLogBatch(event.payload);
				});
				if (disposed) {
					fnLogs();
					return;
				}
				unlistenLogs = fnLogs;

				const fnStatus = await listen<LogStreamStatusEvent>(
					CONTAINER_LOGS_STATUS_EVENT,
					(event) => {
						if (disposed) return;
						if (!activeSessionId) {
							pendingEvents.push({ kind: 'status', payload: event.payload });
							return;
						}
						if (event.payload.sessionId !== activeSessionId) {
							return;
						}
						applyLogStatus(event.payload);
					}
				);
				if (disposed) {
					fnStatus();
					return;
				}
				unlistenStatus = fnStatus;

				const started = await keelClient.startContainerLogs(containerId, DEFAULT_TAIL_LINES);
				if (disposed) {
					void keelClient.stopStream(started.sessionId).catch(() => {});
					return;
				}
				activeSessionId = started.sessionId;
				streamStatus = 'streaming';

				const buffered = pendingEvents;
				pendingEvents = [];
				for (const item of buffered) {
					if (item.payload.sessionId !== activeSessionId) continue;
					if (item.kind === 'logs') {
						applyLogBatch(item.payload);
					} else {
						applyLogStatus(item.payload);
					}
				}
			} catch (rawErr: unknown) {
				pendingEvents = [];
				if (disposed) return;
				const err = normalizeKeelError(rawErr);
				streamStatus = 'error';
				streamError = err.detail ? `${err.message} (${err.detail})` : err.message;
			}
		};

		void startStream();

		return () => {
			disposed = true;
			pendingEvents = [];
			unregisterOverlay();
			if (copyTimer) {
				clearTimeout(copyTimer);
				copyTimer = null;
			}
			if (unlistenLogs) {
				unlistenLogs();
				unlistenLogs = null;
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
			aria-labelledby="logs-modal-title"
			class="k-modal flex max-h-[82vh] w-full max-w-[760px] flex-col overflow-hidden"
		>
			<!-- Modal Header -->
			<div class="flex items-center justify-between gap-3 border-b border-[var(--k-border)] px-5 py-3.5">
				<div class="min-w-0">
					<h3
						id="logs-modal-title"
						class="flex items-center gap-2 text-[15px] font-bold tracking-tight text-[var(--k-text)]"
					>
						<span class="truncate">{containerName || 'Container'}</span>
						<span class="shrink-0 font-normal text-[var(--k-muted)]">/ Logs</span>
					</h3>
					<p class="mt-0.5 text-[12px] text-[var(--k-muted)]">
						Bounded ring-buffer stream (last 1,000 lines){droppedCount > 0
							? ` · ${droppedCount.toLocaleString()} older dropped`
							: ''}
					</p>
				</div>

				<button
					type="button"
					aria-label="Close logs"
					class="flex h-8 w-8 shrink-0 items-center justify-center rounded-[7px] text-[var(--k-muted)] hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)]"
					onclick={onClose}
				>
					<X size={14} />
				</button>
			</div>

			<!-- Toolbar -->
			<div
				class="flex flex-wrap items-center justify-between gap-2.5 border-b border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] px-5 py-2.5"
			>
				<div class="flex flex-wrap items-center gap-2">
					<div class="k-search-box w-[190px]">
						<Search size={12} class="k-search-ico" />
						<input
							type="text"
							bind:value={searchQuery}
							placeholder="Filter logs..."
							aria-label="Search logs"
						/>
						{#if searchQuery}
							<button
								type="button"
								aria-label="Clear log search"
								class="k-search-clear"
								onclick={() => {
									searchQuery = '';
								}}
							>
								<X size={11} />
							</button>
						{/if}
					</div>

					<SegmentedControl
						options={severityOptions}
						bind:value={severityFilter}
						ariaLabel="Filter logs by severity"
					/>
				</div>

				<div class="flex items-center gap-1.5">
					<button
						type="button"
						class="k-btn h-8 px-2.5 text-[11.5px] {follow ? 'btn-primary' : 'btn-calm'}"
						aria-pressed={follow}
						onclick={toggleFollow}
					>
						{follow ? 'Following' : 'Follow'}
					</button>
					<button
						type="button"
						class="k-btn btn-calm h-8 px-2.5 text-[11.5px]"
						disabled={filteredLines.length === 0}
						onclick={copyVisibleLogs}
					>
						{copied ? 'Copied' : 'Copy'}
					</button>
					<button
						type="button"
						class="k-btn btn-calm h-8 px-2.5 text-[11.5px]"
						disabled={lines.length === 0}
						onclick={clearBuffer}
					>
						Clear
					</button>
				</div>
			</div>

			{#if streamError}
				<div
					role="alert"
					class="border-b border-[var(--k-danger-border)] bg-[var(--k-danger-bg)] px-5 py-2 text-[12px] text-[var(--k-danger)]"
				>
					{streamError}
				</div>
			{/if}

			<!-- Log Viewport -->
			<div
				bind:this={viewportEl}
				onscroll={handleViewportScroll}
				class="k-vscroll flex-1 overflow-y-auto bg-[var(--k-surface-sub-solid)] p-4"
			>
				{#if filteredLines.length === 0}
					<div class="py-6 text-center text-[12.5px] text-[var(--k-muted)]">
						{#if streamStatus === 'connecting'}
							Connecting to container log stream...
						{:else if lines.length === 0}
							No log entries.
						{:else}
							No log lines match the active severity or search filter.
						{/if}
					</div>
				{:else}
					<div
						class="no-scrollbar font-keel-code space-y-1.5 overflow-x-auto text-[12px] leading-relaxed whitespace-nowrap"
					>
						{#each filteredLines as line (line.seq)}
							<div>
								{#if line.timestamp}
									<span class="text-[var(--k-muted)]">{formatTimestamp(line.timestamp)}</span>
								{/if}
								<span
									class={line.severity === 'error'
										? 'text-[var(--k-danger)]'
										: line.severity === 'warn'
											? 'text-[var(--k-paused)]'
											: 'text-[var(--k-muted)]'}
								>
									[{line.severity}]
								</span>
								<span class="text-[var(--k-text)]">{line.message}</span>
							</div>
						{/each}
					</div>
				{/if}
			</div>
		</div>
	</div>
{/if}
