<script lang="ts">
	import { tick } from 'svelte';
	import { AlertCircle, Plus, Trash2 } from 'lucide-svelte';
	import CopySqlButton from '$lib/components/shared/CopySqlButton.svelte';
	import CustomDropdown, { type DropdownOption } from '$lib/components/shared/CustomDropdown.svelte';
	import ToggleSwitch from '$lib/components/shared/ToggleSwitch.svelte';
	import type {
		DbEngine,
		DdlColumnDefault,
		DdlColumnSpec,
		DdlColumnType
	} from '$lib/ipc/contracts';
	import { dbStore } from '$lib/stores/databases.svelte';
	import { navStore, OVERLAY_PRIORITY } from '$lib/stores/navigation.svelte';

	type ColumnTypeKind = DdlColumnType['kind'];
	type ColumnDefaultKind = DdlColumnDefault['kind'];

	interface DraftColumn {
		id: number;
		name: string;
		typeKind: ColumnTypeKind;
		varcharLen: number;
		nullable: boolean;
		isPrimaryKey: boolean;
		defaultKind: ColumnDefaultKind;
		defaultBool: boolean;
		defaultInt: string;
		defaultLiteral: string;
	}

	const TYPE_OPTIONS: readonly DropdownOption<ColumnTypeKind>[] = [
		{ value: 'bigInt', label: 'BigInt' },
		{ value: 'integer', label: 'Integer' },
		{ value: 'text', label: 'Text' },
		{ value: 'varchar', label: 'Varchar(N)' },
		{ value: 'boolean', label: 'Boolean' },
		{ value: 'numeric', label: 'Numeric' },
		{ value: 'timestampTz', label: 'TimestampTz' },
		{ value: 'uuid', label: 'UUID' },
		{ value: 'jsonb', label: 'JSON / JSONB' },
		{ value: 'blob', label: 'Blob / Bytea' }
	];

	const DEFAULT_OPTIONS: readonly DropdownOption<ColumnDefaultKind>[] = [
		{ value: 'none', label: 'None' },
		{ value: 'now', label: 'Now (Timestamp)' },
		{ value: 'uuidGen', label: 'UUID Generator' },
		{ value: 'bool', label: 'Boolean' },
		{ value: 'int', label: 'Integer' },
		{ value: 'literal', label: 'Text Literal' }
	];

	const BOOL_VALUE_OPTIONS: readonly DropdownOption<'true' | 'false'>[] = [
		{ value: 'true', label: 'true' },
		{ value: 'false', label: 'false' }
	];

	let nextColId = 1;
	let tableName = $state<string>('');
	let schemaName = $state<string>('public');
	let ifNotExists = $state<boolean>(false);
	let columns = $state<DraftColumn[]>([]);
	let tableInputEl = $state<HTMLInputElement | null>(null);

	const engine = $derived(dbStore.activeConnection?.engine);
	const isPostgres = $derived(engine === 'postgres');
	const isSqlite = $derived(engine === 'sqlite' || engine === 'libsql');
	const isMongodb = $derived(engine === 'mongodb');

	function makeDefaultColumns(): DraftColumn[] {
		nextColId = 2;
		return [
			{
				id: 1,
				name: 'id',
				typeKind: 'bigInt',
				varcharLen: 255,
				nullable: false,
				isPrimaryKey: true,
				defaultKind: 'none',
				defaultBool: false,
				defaultInt: '0',
				defaultLiteral: ''
			}
		];
	}

	function addColumn(): void {
		const id = nextColId;
		nextColId += 1;
		columns = [
			...columns,
			{
				id,
				name: '',
				typeKind: 'text',
				varcharLen: 255,
				nullable: true,
				isPrimaryKey: false,
				defaultKind: 'none',
				defaultBool: false,
				defaultInt: '0',
				defaultLiteral: ''
			}
		];
	}

	function removeColumn(id: number): void {
		if (columns.length <= 1) return;
		columns = columns.filter((col) => col.id !== id);
	}

	function togglePrimaryKey(col: DraftColumn): void {
		col.isPrimaryKey = !col.isPrimaryKey;
		if (col.isPrimaryKey) {
			col.nullable = false;
		}
	}

	function toColumnType(col: DraftColumn): DdlColumnType {
		switch (col.typeKind) {
			case 'varchar': {
				const len = Math.max(1, Math.min(65535, Math.trunc(Number(col.varcharLen) || 255)));
				return { kind: 'varchar', value: len };
			}
			case 'text':
			case 'integer':
			case 'bigInt':
			case 'boolean':
			case 'numeric':
			case 'timestampTz':
			case 'uuid':
			case 'jsonb':
			case 'blob':
				return { kind: col.typeKind };
		}
	}

	function toColumnDefault(col: DraftColumn): DdlColumnDefault {
		switch (col.defaultKind) {
			case 'none':
				return { kind: 'none' };
			case 'now':
				return { kind: 'now' };
			case 'uuidGen':
				return { kind: 'uuidGen' };
			case 'bool':
				return { kind: 'bool', value: col.defaultBool };
			case 'int': {
				const parsed = Number.parseInt(col.defaultInt.trim(), 10);
				return { kind: 'int', value: Number.isNaN(parsed) ? 0 : parsed };
			}
			case 'literal':
				return { kind: 'literal', value: col.defaultLiteral };
		}
	}

	function quoteIdent(eng: DbEngine | undefined, raw: string): string {
		if (eng === 'mysql' || eng === 'mariadb') {
			return `\`${raw.replaceAll('`', '``')}\``;
		}
		return `"${raw.replaceAll('"', '""')}"`;
	}

	function previewTypeSql(eng: DbEngine | undefined, col: DraftColumn): string {
		if (col.typeKind === 'varchar') {
			return `VARCHAR(${Math.max(1, Math.min(65535, Math.trunc(Number(col.varcharLen) || 255)))})`;
		}
		const isMysql = eng === 'mysql' || eng === 'mariadb';
		switch (col.typeKind) {
			case 'text':
				return 'TEXT';
			case 'integer':
				return isMysql ? 'INT' : 'INTEGER';
			case 'bigInt':
				return 'BIGINT';
			case 'boolean':
				return isMysql ? 'TINYINT(1)' : 'BOOLEAN';
			case 'numeric':
				return isMysql ? 'DECIMAL(18, 4)' : 'NUMERIC';
			case 'timestampTz':
				return isMysql ? 'DATETIME(6)' : eng === 'sqlite' || eng === 'libsql' ? 'TEXT' : 'TIMESTAMPTZ';
			case 'uuid':
				return isMysql ? 'CHAR(36)' : eng === 'sqlite' || eng === 'libsql' ? 'TEXT' : 'UUID';
			case 'jsonb':
				return isMysql ? 'JSON' : eng === 'sqlite' || eng === 'libsql' ? 'TEXT' : 'JSONB';
			case 'blob':
				return eng === 'postgres' ? 'BYTEA' : 'BLOB';
		}
	}

	function previewDefaultSql(eng: DbEngine | undefined, col: DraftColumn): string | null {
		switch (col.defaultKind) {
			case 'none':
				return null;
			case 'now':
				return 'CURRENT_TIMESTAMP';
			case 'uuidGen':
				if (eng === 'postgres') return 'gen_random_uuid()';
				if (eng === 'mysql') return '(UUID())';
				if (eng === 'mariadb') return 'UUID()';
				return '(lower(hex(randomblob(16))))';
			case 'bool':
				if (eng === 'sqlite' || eng === 'libsql') return col.defaultBool ? '1' : '0';
				return col.defaultBool ? 'TRUE' : 'FALSE';
			case 'int': {
				const parsed = Number.parseInt(col.defaultInt.trim(), 10);
				return String(Number.isNaN(parsed) ? 0 : parsed);
			}
			case 'literal':
				if (eng === 'mysql' || eng === 'mariadb') {
					return `'${col.defaultLiteral.replaceAll('\\', '\\\\').replaceAll("'", "''")}'`;
				}
				return `'${col.defaultLiteral.replaceAll("'", "''")}'`;
		}
	}

	const validationError = $derived.by(() => {
		const trimmedTable = tableName.trim();
		if (!trimmedTable) return null;
		if (isMongodb) return null;
		if (columns.length === 0) return 'Add at least one column.';
		const seen = new Set<string>();
		for (const col of columns) {
			const cName = col.name.trim();
			if (!cName) return 'Every column must have a name.';
			const lower = cName.toLowerCase();
			if (seen.has(lower)) return `Duplicate column name "${cName}".`;
			seen.add(lower);
			if (col.typeKind === 'varchar') {
				const len = Number(col.varcharLen);
				if (!Number.isInteger(len) || len < 1 || len > 65535) {
					return `VARCHAR length for "${cName}" must be between 1 and 65535.`;
				}
			}
			if (col.defaultKind === 'int') {
				const parsed = Number(col.defaultInt.trim());
				if (col.defaultInt.trim() === '' || !Number.isInteger(parsed)) {
					return `Default integer for "${cName}" must be a whole number.`;
				}
			}
		}
		return null;
	});

	const sqlPreview = $derived.by(() => {
		const tName = tableName.trim() || (isMongodb ? 'new_collection' : 'new_table');
		if (isMongodb) {
			return `db.createCollection(${JSON.stringify(tName)});`;
		}
		const qTable = quoteIdent(engine, tName);
		const fq = isPostgres
			? `${quoteIdent(engine, schemaName.trim() || 'public')}.${qTable}`
			: qTable;

		const lines: string[] = [];
		const pkCols: string[] = [];
		for (const col of columns) {
			const qCol = quoteIdent(engine, col.name.trim() || 'column_name');
			let line = `    ${qCol} ${previewTypeSql(engine, col)}`;
			if (col.isPrimaryKey || !col.nullable) line += ' NOT NULL';
			const def = previewDefaultSql(engine, col);
			if (def !== null) line += ` DEFAULT ${def}`;
			if (col.isPrimaryKey) pkCols.push(qCol);
			lines.push(line);
		}
		if (pkCols.length > 0) {
			lines.push(`    PRIMARY KEY (${pkCols.join(', ')})`);
		}
		return `CREATE TABLE ${ifNotExists ? 'IF NOT EXISTS ' : ''}${fq} (\n${lines.join(',\n')}\n);`;
	});

	const canSubmit = $derived(
		Boolean(tableName.trim()) &&
			(isMongodb ||
				(columns.length > 0 && columns.every((c) => Boolean(c.name.trim())))) &&
			validationError === null &&
			!dbStore.executingDdl
	);

	$effect(() => {
		if (!dbStore.createTableModalOpen) return;
		tableName = '';
		schemaName = isPostgres ? 'public' : isSqlite ? 'main' : dbStore.selectedDatabase || '';
		ifNotExists = false;
		columns = makeDefaultColumns();

		const unregister = navStore.registerOverlay(
			'db-create-table-modal',
			OVERLAY_PRIORITY.FORM_MODAL,
			() => dbStore.closeCreateTableModal()
		);
		void tick().then(() => {
			tableInputEl?.focus();
		});
		return unregister;
	});

	function handleBackdropClick(event: MouseEvent): void {
		if (event.target === event.currentTarget && !dbStore.executingDdl) {
			dbStore.closeCreateTableModal();
		}
	}

	async function handleSubmit(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		if (!canSubmit) return;

		const specs: DdlColumnSpec[] = isMongodb
			? []
			: columns.map((col) => ({
					name: col.name.trim(),
					columnType: toColumnType(col),
					nullable: col.isPrimaryKey ? false : col.nullable,
					isPrimaryKey: col.isPrimaryKey,
					defaultValue: toColumnDefault(col)
				}));

		await dbStore.createTable({
			schema: isPostgres
				? schemaName.trim() || 'public'
				: isSqlite
					? 'main'
					: isMongodb
						? dbStore.selectedDatabase || 'admin'
						: null,
			tableName: tableName.trim(),
			columns: specs,
			ifNotExists: isMongodb ? false : ifNotExists
		});
	}
