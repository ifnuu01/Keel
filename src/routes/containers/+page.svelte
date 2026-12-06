<script lang="ts">
	import { page } from '$app/stores';
	import { onMount } from 'svelte';
	import PageHeader from '$lib/components/layout/PageHeader.svelte';
	import ComposeUpModal from '$lib/components/containers/ComposeUpModal.svelte';
	import ContainerInspector from '$lib/components/containers/ContainerInspector.svelte';
	import ContainerTable from '$lib/components/containers/ContainerTable.svelte';
	import EditRecreateModal from '$lib/components/containers/EditRecreateModal.svelte';
	import NewContainerModal from '$lib/components/containers/NewContainerModal.svelte';
	import ExecTerminalModal from '$lib/components/terminal/ExecTerminalModal.svelte';
	import LogsModal from '$lib/components/terminal/LogsModal.svelte';
	import SegmentedControl, {
		type SegmentOption
	} from '$lib/components/shared/SegmentedControl.svelte';
	import SplitPane from '$lib/components/shared/SplitPane.svelte';
	import type { ContainerState } from '$lib/ipc/contracts';
	import {
		containersStore,
		type ContainerStatusFilter,
		type ContainerStreamRequest
	} from '$lib/stores/containers.svelte';
	import { engineStore } from '$lib/stores/engine.svelte';
	import { navStore } from '$lib/stores/navigation.svelte';

	const filterOptions = $derived<readonly SegmentOption<ContainerStatusFilter>[]>([
		{ value: 'all', label: `All ${containersStore.containers.length}` },
		{ value: 'running', label: `Running ${containersStore.runningCount}` },
		{ value: 'stopped', label: `Stopped ${containersStore.stoppedCount}` }
	]);

	interface StreamModalTarget {
		containerId: string;
		containerName: string;
	}

	let logsModalTarget = $state<StreamModalTarget | null>(null);
	let terminalModalTarget = $state<StreamModalTarget | null>(null);

	const activeQuery = $derived(navStore.getPageFilter('containers'));
	const online = $derived(engineStore.engineOnline);
	const terminalContainerState = $derived<ContainerState>(
		containersStore.containers.find((c) => c.id === terminalModalTarget?.containerId)?.state ??
			'running'
	);

	function handleStreamRequest(req: ContainerStreamRequest): boolean {
		const target: StreamModalTarget = {
			containerId: req.containerId,
			containerName: req.containerName
		};
		if (req.kind === 'logs') {
			terminalModalTarget = null;
			logsModalTarget = target;
			return true;
		}
		if (req.kind === 'terminal') {
			logsModalTarget = null;
			terminalModalTarget = target;
			return true;
		}
		return false;
	}

	async function consumeHandoffs(): Promise<void> {
		const pendingRun = navStore.consumeRunImage();
		if (pendingRun) {
			containersStore.openNewContainerModal(pendingRun.image, pendingRun.suggestedName);
			return;
		}

		const pending = navStore.consumeContainerAction();
		if (pending) {
			await containersStore.applyPendingAction(pending);
			return;
		}

		const params = $page.url.searchParams;
		const runImage = params.get('runImage');
		if (runImage) {
			const suggestedName = params.get('name') ?? '';
			containersStore.openNewContainerModal(runImage, suggestedName);
			return;
		}

		const action = params.get('action');
		const inspectId = params.get('inspect') ?? params.get('containerId');

		if (action === 'new-container') {
			const image = params.get('image') ?? '';
			const suggestedName = params.get('name') ?? '';
			containersStore.openNewContainerModal(image, suggestedName);
			return;
		}

		if (action === 'edit-recreate' && inspectId) {
			const remapFrom = Number.parseInt(params.get('remapFrom') ?? '', 10);
			const remapTo = Number.parseInt(params.get('remapPort') ?? '', 10);
			await containersStore.applyPendingAction({
				type: 'edit-recreate',
				containerId: inspectId,
				remapFromPort: Number.isInteger(remapFrom) ? remapFrom : undefined,
				remapToPort: Number.isInteger(remapTo) ? remapTo : undefined
			});
			return;
		}

		if (inspectId) {
			await containersStore.applyPendingAction({
				type: 'inspect',
				containerId: inspectId
			});
		}
	}

	onMount(() => {
		const stopDelta = containersStore.startDeltaListener();
		const unregisterStream = containersStore.registerStreamController(handleStreamRequest);

		const onLogsEvent = (event: Event): void => {
			const detail = (event as CustomEvent<Partial<ContainerStreamRequest>>).detail;
			if (!detail?.containerId) return;
			event.preventDefault();
			handleStreamRequest({
				kind: 'logs',
				containerId: detail.containerId,
				containerName: detail.containerName ?? detail.containerId,
				composeProject: detail.composeProject ?? null,
				requestedAt: detail.requestedAt ?? Date.now()
			});
		};

		const onTerminalEvent = (event: Event): void => {
			const detail = (event as CustomEvent<Partial<ContainerStreamRequest>>).detail;
			if (!detail?.containerId) return;
			event.preventDefault();
			handleStreamRequest({
				kind: 'terminal',
				containerId: detail.containerId,
				containerName: detail.containerName ?? detail.containerId,
				composeProject: detail.composeProject ?? null,
				requestedAt: detail.requestedAt ?? Date.now()
			});
		};

		window.addEventListener('keel:open-container-logs', onLogsEvent);
		window.addEventListener('keel:open-container-terminal', onTerminalEvent);

		void containersStore.init().then(() => consumeHandoffs());
		return () => {
			window.removeEventListener('keel:open-container-logs', onLogsEvent);
			window.removeEventListener('keel:open-container-terminal', onTerminalEvent);
			unregisterStream();
			stopDelta();
		};
	});

	let wasEngineOnline = false;
	$effect(() => {
		const isOnline = engineStore.engineOnline;
		if (isOnline && !wasEngineOnline) {
			void containersStore.refresh(true);
		}
		wasEngineOnline = isOnline;
	});

	$effect(() => {
		if (!navStore.pendingRunImage) return;
		const pendingRun = navStore.consumeRunImage();
		if (pendingRun) {
			containersStore.openNewContainerModal(pendingRun.image, pendingRun.suggestedName);
		}
	});

	$effect(() => {
		if (!navStore.pendingContainerAction) return;
		const pending = navStore.consumeContainerAction();
		if (pending) {
			void containersStore.applyPendingAction(pending);
		}
	});
