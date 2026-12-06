<script lang="ts">
	import { tick } from 'svelte';
	import CustomDropdown, { type DropdownOption } from '$lib/components/shared/CustomDropdown.svelte';
	import ToggleSwitch from '$lib/components/shared/ToggleSwitch.svelte';
	import type { DbEngine, SslMode } from '$lib/ipc/contracts';
	import { dbStore } from '$lib/stores/databases.svelte';
	import { navStore, OVERLAY_PRIORITY } from '$lib/stores/navigation.svelte';

	const ENGINE_OPTIONS: readonly DropdownOption<DbEngine>[] = [
		{ value: 'postgres', label: 'PostgreSQL' },
		{ value: 'mysql', label: 'MySQL' },
		{ value: 'mariadb', label: 'MariaDB' },
		{ value: 'sqlite', label: 'SQLite File' },
		{ value: 'libsql', label: 'Turso / libSQL' },
		{ value: 'mongodb', label: 'MongoDB' },
		{ value: 'redis', label: 'Redis' }
	];

	const SSL_MODE_OPTIONS: readonly DropdownOption<SslMode>[] = [
		{ value: 'disable', label: 'Disable (Unencrypted)' },
		{ value: 'prefer', label: 'Prefer (TLS if available)' },
		{ value: 'require', label: 'Require (Encrypted)' },
		{ value: 'verify-ca', label: 'Verify CA (Trust CA cert)' },
		{ value: 'verify-full', label: 'Verify Full (CA + Hostname)' }
	];

	function defaultPortFor(eng: DbEngine): number {
		switch (eng) {
			case 'postgres':
				return 5432;
			case 'mysql':
			case 'mariadb':
				return 3306;
			case 'redis':
				return 6379;
			case 'libsql':
				return 8080;
			case 'mongodb':
				return 27017;
			case 'sqlite':
				return 0;
		}
	}

	let name = $state<string>('host-postgres');
	let engine = $state<DbEngine>('postgres');
	let host = $state<string>('127.0.0.1');
	let port = $state<number>(5432);
	let database = $state<string>('local_app');
	let username = $state<string>('postgres');
	let password = $state<string>('');
	let useAuth = $state<boolean>(true);
	let sslMode = $state<SslMode>('prefer');
	let caCertPath = $state<string>('');
	let submitting = $state<boolean>(false);
	let labelInputEl = $state<HTMLInputElement | null>(null);

	const isEditing = $derived(dbStore.editingConnection !== null);
	const isSqlite = $derived(engine === 'sqlite');
	const isLibsql = $derived(engine === 'libsql');
	const isMongodb = $derived(engine === 'mongodb');
	const isRedis = $derived(engine === 'redis');

	$effect(() => {
		if (!dbStore.connectionModalOpen) return;

		const existing = dbStore.editingConnection;
		if (existing) {
			name = existing.name;
			engine = existing.engine;
			host = existing.host || '127.0.0.1';
			port = existing.port || defaultPortFor(existing.engine);
			database = existing.database;
			username = existing.username;
			password = '';
			useAuth = existing.hasPassword || existing.engine !== 'sqlite';
			sslMode = existing.sslMode ?? 'prefer';
			caCertPath = existing.caCertPath ?? '';
		} else {
			name = 'host-postgres';
			engine = 'postgres';
			host = '127.0.0.1';
			port = 5432;
			database = 'local_app';
			username = 'postgres';
			password = '';
			useAuth = true;
			sslMode = 'prefer';
			caCertPath = '';
		}

		const unregister = navStore.registerOverlay(
			'db-connection-modal',
			OVERLAY_PRIORITY.FORM_MODAL,
			() => dbStore.closeConnectionModal()
		);
		void tick().then(() => {
			labelInputEl?.focus();
		});
		return unregister;
	});

	function handleEngineChange(next: DbEngine): void {
		engine = next;
		port = defaultPortFor(next);
		if (next === 'postgres') {
			if (!username) username = 'postgres';
			if (!database) database = 'local_app';
			useAuth = true;
		} else if (next === 'mysql' || next === 'mariadb') {
			if (!username || username === 'postgres') username = 'root';
			if (database === 'local_app') database = '';
			useAuth = true;
		} else if (next === 'redis') {
			username = '';
			database = '0';
			useAuth = false;
			if (sslMode === 'disable') sslMode = 'prefer';
		} else if (next === 'libsql') {
			username = '';
			database = 'main';
			useAuth = false;
			if (sslMode === 'disable') sslMode = 'prefer';
		} else if (next === 'mongodb') {
			username = '';
			database = 'admin';
			useAuth = false;
			if (sslMode === 'disable') sslMode = 'prefer';
		} else if (next === 'sqlite') {
			username = '';
			database = '';
			useAuth = false;
			sslMode = 'disable';
			caCertPath = '';
		} else if (sslMode === 'disable') {
			sslMode = 'prefer';
		}
	}

	function handleBackdropClick(event: MouseEvent): void {
		if (event.target === event.currentTarget && !submitting) {
			dbStore.closeConnectionModal();
		}
	}

	async function handleSubmit(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		if (submitting) return;
		submitting = true;
		try {
			await dbStore.saveManualConnection({
				id: dbStore.editingConnection?.id ?? null,
				name: name.trim(),
				engine,
				host: isSqlite ? 'localhost' : host.trim(),
				port: isSqlite ? 0 : Number(port) || defaultPortFor(engine),
				database: database.trim(),
				username: isSqlite || isLibsql ? '' : username.trim(),
				password: useAuth ? (password.length > 0 ? password : null) : '',
				sslMode: isSqlite ? 'disable' : sslMode,
				caCertPath: isSqlite ? null : caCertPath.trim() || null
			});
		} finally {
			submitting = false;
		}
	}
