<script lang="ts">
	import { onMount } from 'svelte';
	import { Activity, X } from 'lucide-svelte';
	import PageHeader from '$lib/components/layout/PageHeader.svelte';
	import EmptyState from '$lib/components/shared/EmptyState.svelte';
	import type { RadarMcpProcess, RadarPortEntry, RadarSource } from '$lib/ipc/contracts';
	import { devRadarStore, type RadarTab } from '$lib/stores/devRadar.svelte';
	import { navStore } from '$lib/stores/navigation.svelte';

	const HTTP_PORTS = new Set([80, 443, 3000, 3001, 4173, 5173, 8000, 8080, 8888]);

	// Mount 3-second real-time auto-refresh ONLY while this page is mounted & visible.
	// Auto-pauses immediately at 0% CPU on unmount or document.hidden.
	onMount(() => {
		return devRadarStore.startLiveSession();
	});

	const activeQuery = $derived(navStore.getPageFilter('dev-radar'));
	const normalizedQuery = $derived(activeQuery.trim().toLowerCase());

	const filteredPorts = $derived.by(() => {
		return devRadarStore.ports.filter((entry) => {
			if (!normalizedQuery) return true;
			return (
				String(entry.localPort).includes(normalizedQuery) ||
				entry.processName.toLowerCase().includes(normalizedQuery) ||
				entry.command.toLowerCase().includes(normalizedQuery) ||
				entry.source.toLowerCase().includes(normalizedQuery) ||
				entry.localAddress.toLowerCase().includes(normalizedQuery) ||
				String(entry.pid).includes(normalizedQuery)
			);
		});
	});

	const filteredServices = $derived.by(() => {
		if (!normalizedQuery) return devRadarStore.services;
		return devRadarStore.services.filter(
			(svc) =>
				String(svc.port).includes(normalizedQuery) ||
				svc.framework.toLowerCase().includes(normalizedQuery) ||
				svc.name.toLowerCase().includes(normalizedQuery) ||
				svc.url.toLowerCase().includes(normalizedQuery) ||
				svc.source.toLowerCase().includes(normalizedQuery) ||
				String(svc.pid).includes(normalizedQuery)
		);
	});

	const filteredMcp = $derived.by(() => {
		if (!normalizedQuery) return devRadarStore.mcpProcesses;
		return devRadarStore.mcpProcesses.filter((proc) => {
			const meta = classifyAiMcpDisplay(proc);
			return (
				String(proc.pid).includes(normalizedQuery) ||
				String(proc.ppid).includes(normalizedQuery) ||
				proc.name.toLowerCase().includes(normalizedQuery) ||
				proc.command.toLowerCase().includes(normalizedQuery) ||
				meta.category.toLowerCase().includes(normalizedQuery) ||
				meta.label.toLowerCase().includes(normalizedQuery) ||
				(proc.orphaned && 'orphaned'.includes(normalizedQuery))
			);
		});
	});

	const tabs = $derived<readonly { id: RadarTab; label: string }[]>([
		{
			id: 'ports',
			label: `Active Ports${devRadarStore.conflictCount ? ` (${devRadarStore.conflictCount})` : ''}`
		},
		{ id: 'services', label: 'Dev Services' },
		{
			id: 'mcp',
			label: `AI & MCP${devRadarStore.orphanCount ? ` (${devRadarStore.orphanCount})` : ''}`
		}
	]);

	let tabButtons: Array<HTMLButtonElement | null> = [];

	function handleTabKeydown(event: KeyboardEvent, index: number): void {
		if (event.key !== 'ArrowRight' && event.key !== 'ArrowLeft') return;
		event.preventDefault();
		const dir = event.key === 'ArrowRight' ? 1 : -1;
		const nextIdx = (index + dir + tabs.length) % tabs.length;
		const next = tabs[nextIdx];
		if (next) {
			devRadarStore.activeTab = next.id;
			tabButtons[nextIdx]?.focus();
		}
	}

	function isHttpPort(port: number): boolean {
		return HTTP_PORTS.has(Number(port));
	}

	function buildWebUrl(entry: RadarPortEntry): string {
		const scheme = entry.localPort === 443 || entry.localPort === 8443 ? 'https' : 'http';
		return `${scheme}://localhost:${entry.localPort}`;
	}

	function sourceLabel(source: RadarSource): string {
		if (source === 'docker') return 'Docker';
		if (source === 'wsl2') return 'WSL2';
		return 'Host';
	}

	function formatRamMb(mb: number): string {
		const rounded = Math.round(mb);
		return `${rounded.toLocaleString()} MB`;
	}

	type AiMcpCategory = 'AI Agent' | 'MCP Server' | 'AI Runtime' | 'LLM Runtime';

	interface AiMcpDisplayMeta {
		category: AiMcpCategory;
		label: string;
	}

	function exeStem(name: string): string {
		const base = name.trim().split(/[/\\]/).pop() ?? name.trim();
		return base.toLowerCase().replace(/\.exe$/, '');
	}

	function classifyAiMcpDisplay(proc: RadarMcpProcess): AiMcpDisplayMeta {
		const stem = exeStem(proc.name);
		const lowerCmd = proc.command.toLowerCase();

		// Specific MCP servers first
		if (lowerCmd.includes('chrome-devtools-mcp')) {
			return { category: 'MCP Server', label: 'chrome-devtools-mcp' };
		}
		if (lowerCmd.includes('figma-console-mcp')) {
			return { category: 'MCP Server', label: 'figma-console-mcp' };
		}
		if (stem === 'figcraft-cli' || lowerCmd.includes('figcraft-cli')) {
			return { category: 'MCP Server', label: 'figcraft-cli' };
		}
		if (lowerCmd.includes('playwright-mcp')) {
			return { category: 'MCP Server', label: 'playwright-mcp' };
		}
		if (lowerCmd.includes('supabase-mcp')) {
			return { category: 'MCP Server', label: 'supabase-mcp' };
		}
		if (lowerCmd.includes('figma-mcp')) {
			return { category: 'MCP Server', label: 'figma-mcp' };
		}
		if (lowerCmd.includes('linear-mcp')) {
			return { category: 'MCP Server', label: 'linear-mcp' };
		}
		if (lowerCmd.includes('fastmcp')) {
			return { category: 'MCP Server', label: 'fastmcp' };
		}
		if (lowerCmd.includes('context7')) {
			return { category: 'MCP Server', label: 'context7' };
		}
		if (lowerCmd.includes('sequential-thinking')) {
			return { category: 'MCP Server', label: 'sequential-thinking' };
		}
		const mcpPkgMatch = proc.command.match(/@modelcontextprotocol\/[a-zA-Z0-9._-]+/i);
		if (mcpPkgMatch) {
			return { category: 'MCP Server', label: mcpPkgMatch[0] };
		}

		// AI Agents & Conversations
		if (stem === 'agy') {
			return { category: 'AI Agent', label: 'Antigravity (agy)' };
		}
		if (stem === 'claude' || stem === 'claude-code' || lowerCmd.includes('claude-code')) {
			return { category: 'AI Agent', label: 'Claude Code' };
		}
		if (stem === 'codex' || lowerCmd.includes('@openai/codex')) {
			return { category: 'AI Agent', label: 'Codex CLI' };
		}
		if (stem === 'gemini' || stem === 'gemini-cli' || lowerCmd.includes('gemini-cli')) {
			return { category: 'AI Agent', label: 'Gemini CLI' };
		}
		if (stem === 'aider' || /\b-m\s+aider\b/.test(lowerCmd)) {
			return { category: 'AI Agent', label: 'Aider' };
		}
		if (stem === 'opencode') {
			return { category: 'AI Agent', label: 'OpenCode' };
		}
		if (stem === 'goose' || stem === 'goose-cli') {
			return { category: 'AI Agent', label: 'Goose' };
		}
		if (stem === 'copilot' || stem === 'copilot-agent' || lowerCmd.includes('github-copilot')) {
			return { category: 'AI Agent', label: 'GitHub Copilot' };
		}
		if (stem === 'cursor-agent' || lowerCmd.includes('cursor-agent')) {
			return { category: 'AI Agent', label: 'Cursor Agent' };
		}
		if (stem === 'windsurf') {
			return { category: 'AI Agent', label: 'Windsurf' };
		}
		if (stem === 'orca-server' || stem === 'orca') {
			return { category: 'AI Agent', label: 'Orca Agent' };
		}

		// AI & LLM Runtimes
		if (stem.startsWith('language_server_windows')) {
			return { category: 'AI Runtime', label: 'Antigravity Language Server' };
		}
		if (stem === 'ollama' || stem === 'ollama_llama_server' || lowerCmd.includes('ollama')) {
			return { category: 'LLM Runtime', label: 'Ollama' };
		}
		if (stem === 'lmstudio' || stem === 'lm-studio' || stem === 'lms') {
			return { category: 'LLM Runtime', label: 'LM Studio' };
		}
		if (stem === 'llama-server' || stem === 'llama-cli') {
			return { category: 'LLM Runtime', label: 'llama.cpp' };
		}
		if (stem === 'vllm') {
			return { category: 'LLM Runtime', label: 'vLLM' };
		}

		// Generic MCP fallback
		const mcpToken = proc.command
			.split(/\s+/)
			.map((tok) => tok.replace(/^["']|["']$/g, '').split(/[/\\]/).pop() ?? '')
			.find((seg) => /\bmcp\b|mcp-|_mcp|-mcp/i.test(seg));
		if (mcpToken || lowerCmd.includes('mcp')) {
			return { category: 'MCP Server', label: mcpToken || proc.name };
		}

		return { category: 'AI Agent', label: proc.name };
	}

	function categoryBadgeClass(category: AiMcpCategory): string {
		if (category === 'AI Agent') {
			return 'bg-[var(--k-surface-sub)] border border-[var(--k-border-strong)] text-[var(--k-text)] font-medium';
		}
		if (category === 'MCP Server') {
			return 'bg-[var(--k-surface-hover)] border border-[var(--k-border)] text-[var(--k-text-secondary)]';
		}
		return 'bg-[var(--k-surface-hover)] text-[var(--k-muted)]';
	}
</script>

<PageHeader title="Dev Radar" description="Active ports, local services, and orphaned MCP processes.">
	{#snippet actions()}
		<div class="flex items-center gap-3">
			{#if devRadarStore.report && !devRadarStore.wslOnline}
				<span
					class="text-[11px] font-medium px-2 py-0.5 rounded-[6px] bg-[var(--k-surface-hover)] text-[var(--k-muted)]"
					title="WSL2 is currently stopped; showing Windows Host and Docker ports"
				>
					WSL2 offline
				</span>
			{/if}

			<span
				class="inline-flex items-center gap-1.5 text-[11.5px] text-[var(--k-muted)] tabular-nums"
				title="Auto-refreshing every 3s while Dev Radar is visible; pauses at 0% CPU when hidden or closed"
			>
				<span
					class="w-1.5 h-1.5 rounded-full {devRadarStore.liveActive
						? 'bg-[var(--k-running)]'
						: 'bg-[var(--k-muted)]'}"
				></span>
				{devRadarStore.liveActive ? `Live · ${devRadarStore.lastScanLabel}` : 'Paused'}
			</span>

			<button
				type="button"
				class="k-btn btn-calm h-8 px-3.5 text-[12.5px]"
				disabled={devRadarStore.scanning}
				onclick={() => void devRadarStore.scan(true)}
			>
				{devRadarStore.scanning ? 'Scanning…' : 'Scan Now'}
			</button>
		</div>
	{/snippet}
</PageHeader>

<div class="flex-1 overflow-y-auto px-6 md:px-10 py-7 space-y-5 k-vscroll">
	<div class="flex flex-wrap items-center justify-between gap-3">
		<div
			role="radiogroup"
			aria-label="Dev Radar views"
			class="inline-flex items-center gap-1 p-0.5 rounded-[7px] bg-[var(--k-surface)] border border-[var(--k-border)] h-8"
		>
			{#each tabs as tab, idx (tab.id)}
				{@const active = devRadarStore.activeTab === tab.id}
				<button
					bind:this={tabButtons[idx]}
					type="button"
					role="radio"
					aria-checked={active}
					tabindex={active ? 0 : -1}
					onclick={() => {
						devRadarStore.activeTab = tab.id;
					}}
					onkeydown={(e) => handleTabKeydown(e, idx)}
					class="px-3 h-full rounded-[5px] text-[12px] transition-colors cursor-pointer {active
						? 'bg-[var(--k-row-selected)] text-[var(--k-text)] font-semibold'
						: 'text-[var(--k-muted)] hover:text-[var(--k-text)]'}"
				>
					{tab.label}
				</button>
			{/each}
		</div>

		<div class="flex items-center gap-2">
			{#if devRadarStore.activeTab === 'mcp' && devRadarStore.orphanCount > 1}
				<button
					type="button"
					class="k-btn btn-danger px-3 py-1.5 text-[12px]"
					disabled={devRadarStore.isBusy('bulk-orphans')}
					onclick={() => void devRadarStore.killAllOrphans()}
				>
					Kill All Orphans ({devRadarStore.orphanCount})
				</button>
			{/if}

			{#if activeQuery}
				<span
					class="inline-flex items-center gap-1.5 h-7 px-2.5 rounded-[7px] bg-[var(--k-surface)] border border-[var(--k-border)] text-[11.5px] text-[var(--k-muted)]"
				>
					<span>Filter:</span>
					<span class="font-medium text-[var(--k-text)]">"{activeQuery}"</span>
					<button
						type="button"
						aria-label="Clear Dev Radar filter"
						class="ml-0.5 w-4 h-4 rounded flex items-center justify-center text-[var(--k-muted)] hover:text-[var(--k-text)] hover:bg-[var(--k-surface-hover)]"
						onclick={() => navStore.clearPageFilter('dev-radar')}
					>
						<X size={10} />
					</button>
				</span>
			{/if}
		</div>
	</div>

	{#if devRadarStore.error}
		<div
			class="k-card px-4 py-2.5 border-[var(--k-danger-border)] bg-[var(--k-danger-bg)] flex items-center justify-between gap-3 text-[12px] text-[var(--k-danger)]"
		>
			<span>{devRadarStore.error}</span>
			<button
				type="button"
				class="k-btn btn-calm px-2.5 py-1 text-[11.5px]"
				onclick={() => void devRadarStore.scan(true)}
			>
				Retry
			</button>
		</div>
	{/if}

	<div class="k-card divide-y divide-[var(--k-border)] overflow-hidden">
		{#if devRadarStore.activeTab === 'ports'}
			{#if filteredPorts.length > 0}
				{#each filteredPorts as p (`${p.source}-${p.localPort}-${p.pid}-${p.containerId ?? ''}`)}
					{@const isDocker = p.source === 'docker' && Boolean(p.containerId)}
					{@const showOpen = isHttpPort(p.localPort) || p.isWebService}
					{@const conflictTarget = p.conflict ? devRadarStore.getConflictingContainer(p.localPort) : null}
					{@const conflictPeer = p.conflict ? devRadarStore.getConflictPeerName(p) : null}
					{@const rowBusy =
						isDocker && p.containerId
							? devRadarStore.isBusy(`ctr-${p.containerId}`)
							: devRadarStore.isBusy(`pid-${p.source}-${p.pid}`)}
					<div
						class="px-5 py-4 flex flex-wrap items-center justify-between gap-3 hover:bg-[var(--k-surface-sub)] transition-colors"
					>
						<div class="flex items-center gap-3 min-w-0">
							<span
								class="tabular-nums text-[13px] font-semibold px-2.5 py-1 rounded-[7px] bg-[var(--k-surface-sub)] border border-[var(--k-border)]"
							>
								:{p.localPort}
							</span>
							<div class="min-w-0">
								<div class="flex items-center gap-2 flex-wrap">
									<span class="text-[13.5px] font-semibold">{p.processName}</span>
									<span
										class="text-[11px] px-2 py-0.5 rounded-[6px] bg-[var(--k-surface-hover)] text-[var(--k-muted)]"
									>
										{sourceLabel(p.source)}
									</span>
									{#if p.conflict}
										<span
											class="text-[11px] font-medium px-2 py-0.5 rounded-[6px] bg-[var(--k-paused-bg)] text-[var(--k-paused)]"
										>
											{conflictPeer ? `Conflict with ${conflictPeer}` : 'Port Conflict'}
										</span>
									{/if}
									{#if p.isProtected}
										<span
											class="text-[11px] px-2 py-0.5 rounded-[6px] bg-[var(--k-surface-hover)] text-[var(--k-muted)]"
										>
											Protected
										</span>
									{/if}
								</div>
								<div class="text-[12px] text-[var(--k-muted)] tabular-nums mt-0.5">
									{p.localAddress}:{p.localPort} · PID {isDocker && p.containerId
										? `c:${p.containerId.slice(0, 6)}`
										: p.pid}
								</div>
							</div>
						</div>

						<div class="flex items-center gap-2">
							{#if showOpen}
								<button
									type="button"
									class="k-btn btn-calm px-3 py-1.5 text-[12.5px]"
									onclick={() => void devRadarStore.openWebService(buildWebUrl(p))}
								>
									Open
								</button>
							{/if}

							{#if p.conflict && (p.containerId || conflictTarget)}
								<button
									type="button"
									class="k-btn btn-calm px-3 py-1.5 text-[12.5px]"
									disabled={rowBusy}
									onclick={() => void devRadarStore.remapDockerConflict(p)}
								>
									Remap :{devRadarStore.suggestRemapPort(p.localPort)}
								</button>
							{/if}

							{#if isDocker}
								<button
									type="button"
									class="k-btn btn-calm px-3 py-1.5 text-[12.5px]"
									disabled={rowBusy}
									onclick={() => void devRadarStore.inspectDockerContainer(p)}
								>
									Inspect
								</button>
								<button
									type="button"
									class="k-btn btn-danger px-3 py-1.5 text-[12.5px]"
									disabled={rowBusy}
									onclick={() => void devRadarStore.stopDockerContainer(p)}
								>
									Stop
								</button>
							{:else if p.isProtected}
								<span class="text-[12px] text-[var(--k-muted)] px-2">System</span>
							{:else}
								<button
									type="button"
									class="k-btn btn-danger px-3 py-1.5 text-[12.5px]"
									disabled={rowBusy || p.pid === 0}
									title={p.pid === 0 ? 'Cannot kill anonymous WSL2 listener (PID 0)' : undefined}
									onclick={() =>
										void devRadarStore.killProcess(
											p.pid,
											p.processName,
											p.source,
											p.processStartTime
										)}
								>
									Kill
								</button>
							{/if}
						</div>
					</div>
				{/each}
			{:else}
				<EmptyState
					compact={true}
					title={activeQuery ? 'No matching active ports' : 'No active listening ports detected'}
					description={activeQuery
						? 'Try clearing your filter to view all listening host and WSL2 ports.'
						: 'Local dev servers and listening TCP ports across Windows and WSL2 will appear here.'}
				>
					{#snippet icon()}
						<Activity size={20} />
					{/snippet}
					{#snippet actions()}
						{#if activeQuery}
							<button
								type="button"
								class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
								onclick={() => navStore.clearPageFilter('dev-radar')}
							>
								Clear Filter
							</button>
						{/if}
					{/snippet}
				</EmptyState>
			{/if}
		{:else if devRadarStore.activeTab === 'services'}
			{#if filteredServices.length > 0}
				{#each filteredServices as s (`${s.source}-${s.pid}-${s.port}`)}
					{@const rowBusy = devRadarStore.isBusy(`pid-${s.source}-${s.pid}`)}
					<div
						class="px-5 py-4 flex flex-wrap items-center justify-between gap-3 hover:bg-[var(--k-surface-sub)] transition-colors"
					>
						<div class="min-w-0">
							<div class="text-[13.5px] font-semibold">
								{s.name}
								<span class="text-[12px] font-normal text-[var(--k-muted)] tabular-nums ml-1">
									PID {s.pid}
								</span>
							</div>
							<div class="text-[12px] text-[var(--k-muted)] tabular-nums truncate mt-0.5">
								<button
									type="button"
									class="font-keel-code text-[11.5px] hover:text-[var(--k-text)] transition-colors cursor-pointer"
									onclick={() => void devRadarStore.openWebService(s.url)}
								>
									{s.url}
								</button>
								<span> · {formatRamMb(s.memoryMb)} · {s.framework}</span>
							</div>
						</div>
						<button
							type="button"
							class="k-btn btn-danger px-3 py-1.5 text-[12.5px]"
							disabled={rowBusy}
							onclick={() =>
								void devRadarStore.killProcess(
									s.pid,
									s.name,
									s.source,
									s.processStartTime,
									s.name
								)}
						>
							Terminate
						</button>
					</div>
				{/each}
			{:else}
				<EmptyState
					compact={true}
					title={activeQuery ? 'No matching dev services' : 'No local dev services detected'}
					description={activeQuery
						? 'Try clearing your filter to view all detected dev servers.'
						: 'Running Vite, Next.js, Rust, Go, or Python web services appear here automatically.'}
				>
					{#snippet icon()}
						<Activity size={20} />
					{/snippet}
					{#snippet actions()}
						{#if activeQuery}
							<button
								type="button"
								class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
								onclick={() => navStore.clearPageFilter('dev-radar')}
							>
								Clear Filter
							</button>
						{/if}
					{/snippet}
				</EmptyState>
			{/if}
		{:else if filteredMcp.length > 0}
			{#each filteredMcp as a (`mcp-${a.pid}-${a.ppid}`)}
				{@const source = a.processStartTime !== null ? 'host' : 'wsl2'}
				{@const meta = classifyAiMcpDisplay(a)}
				{@const rowBusy =
					devRadarStore.isBusy(`pid-${source}-${a.pid}`) || devRadarStore.isBusy('bulk-orphans')}
				<div
					class="px-5 py-4 flex items-center justify-between gap-4 hover:bg-[var(--k-surface-sub)] transition-colors"
				>
					<div class="min-w-0 flex-1">
						<div class="flex items-center gap-2 flex-wrap">
							<span class="text-[13.5px] font-semibold truncate">{meta.label}</span>
							<span
								class="text-[11px] px-2 py-0.5 rounded-[6px] {categoryBadgeClass(meta.category)}"
							>
								{meta.category}
							</span>
							{#if a.orphaned}
								<span
									class="text-[11px] font-medium px-2 py-0.5 rounded-[6px] bg-[var(--k-danger-bg)] text-[var(--k-danger)]"
								>
									Orphaned
								</span>
							{/if}
						</div>
						<div class="text-[12px] text-[var(--k-muted)] tabular-nums mt-0.5">
							{a.name} · PID {a.pid} · Parent: {a.orphaned ? `dead (PID ${a.ppid})` : `PID ${a.ppid}`} · {formatRamMb(
								a.memoryMb
							)}
						</div>
						{#if a.command}
							<div
								class="font-keel-code text-[11.5px] text-[var(--k-muted)] truncate mt-1"
								title={a.command}
							>
								{a.command}
							</div>
						{/if}
					</div>
					<button
						type="button"
						class="k-btn btn-danger px-3 py-1.5 text-[12.5px] shrink-0"
						disabled={rowBusy}
						onclick={() =>
							void devRadarStore.killProcess(a.pid, a.name, source, a.processStartTime)}
					>
						Kill
					</button>
				</div>
			{/each}
		{:else}
			<EmptyState
				compact={true}
				title={activeQuery ? 'No matching AI or MCP processes' : 'No AI or MCP processes running'}
				description={activeQuery
					? 'Try clearing your filter to inspect all detected background processes.'
					: 'Orphaned or active MCP servers and AI agent workers will be surfaced here.'}
			>
				{#snippet icon()}
					<Activity size={20} />
				{/snippet}
				{#snippet actions()}
					{#if activeQuery}
						<button
							type="button"
							class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
							onclick={() => navStore.clearPageFilter('dev-radar')}
						>
							Clear Filter
						</button>
					{/if}
				{/snippet}
			</EmptyState>
		{/if}
	</div>
</div>