</script>

{#if dbStore.createTableModalOpen}
	<!-- svelte-ignore a11y_click_events_have_key_events -->
	<!-- svelte-ignore a11y_no_static_element_interactions -->
	<div class="k-modal-backdrop px-4" onclick={handleBackdropClick}>
		<div
			role="dialog"
			aria-modal="true"
			aria-labelledby="create-table-modal-title"
			class="k-modal w-full max-w-[780px] overflow-hidden flex flex-col max-h-[86vh]"
		>
			<div class="px-5 py-4 border-b border-[var(--k-border)] flex items-start justify-between gap-3">
				<div>
					<h2 id="create-table-modal-title" class="text-[15.5px] font-bold tracking-tight">
						{isMongodb ? 'Create Collection' : 'Create Table'}
					</h2>
					<p class="text-[12.5px] text-[var(--k-muted)] mt-0.5 leading-relaxed">
						{#if isMongodb}
							Create a new schemaless document collection in{' '}
						{:else}
							Define columns, primary keys, nullability, and safe defaults for{' '}
						{/if}
						<span class="font-keel-code">{dbStore.selectedDatabase || 'active database'}</span>.
					</p>
				</div>
				<button
					type="button"
					aria-label="Close modal"
					disabled={dbStore.executingDdl}
					onclick={() => dbStore.closeCreateTableModal()}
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
				<div class="p-5 space-y-4 overflow-y-auto k-vscroll text-[12.5px]">
					<div class="grid grid-cols-1 sm:grid-cols-3 gap-3 items-end">
						{#if isPostgres}
							<div class="space-y-1">
								<label for="create-table-schema" class="block text-[11.5px] text-[var(--k-muted)]">
									Schema
								</label>
								<input
									id="create-table-schema"
									type="text"
									bind:value={schemaName}
									placeholder="public"
									class="w-full px-2.5 py-1.5 rounded-[7px] bg-[var(--k-surface-solid)] border border-[var(--k-border-strong)] font-keel-code text-[12.5px] outline-none focus:border-[var(--k-text)]"
								/>
							</div>
						{/if}

						<div class="space-y-1 {isPostgres ? 'sm:col-span-1' : isMongodb ? 'sm:col-span-3' : 'sm:col-span-2'}">
							<label for="create-table-name" class="block text-[11.5px] text-[var(--k-muted)]">
								{isMongodb ? 'Collection Name' : 'Table Name'}
							</label>
							<input
								bind:this={tableInputEl}
								id="create-table-name"
								type="text"
								required
								bind:value={tableName}
								placeholder={isMongodb ? 'products' : 'users'}
								class="w-full px-2.5 py-1.5 rounded-[7px] bg-[var(--k-surface-solid)] border border-[var(--k-border-strong)] font-keel-code text-[12.5px] outline-none focus:border-[var(--k-text)]"
							/>
						</div>

						{#if !isMongodb}
							<div class="flex items-center justify-between gap-3 py-1.5 px-2.5 rounded-[7px] bg-[var(--k-surface-sub-solid)] border border-[var(--k-border)]">
								<span class="text-[12px] text-[var(--k-muted)]">IF NOT EXISTS</span>
								<ToggleSwitch bind:checked={ifNotExists} ariaLabel="Create table if not exists" />
							</div>
						{/if}
					</div>

					{#if !isMongodb}
					<div class="space-y-2">
						<div class="flex items-center justify-between">
							<span class="text-[11.5px] font-semibold uppercase tracking-wider text-[var(--k-muted)]">
								Columns ({columns.length})
							</span>
							<button
								type="button"
								onclick={addColumn}
								class="k-btn btn-calm h-7 px-2.5 text-[11.5px]"
							>
								<Plus size={12} />
								<span>Add Column</span>
							</button>
						</div>

						<div class="rounded-[8px] border border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] divide-y divide-[var(--k-border)]">
							{#each columns as col, idx (col.id)}
								<div class="p-2.5 space-y-2">
									<div class="grid grid-cols-12 gap-2 items-center">
										<div class="col-span-12 sm:col-span-3">
											<input
												type="text"
												bind:value={col.name}
												placeholder="column_name"
												aria-label="Column {idx + 1} name"
												class="w-full px-2 py-1.5 rounded-[6px] bg-[var(--k-surface-solid)] border border-[var(--k-border-strong)] font-keel-code text-[12px] outline-none focus:border-[var(--k-text)]"
											/>
										</div>

										<div class="col-span-7 sm:col-span-3">
											<CustomDropdown
												options={TYPE_OPTIONS}
												bind:value={col.typeKind}
												ariaLabel="Column {idx + 1} type"
												variant="field"
												class="w-full"
											/>
										</div>

										{#if col.typeKind === 'varchar'}
											<div class="col-span-5 sm:col-span-1">
												<input
													type="number"
													min="1"
													max="65535"
													bind:value={col.varcharLen}
													aria-label="Column {idx + 1} varchar length"
													class="w-full px-2 py-1.5 rounded-[6px] bg-[var(--k-surface-solid)] border border-[var(--k-border-strong)] tabular-nums text-[12px] outline-none focus:border-[var(--k-text)]"
												/>
											</div>
										{/if}

										<div class="col-span-6 {col.typeKind === 'varchar' ? 'sm:col-span-2' : 'sm:col-span-3'}">
											<CustomDropdown
												options={DEFAULT_OPTIONS}
												bind:value={col.defaultKind}
												ariaLabel="Column {idx + 1} default"
												variant="field"
												class="w-full"
											/>
										</div>

										<div class="col-span-4 sm:col-span-2 flex items-center gap-3 px-1">
											<label class="inline-flex items-center gap-1 text-[11.5px] select-none">
												<input
													type="checkbox"
													checked={col.isPrimaryKey}
													onchange={() => togglePrimaryKey(col)}
												/>
												<span>PK</span>
											</label>
											<label
												class="inline-flex items-center gap-1 text-[11.5px] select-none {col.isPrimaryKey
													? 'opacity-50'
													: ''}"
											>
												<input
													type="checkbox"
													disabled={col.isPrimaryKey}
													bind:checked={col.nullable}
												/>
												<span>Null</span>
											</label>
										</div>

										<div class="col-span-2 sm:col-span-1 flex justify-end">
											<button
												type="button"
												disabled={columns.length <= 1}
												onclick={() => removeColumn(col.id)}
												aria-label="Remove column {idx + 1}"
												class="w-7 h-7 rounded-[6px] flex items-center justify-center text-[var(--k-muted)] hover:text-[var(--k-danger)] hover:bg-[var(--k-danger-bg)] disabled:opacity-40 cursor-pointer"
											>
												<Trash2 size={13} />
											</button>
										</div>
									</div>

									{#if col.defaultKind === 'bool'}
										<div class="flex items-center gap-2 pl-1">
											<span class="text-[11px] text-[var(--k-muted)]">Default value:</span>
											<div class="w-28">
												<CustomDropdown
													options={BOOL_VALUE_OPTIONS}
													value={col.defaultBool ? 'true' : 'false'}
													ariaLabel="Column {idx + 1} boolean default"
													variant="field"
													onchange={(v) => {
														col.defaultBool = v === 'true';
													}}
													class="w-full"
												/>
											</div>
										</div>
									{:else if col.defaultKind === 'int'}
										<div class="flex items-center gap-2 pl-1">
											<span class="text-[11px] text-[var(--k-muted)]">Default integer:</span>
											<input
												type="text"
												bind:value={col.defaultInt}
												aria-label="Column {idx + 1} integer default"
												class="w-32 px-2 py-1 rounded-[6px] bg-[var(--k-surface-solid)] border border-[var(--k-border-strong)] font-keel-code text-[12px] outline-none focus:border-[var(--k-text)]"
											/>
										</div>
									{:else if col.defaultKind === 'literal'}
										<div class="flex items-center gap-2 pl-1">
											<span class="text-[11px] text-[var(--k-muted)]">Default literal:</span>
											<input
												type="text"
												bind:value={col.defaultLiteral}
												placeholder="pending"
												aria-label="Column {idx + 1} literal default"
												class="flex-1 max-w-[260px] px-2 py-1 rounded-[6px] bg-[var(--k-surface-solid)] border border-[var(--k-border-strong)] font-keel-code text-[12px] outline-none focus:border-[var(--k-text)]"
											/>
										</div>
									{/if}
								</div>
							{/each}
						</div>
					</div>
					{/if}

					<div class="space-y-1">
						<div class="flex items-center justify-between gap-2">
							<span class="text-[11.5px] text-[var(--k-muted)]">
								{isMongodb ? 'Command Preview' : 'SQL Preview'}
							</span>
							<CopySqlButton text={sqlPreview} ariaLabel="Copy SQL preview" />
						</div>
						<pre
							class="p-2.5 rounded-[7px] bg-[var(--k-surface-sub-solid)] border border-[var(--k-border)] font-keel-code text-[11.5px] text-[var(--k-text)] overflow-x-auto whitespace-pre-wrap break-words">{sqlPreview}</pre>
					</div>

					{#if validationError || dbStore.ddlError}
						<div
							role="alert"
							class="flex items-start gap-2 rounded-[7px] border border-[var(--k-danger-border)] bg-[var(--k-danger-bg)] px-3 py-2 text-[12px] text-[var(--k-danger)]"
						>
							<AlertCircle size={14} class="mt-0.5 shrink-0" />
							<span class="min-w-0 flex-1 break-words">{validationError ?? dbStore.ddlError}</span>
						</div>
					{/if}
				</div>

				<div
					class="px-5 py-3.5 border-t border-[var(--k-border)] bg-[var(--k-surface-sub-solid)] flex items-center justify-end gap-2 shrink-0"
				>
					<button
						type="button"
						disabled={dbStore.executingDdl}
						onclick={() => dbStore.closeCreateTableModal()}
						class="k-btn btn-calm px-3.5 py-1.5 text-[12.5px]"
					>
						Cancel
					</button>
					<button
						type="submit"
						disabled={!canSubmit}
						class="k-btn btn-primary px-3.5 py-1.5 text-[12.5px]"
					>
						{dbStore.executingDdl ? 'Creating…' : isMongodb ? 'Create Collection' : 'Create Table'}
					</button>
				</div>
			</form>
		</div>
	</div>
{/if}