</script>

{#if dbStore.connectionModalOpen}
	<!-- svelte-ignore a11y_click_events_have_key_events -->
	<!-- svelte-ignore a11y_no_static_element_interactions -->
	<div class="k-modal-backdrop px-4" onclick={handleBackdropClick}>
		<div
			role="dialog"
			aria-modal="true"
			aria-labelledby="db-conn-modal-title"
			class="k-modal w-full max-w-[480px] overflow-hidden flex flex-col max-h-[86vh]"
		>
			<div class="px-5 py-4 border-b border-[var(--k-border)] flex items-start justify-between gap-3">
				<div>
					<h2 id="db-conn-modal-title" class="text-[15.5px] font-bold tracking-tight">
						{isEditing ? 'Edit Database Connection' : 'Add Database Connection'}
					</h2>
					<p class="text-[12.5px] text-[var(--k-muted)] mt-0.5 leading-relaxed">
						Connect to PostgreSQL, MySQL, MariaDB, Turso / libSQL, MongoDB, Redis, or a local SQLite file alongside Docker containers.
					</p>
				</div>
				<button
					type="button"
					aria-label="Close modal"
					onclick={() => dbStore.closeConnectionModal()}
					class="w-7 h-7 rounded-[7px] flex items-center justify-center text-[var(--k-muted)] hover:bg-[var(--k-surface-hover)] hover:text-[var(--k-text)] shrink-0 cursor-pointer"
				>
					<svg
						width="12"
						height="12"
						viewBox="0 0 12 12"
						fill="none"
						stroke="currentColor"
						stroke-width="1.4"
						stroke-linecap="round"
					>
						<path d="M2 2l8 8M10 2l-8 8" />
					</svg>
				</button>
			</div>

			<form onsubmit={handleSubmit} class="flex min-h-0 flex-1 flex-col">
				<div class="p-5 space-y-3.5 overflow-y-auto k-vscroll text-[12.5px]">
					<div class="space-y-1">
						<label for="ac-label" class="block text-[11.5px] text-[var(--k-muted)]">
							Connection Label
						</label>
						<input
							bind:this={labelInputEl}
							id="ac-label"
							type="text"
							required
							bind:value={name}
							placeholder="host-postgres"
							class="w-full px-2.5 py-1.5 rounded-[7px] bg-[var(--k-surface-solid)] border border-[var(--k-border-strong)] outline-none focus:border-[var(--k-text)]"
						/>
					</div>

					<div class="grid grid-cols-2 gap-3">
						<div class="space-y-1">
							<span class="block text-[11.5px] text-[var(--k-muted)]">Engine</span>
							<CustomDropdown
								options={ENGINE_OPTIONS}
								bind:value={engine}
								ariaLabel="Database engine"
								variant="field"
								onchange={handleEngineChange}
								class="w-full"
							/>
						</div>

						{#if !isSqlite}
							<div class="space-y-1">
								<label for="ac-port" class="block text-[11.5px] text-[var(--k-muted)]">
									Port
								</label>
								<input
									id="ac-port"
									type="number"
									min="1"
									max="65535"
									required
									bind:value={port}
									class="w-full px-2.5 py-1.5 rounded-[7px] bg-[var(--k-surface-solid)] border border-[var(--k-border-strong)] tabular-nums outline-none focus:border-[var(--k-text)]"
								/>
							</div>
						{:else}
							<div class="space-y-1">
								<span class="block text-[11.5px] text-[var(--k-muted)]">Mode</span>
								<div
									class="w-full px-2.5 py-1.5 rounded-[7px] bg-[var(--k-surface-sub-solid)] border border-[var(--k-border)] text-[12px] text-[var(--k-muted)]"
								>
									Local File
								</div>
							</div>
						{/if}
					</div>

					<div class="space-y-1">
						<label for="ac-db" class="block text-[11.5px] text-[var(--k-muted)]">
							{isSqlite
								? 'SQLite File Path'
								: isRedis
									? 'DB Index'
									: isLibsql
										? 'Database Name'
										: 'Database Name'}
						</label>
						<input
							id="ac-db"
							type="text"
							required={isSqlite}
							bind:value={database}
							placeholder={isSqlite
								? 'C:\\path\\to\\app.db or :memory:'
								: isRedis
									? '0'
									: isLibsql
										? 'main'
										: isMongodb
											? 'admin'
											: 'local_app'}
							class="w-full px-2.5 py-1.5 rounded-[7px] bg-[var(--k-surface-solid)] border border-[var(--k-border-strong)] outline-none focus:border-[var(--k-text)]"
						/>
					</div>

					{#if !isSqlite}
						<div class="grid grid-cols-1 gap-3 pt-0.5">
							<div class="space-y-1">
								<span class="block text-[11.5px] text-[var(--k-muted)]">SSL / TLS Mode</span>
								<CustomDropdown
									options={SSL_MODE_OPTIONS}
									bind:value={sslMode}
									ariaLabel="SSL mode"
									variant="field"
									class="w-full"
								/>
							</div>

							{#if sslMode !== 'disable'}
								<div class="space-y-1">
									<label for="ac-ca-cert" class="block text-[11.5px] text-[var(--k-muted)]">
										CA Certificate Path <span class="opacity-70">(optional PEM)</span>
									</label>
									<input
										id="ac-ca-cert"
										type="text"
										bind:value={caCertPath}
										placeholder="C:\certs\rds-ca-bundle.pem"
										class="w-full px-2.5 py-1.5 rounded-[7px] bg-[var(--k-surface-solid)] border border-[var(--k-border-strong)] font-keel-code text-[12px] outline-none focus:border-[var(--k-text)]"
									/>
								</div>
							{/if}
						</div>

						<details open={isEditing} class="pt-0.5">
							<summary
								class="text-[11.5px] text-[var(--k-muted)] cursor-pointer select-none hover:text-[var(--k-text)]"
							>
								Host &amp; authentication ({host}{username ? ` · ${username}` : ''})
							</summary>
							<div class="mt-3 space-y-3 pt-2 border-t border-[var(--k-border)]">
								<div class="grid {isLibsql ? 'grid-cols-1' : 'grid-cols-2'} gap-3">
									<div class="space-y-1">
										<label for="ac-host" class="block text-[11.5px] text-[var(--k-muted)]">
											{isLibsql ? 'Host / Endpoint URL' : 'Host'}
										</label>
										<input
											id="ac-host"
											type="text"
											required
											bind:value={host}
											placeholder={isLibsql
												? '127.0.0.1 or my-db.turso.io'
												: isMongodb
													? '127.0.0.1 or cluster.mongodb.net'
													: '127.0.0.1'}
											class="w-full px-2.5 py-1.5 rounded-[7px] bg-[var(--k-surface-solid)] border border-[var(--k-border-strong)] font-keel-code text-[12px] outline-none focus:border-[var(--k-text)]"
										/>
									</div>
									{#if !isLibsql}
										<div class="space-y-1">
											<label for="ac-user" class="block text-[11.5px] text-[var(--k-muted)]">
												Username
											</label>
											<input
												id="ac-user"
												type="text"
												bind:value={username}
												placeholder={isRedis ? 'default' : 'postgres'}
												class="w-full px-2.5 py-1.5 rounded-[7px] bg-[var(--k-surface-solid)] border border-[var(--k-border-strong)] font-keel-code text-[12px] outline-none focus:border-[var(--k-text)]"
											/>
										</div>
									{/if}
								</div>

								<div class="flex items-center justify-between gap-3 py-1">
									<span class="text-[12px] text-[var(--k-muted)]">
										{isLibsql ? 'Auth Token (optional for local sqld)' : 'Password Authentication'}
									</span>
									<ToggleSwitch
										bind:checked={useAuth}
										ariaLabel={isLibsql ? 'Enable Turso / libSQL auth token' : 'Enable password authentication'}
									/>
								</div>

								{#if useAuth}
									<div class="space-y-1">
										<label for="ac-pass" class="block text-[11.5px] text-[var(--k-muted)]">
											{isLibsql ? 'Auth Token' : 'Password'}
										</label>
										<input
											id="ac-pass"
											type="password"
											bind:value={password}
											placeholder={isEditing ? '•••••••• (unchanged)' : isLibsql ? 'Enter JWT auth token' : 'Enter password'}
											class="w-full px-2.5 py-1.5 rounded-[7px] bg-[var(--k-surface-solid)] border border-[var(--k-border-strong)] font-keel-code text-[12px] outline-none focus:border-[var(--k-text)]"
										/>
									</div>
								{/if}
							</div>
						</details>
					{/if}
				</div>

				<div
					class="px-5 py-3.5 border-t border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] flex items-center justify-end gap-2 shrink-0"
				>
					<button
						type="button"
						disabled={submitting}
						onclick={() => dbStore.closeConnectionModal()}
						class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
					>
						Cancel
					</button>
					<button
						type="submit"
						disabled={submitting || !name.trim()}
						class="k-btn btn-primary px-3.5 py-1.5 text-[12.5px]"
					>
						{submitting ? 'Saving…' : isEditing ? 'Save Changes' : 'Save & Connect'}
					</button>
				</div>
			</form>
		</div>
	</div>
{/if}