</script>

<PageHeader title="Containers" description="Local containers and Compose stacks.">
	{#snippet actions()}
		<SegmentedControl
			options={filterOptions}
			bind:value={containersStore.statusFilter}
			ariaLabel="Filter containers by state"
		/>

		<button
			type="button"
			class="k-btn btn-calm h-8 px-3 text-[12.5px]"
			disabled={!online}
			onclick={() => containersStore.openComposeUpModal()}
		>
			Compose Up
		</button>

		<button
			type="button"
			class="k-btn btn-primary h-8 px-3.5 text-[12.5px]"
			aria-label="New Container"
			disabled={!online}
			onclick={() => containersStore.openNewContainerModal()}
		>
			+ New
		</button>
	{/snippet}
</PageHeader>

{#if containersStore.inspectorDock === 'bottom'}
	<SplitPane
		direction="vertical"
		secondarySide="end"
		bind:secondarySize={containersStore.inspectorHeight}
		minSize={190}
		maxSize={480}
		collapsible={true}
		showCollapsedRail={Boolean(containersStore.selectedContainer)}
		collapsed={containersStore.inspectorCollapsed || !containersStore.selectedContainer}
		onToggleCollapse={() => containersStore.toggleInspector()}
		collapseLabel="Hide Inspector"
		expandLabel="Show Inspector"
		storageKey="keel.pane.containers.inspector.h"
		primaryClass="flex flex-col"
		secondaryClass="border-t border-[var(--k-border)]"
	>
		{#snippet primary()}
			<div class="k-vscroll min-w-0 flex-1 space-y-5 overflow-y-auto px-6 py-7 md:px-10">
				{#if activeQuery}
					<div class="flex items-center justify-between gap-2 px-1">
						<span
							class="inline-flex items-center gap-1.5 rounded-full border border-[var(--k-border)] bg-[var(--k-surface)] px-2.5 py-1 text-[11.5px] text-[var(--k-muted)]"
						>
							Filter: <span class="font-medium text-[var(--k-text)]">{activeQuery}</span>
							<button
								type="button"
								class="ml-0.5 hover:text-[var(--k-text)]"
								aria-label="Clear filter"
								onclick={() => navStore.clearPageFilter('containers')}
							>
								&times;
							</button>
						</span>
					</div>
				{/if}

				<ContainerTable />
			</div>
		{/snippet}

		{#snippet secondary()}
			<ContainerInspector />
		{/snippet}
	</SplitPane>
{:else}
	<SplitPane
		direction="horizontal"
		secondarySide="end"
		bind:secondarySize={containersStore.inspectorWidth}
		minSize={280}
		maxSize={520}
		collapsible={true}
		showCollapsedRail={Boolean(containersStore.selectedContainer)}
		collapsed={containersStore.inspectorCollapsed || !containersStore.selectedContainer}
		onToggleCollapse={() => containersStore.toggleInspector()}
		collapseLabel="Hide Inspector"
		expandLabel="Show Inspector"
		storageKey="keel.pane.containers.inspector"
		primaryClass="flex flex-col"
		secondaryClass="border-t border-[var(--k-border)] lg:border-t-0"
	>
		{#snippet primary()}
			<div class="k-vscroll min-w-0 flex-1 space-y-5 overflow-y-auto px-6 py-7 md:px-10">
				{#if activeQuery}
					<div class="flex items-center justify-between gap-2 px-1">
						<span
							class="inline-flex items-center gap-1.5 rounded-full border border-[var(--k-border)] bg-[var(--k-surface)] px-2.5 py-1 text-[11.5px] text-[var(--k-muted)]"
						>
							Filter: <span class="font-medium text-[var(--k-text)]">{activeQuery}</span>
							<button
								type="button"
								class="ml-0.5 hover:text-[var(--k-text)]"
								aria-label="Clear filter"
								onclick={() => navStore.clearPageFilter('containers')}
							>
								&times;
							</button>
						</span>
					</div>
				{/if}

				<ContainerTable />
			</div>
		{/snippet}

		{#snippet secondary()}
			<ContainerInspector />
		{/snippet}
	</SplitPane>
{/if}

<!-- Solid Opaque .k-modal Dialogs -->
<EditRecreateModal
	open={containersStore.editRecreateOpen}
	detail={containersStore.selectedDetail}
	remapHint={containersStore.editRecreateRemap}
	submitting={containersStore.submittingModal}
	onClose={() => containersStore.closeEditRecreateModal()}
	onSubmit={(id, patch) => containersStore.submitEditRecreate(id, patch)}
/>

<NewContainerModal
	open={containersStore.newContainerOpen}
	initialImage={containersStore.newContainerInitialImage}
	initialName={containersStore.newContainerInitialName}
	submitting={containersStore.submittingModal}
	onClose={() => containersStore.closeNewContainerModal()}
	onSubmit={(spec) => containersStore.submitCreateContainer(spec)}
/>

<ComposeUpModal
	open={containersStore.composeUpOpen}
	submitting={containersStore.submittingModal}
	onClose={() => containersStore.closeComposeUpModal()}
	onSubmit={(spec, buildImages) => containersStore.submitComposeUp(spec, buildImages)}
/>

<LogsModal
	open={logsModalTarget !== null}
	containerId={logsModalTarget?.containerId ?? ''}
	containerName={logsModalTarget?.containerName ?? ''}
	onClose={() => {
		logsModalTarget = null;
		containersStore.clearStreamRequest();
	}}
/>

<ExecTerminalModal
	open={terminalModalTarget !== null}
	containerId={terminalModalTarget?.containerId ?? ''}
	containerName={terminalModalTarget?.containerName ?? ''}
	containerState={terminalContainerState}
	onClose={() => {
		terminalModalTarget = null;
		containersStore.clearStreamRequest();
	}}
	onOpenLogs={() => {
		if (!terminalModalTarget) return;
		const next = { ...terminalModalTarget };
		terminalModalTarget = null;
		logsModalTarget = next;
	}}
/>
