<script lang="ts">
	type Status = {
		name: string;
		version: string;
		upstreams: number;
		active_sessions: number;
		auth_mode: string;
		transports: { stdio: boolean; http: boolean; unix: boolean; tcp: boolean };
	};

	type UpstreamStatus = {
		id: string;
		transport: string;
		enabled: boolean;
		auth: string;
		authorized: boolean;
		needs_auth: boolean;
		status: string;
		tools: number;
		last_error?: string;
	};

	type ProxyEvent = {
		kind: string;
		upstream_id?: string;
		message: string;
	};

	type CatalogTool = {
		exposed_name: string;
		upstream_id: string;
		original_name: string;
		description?: string | null;
	};

	type CatalogPrompt = {
		exposed_name: string;
		upstream_id: string;
		original_name: string;
		description?: string | null;
	};

	type CatalogResource = {
		exposed_uri: string;
		upstream_id: string;
		original_uri: string;
		name: string;
		description?: string | null;
	};

	type CatalogResourceTemplate = {
		exposed_uri_template: string;
		upstream_id: string;
		original_uri_template: string;
		name: string;
		description?: string | null;
	};

	type Catalog = {
		tools: CatalogTool[];
		prompts: CatalogPrompt[];
		resources: CatalogResource[];
		resource_templates: CatalogResourceTemplate[];
	};

	type CatalogTab = 'tools' | 'prompts' | 'resources' | 'templates';

	let status = $state<Status | null>(null);
	let upstreams = $state<UpstreamStatus[]>([]);
	let catalog = $state<Catalog | null>(null);
	let catalogTab = $state<CatalogTab>('tools');
	let catalogQuery = $state('');
	let configToml = $state<string | null>(null);
	let showConfig = $state(false);
	let events = $state<{ time: string; kind: string; message: string }[]>([]);
	let error = $state<string | null>(null);
	let authRequired = $state(false);
	let bearerInput = $state('');
	let bearerToken = $state('');
	let busyUpstream = $state<string | null>(null);
	let loadingCount = $state(0);
	let loading = $derived(loadingCount > 0);
	let loadInFlight = false;
	let reloadTimer: ReturnType<typeof setTimeout> | null = null;

	function normalizeCatalogText(value: string | null | undefined): string {
		return (value ?? '').toLowerCase().replace(/[\s_]+/g, '-');
	}

	function matchesQuery(...values: Array<string | null | undefined>): boolean {
		const query = normalizeCatalogText(catalogQuery.trim());
		if (!query) {
			return true;
		}
		return values.some((value) => normalizeCatalogText(value).includes(query));
	}

	const filteredTools = $derived(
		(catalog?.tools ?? []).filter((item) =>
			matchesQuery(item.exposed_name, item.original_name, item.upstream_id, item.description)
		)
	);
	const filteredPrompts = $derived(
		(catalog?.prompts ?? []).filter((item) =>
			matchesQuery(item.exposed_name, item.original_name, item.upstream_id, item.description)
		)
	);
	const filteredResources = $derived(
		(catalog?.resources ?? []).filter((item) =>
			matchesQuery(item.exposed_uri, item.original_uri, item.name, item.upstream_id, item.description)
		)
	);
	const filteredTemplates = $derived(
		(catalog?.resource_templates ?? []).filter((item) =>
			matchesQuery(
				item.exposed_uri_template,
				item.original_uri_template,
				item.name,
				item.upstream_id,
				item.description
			)
		)
	);

	function pushLog(kind: string, message: string) {
		const time = new Date().toLocaleTimeString();
		events = [{ time, kind, message }, ...events].slice(0, 50);
	}

	function authHeaders(): HeadersInit {
		if (!bearerToken) {
			return {};
		}
		return { Authorization: `Bearer ${bearerToken}` };
	}

	async function apiFetch(path: string, init?: RequestInit): Promise<Response> {
		const headers = new Headers(init?.headers ?? {});
		for (const [key, value] of Object.entries(authHeaders())) {
			headers.set(key, value);
		}
		const response = await fetch(path, { ...init, headers });
		if (response.status === 401) {
			authRequired = true;
			throw new Error('Authentication required (401)');
		}
		authRequired = false;
		return response;
	}

	async function loadAll(force = false) {
		if (loadInFlight && !force) {
			return;
		}
		loadInFlight = true;
		loadingCount += 1;
		try {
			const [statusRes, upstreamsRes, catalogRes] = await Promise.all([
				apiFetch('/api/status'),
				apiFetch('/api/upstreams'),
				apiFetch('/api/catalog')
			]);
			if (!statusRes.ok) {
				throw new Error(`Status request failed: ${statusRes.status}`);
			}
			if (!upstreamsRes.ok) {
				throw new Error(`Upstreams request failed: ${upstreamsRes.status}`);
			}
			if (!catalogRes.ok) {
				throw new Error(`Catalog request failed: ${catalogRes.status}`);
			}
			status = await statusRes.json();
			upstreams = await upstreamsRes.json();
			catalog = await catalogRes.json();
			error = null;
		} catch (value) {
			error = value instanceof Error ? value.message : String(value);
		} finally {
			loadingCount -= 1;
			loadInFlight = false;
		}
	}

	function scheduleReload() {
		if (reloadTimer) {
			clearTimeout(reloadTimer);
		}
		reloadTimer = setTimeout(() => {
			reloadTimer = null;
			void loadAll();
		}, 500);
	}

	async function toggleConfig() {
		if (showConfig) {
			showConfig = false;
			return;
		}
		try {
			const res = await apiFetch('/api/config');
			if (!res.ok) {
				throw new Error(`Config request failed: ${res.status}`);
			}
			const body = (await res.json()) as { config: string };
			configToml = body.config;
			showConfig = true;
			error = null;
		} catch (value) {
			error = value instanceof Error ? value.message : String(value);
		}
	}

	async function authorizeUpstream(id: string) {
		busyUpstream = id;
		error = null;
		try {
			const res = await apiFetch(`/api/upstreams/${encodeURIComponent(id)}/authorize`, {
				method: 'POST'
			});
			const body = await res.json();
			if (!res.ok) {
				throw new Error(body.error ?? `Authorize failed: ${res.status}`);
			}
			pushLog('oauth_started', `Opening authorization URL for ${id}`);
			const popup = window.open(body.url, 'torii-oauth', 'width=640,height=760');
			if (!popup) {
				window.location.assign(body.url);
			}
		} catch (value) {
			const message = value instanceof Error ? value.message : String(value);
			error = message;
			pushLog('error', message);
		} finally {
			busyUpstream = null;
		}
	}

	async function logoutUpstream(id: string) {
		busyUpstream = id;
		error = null;
		try {
			const res = await apiFetch(`/api/upstreams/${encodeURIComponent(id)}/auth`, {
				method: 'DELETE'
			});
			if (!res.ok) {
				const body = await res.json().catch(() => ({}));
				throw new Error(body.error ?? `Logout failed: ${res.status}`);
			}
			pushLog('oauth_cleared', `Cleared credentials for ${id}`);
			await loadAll(true);
		} catch (value) {
			error = value instanceof Error ? value.message : String(value);
		} finally {
			busyUpstream = null;
		}
	}

	async function reconnectUpstream(id: string) {
		busyUpstream = id;
		error = null;
		try {
			const res = await apiFetch(`/api/upstreams/${encodeURIComponent(id)}/reconnect`, {
				method: 'POST'
			});
			const body = await res.json().catch(() => ({}));
			if (!res.ok) {
				throw new Error(body.error ?? `Reconnect failed: ${res.status}`);
			}
			pushLog('reconnect', `Reconnected ${id}`);
			await loadAll(true);
		} catch (value) {
			error = value instanceof Error ? value.message : String(value);
			await loadAll(true);
		} finally {
			busyUpstream = null;
		}
	}

	function applyToken(event: SubmitEvent) {
		event.preventDefault();
		bearerToken = bearerInput.trim();
		if (typeof sessionStorage !== 'undefined') {
			if (bearerToken) {
				sessionStorage.setItem('torii_token', bearerToken);
			} else {
				sessionStorage.removeItem('torii_token');
			}
		}
		void loadAll(true);
	}

	function statusBadgeClass(state: UpstreamStatus): string {
		if (!state.enabled || state.status === 'disabled') {
			return 'bg-slate-100 text-slate-600 ring-slate-300';
		}
		if (state.status === 'ready') {
			return 'bg-emerald-50 text-emerald-700 ring-emerald-200';
		}
		if (state.needs_auth || state.status === 'needs_auth') {
			return 'bg-amber-50 text-amber-800 ring-amber-200';
		}
		if (state.status === 'error') {
			return 'bg-rose-50 text-rose-700 ring-rose-200';
		}
		return 'bg-sky-50 text-sky-700 ring-sky-200';
	}

	$effect(() => {
		if (typeof sessionStorage !== 'undefined') {
			const saved = sessionStorage.getItem('torii_token');
			if (saved) {
				bearerToken = saved;
				bearerInput = saved;
			}
		}
		void loadAll();

		const onMessage = (event: MessageEvent) => {
			if (
				event.data &&
				typeof event.data === 'object' &&
				event.data.type === 'torii-oauth-complete'
			) {
				pushLog(
					event.data.ok ? 'oauth_completed' : 'oauth_error',
					event.data.ok
						? `OAuth completed for ${event.data.upstream}`
						: 'OAuth flow failed'
				);
				void loadAll(true);
			}
		};
		window.addEventListener('message', onMessage);

		let source: EventSource | null = null;
		if (!bearerToken) {
			source = new EventSource('/api/events');
			source.addEventListener('proxy', (event: MessageEvent) => {
				try {
					const parsed = JSON.parse(event.data) as ProxyEvent;
					pushLog(parsed.kind, parsed.message);
					if (
						parsed.kind === 'upstream_ready' ||
						parsed.kind === 'upstream_error' ||
						parsed.kind === 'upstream_needs_auth' ||
						parsed.kind.startsWith('oauth')
					) {
						scheduleReload();
					}
				} catch {
					return;
				}
			});
		}

		return () => {
			window.removeEventListener('message', onMessage);
			if (reloadTimer) {
				clearTimeout(reloadTimer);
				reloadTimer = null;
			}
			source?.close();
		};
	});
</script>

<svelte:head>
	<title>Torii MCP</title>
</svelte:head>

<div class="min-h-screen bg-slate-50 text-slate-900">
	<div class="mx-auto max-w-5xl space-y-6 px-4 py-8 sm:px-6">
		<header class="flex flex-wrap items-center justify-between gap-4 border-b border-slate-200 pb-5">
			<div>
				<div class="flex items-center gap-3">
					<h1 class="text-2xl font-semibold tracking-tight text-slate-900">
						{status ? status.name : 'Torii MCP'}
					</h1>
					{#if status}
						<span class="rounded-full bg-slate-200 px-2.5 py-0.5 text-xs font-medium text-slate-700">
							v{status.version}
						</span>
						<span class="rounded-full bg-teal-50 px-2.5 py-0.5 text-xs font-medium text-teal-800 ring-1 ring-teal-200">
							auth: {status.auth_mode}
						</span>
					{/if}
					{#if loading}
						<span class="inline-flex items-center gap-1.5 rounded-full bg-sky-50 px-2.5 py-0.5 text-xs font-medium text-sky-700 ring-1 ring-sky-200">
							<span class="h-2.5 w-2.5 animate-spin rounded-full border-2 border-sky-300 border-t-sky-700"></span>
							Loading…
						</span>
					{/if}
				</div>
				<p class="mt-1 text-sm text-slate-600">
					OAuth and status console. Configuration is managed in TOML files on disk.
				</p>
			</div>

			<div class="flex items-center gap-2">
				<button
					type="button"
					onclick={() => void toggleConfig()}
					class="rounded-md border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700 hover:bg-slate-50"
				>
					{showConfig ? 'Hide Config' : 'View Config'}
				</button>
				<button
					type="button"
					onclick={() => void loadAll(true)}
					disabled={loading}
					class="inline-flex items-center gap-2 rounded-md bg-slate-900 px-3 py-1.5 text-sm font-medium text-white hover:bg-slate-800 disabled:cursor-not-allowed disabled:opacity-60"
				>
					{#if loading}
						<span class="h-3 w-3 animate-spin rounded-full border-2 border-white/40 border-t-white"></span>
						Refreshing…
					{:else}
						Refresh
					{/if}
				</button>
			</div>
		</header>

		{#if authRequired}
			<form
				onsubmit={applyToken}
				class="rounded-lg border border-amber-200 bg-amber-50 p-4 shadow-xs"
			>
				<h2 class="text-sm font-semibold text-amber-900">Inbound Authentication Required</h2>
				<p class="mt-1 text-xs text-amber-800">
					This proxy requires a bearer token or JWT for API access.
				</p>
				<div class="mt-3 flex gap-2">
					<input
						type="password"
						bind:value={bearerInput}
						placeholder="Paste bearer token or JWT"
						class="block w-full rounded-md border-amber-300 bg-white text-sm focus:border-teal-600 focus:ring-teal-600"
					/>
					<button
						type="submit"
						class="shrink-0 rounded-md bg-amber-900 px-3 py-1.5 text-sm font-medium text-white hover:bg-amber-800"
					>
						Unlock
					</button>
				</div>
			</form>
		{/if}

		{#if error && !authRequired}
			<div
				role="alert"
				class="rounded-lg border border-rose-200 bg-rose-50 px-4 py-3 text-sm text-rose-800"
			>
				{error}
			</div>
		{/if}

		{#if status}
			<section class="grid grid-cols-2 gap-3 sm:grid-cols-4">
				{#each [
					['STDIO', status.transports.stdio],
					['HTTP', status.transports.http],
					['Unix', status.transports.unix],
					['TCP', status.transports.tcp]
				] as [label, enabled] (label)}
					<div class="rounded-lg border border-slate-200 bg-white px-4 py-3 shadow-xs">
						<div class="text-xs font-medium tracking-wide text-slate-500 uppercase">{label}</div>
						<div class="mt-1 flex items-center gap-2 text-sm font-semibold">
							<span
								class={`h-2 w-2 rounded-full ${enabled ? 'bg-emerald-500' : 'bg-slate-300'}`}
							></span>
							{enabled ? 'Enabled' : 'Disabled'}
						</div>
					</div>
				{/each}
			</section>
		{/if}

		{#if showConfig && configToml !== null}
			<section class="rounded-lg border border-slate-200 bg-white p-4 shadow-xs">
				<h2 class="text-sm font-semibold text-slate-800">Effective Configuration (Redacted)</h2>
				<pre class="mt-3 max-h-80 overflow-auto rounded-md bg-slate-900 p-4 text-xs text-slate-100">{configToml}</pre>
			</section>
		{/if}

		<section class="rounded-lg border border-slate-200 bg-white shadow-xs">
			<div class="border-b border-slate-200 px-4 py-3">
				<h2 class="text-base font-semibold text-slate-900">Upstreams</h2>
			</div>
			{#if upstreams.length === 0}
				<p class="px-4 py-6 text-sm text-slate-500">No upstreams configured in torii.toml.</p>
			{:else}
				<div class="divide-y divide-slate-200">
					{#each upstreams as upstream (upstream.id)}
						<div class="flex flex-wrap items-center justify-between gap-4 px-4 py-4">
							<div class="min-w-0 flex-1 space-y-1">
								<div class="flex flex-wrap items-center gap-2">
									<span class="font-mono text-sm font-semibold text-slate-900">{upstream.id}</span>
									<span class="rounded bg-slate-100 px-2 py-0.5 text-xs text-slate-700">
										{upstream.transport}
									</span>
									<span class="rounded bg-slate-100 px-2 py-0.5 text-xs text-slate-700">
										auth: {upstream.auth}
									</span>
									<span
										class={`rounded-full px-2.5 py-0.5 text-xs font-medium ring-1 ${statusBadgeClass(upstream)}`}
									>
										{upstream.status}
									</span>
									<span class="text-xs text-slate-500">{upstream.tools} tools</span>
								</div>
								{#if upstream.last_error}
									<p class="truncate text-xs text-rose-700">{upstream.last_error}</p>
								{/if}
							</div>

							<div class="flex flex-wrap items-center gap-2">
								{#if upstream.auth === 'oauth' && upstream.enabled}
									<button
										type="button"
										disabled={busyUpstream === upstream.id}
										onclick={() => void authorizeUpstream(upstream.id)}
										class="rounded-md bg-teal-700 px-3 py-1.5 text-xs font-medium text-white hover:bg-teal-600 disabled:opacity-50"
									>
										{upstream.authorized ? 'Re-authorize' : 'Authorize'}
									</button>
									{#if upstream.authorized}
										<button
											type="button"
											disabled={busyUpstream === upstream.id}
											onclick={() => void logoutUpstream(upstream.id)}
											class="rounded-md border border-slate-300 bg-white px-3 py-1.5 text-xs font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-50"
										>
											Clear Auth
										</button>
									{/if}
								{/if}
								{#if upstream.enabled}
									<button
										type="button"
										disabled={busyUpstream === upstream.id}
										onclick={() => void reconnectUpstream(upstream.id)}
										class="rounded-md border border-slate-300 bg-white px-3 py-1.5 text-xs font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-50"
									>
										Reconnect
									</button>
								{/if}
							</div>
						</div>
					{/each}
				</div>
			{/if}
		</section>

		<section class="rounded-lg border border-slate-200 bg-white shadow-xs">
			<div class="flex flex-wrap items-center justify-between gap-3 border-b border-slate-200 px-4 py-3">
				<div>
					<h2 class="text-base font-semibold text-slate-900">Catalog</h2>
					<p class="text-xs text-slate-500">Aggregated from an active session snapshot.</p>
				</div>
				<input
					bind:value={catalogQuery}
					placeholder="Filter tools, prompts, resources..."
					class="w-full max-w-xs rounded-md border border-slate-300 px-3 py-1.5 text-xs text-slate-900 placeholder-slate-400"
				/>
			</div>
			<div class="flex flex-wrap gap-2 border-b border-slate-200 px-4 py-3 text-xs">
				<button
					type="button"
					onclick={() => (catalogTab = 'tools')}
					class={`rounded-md px-3 py-1.5 font-medium ${catalogTab === 'tools' ? 'bg-teal-700 text-white' : 'bg-slate-100 text-slate-700 hover:bg-slate-200'}`}
				>
					Tools ({filteredTools.length})
				</button>
				<button
					type="button"
					onclick={() => (catalogTab = 'prompts')}
					class={`rounded-md px-3 py-1.5 font-medium ${catalogTab === 'prompts' ? 'bg-teal-700 text-white' : 'bg-slate-100 text-slate-700 hover:bg-slate-200'}`}
				>
					Prompts ({filteredPrompts.length})
				</button>
				<button
					type="button"
					onclick={() => (catalogTab = 'resources')}
					class={`rounded-md px-3 py-1.5 font-medium ${catalogTab === 'resources' ? 'bg-teal-700 text-white' : 'bg-slate-100 text-slate-700 hover:bg-slate-200'}`}
				>
					Resources ({filteredResources.length})
				</button>
				<button
					type="button"
					onclick={() => (catalogTab = 'templates')}
					class={`rounded-md px-3 py-1.5 font-medium ${catalogTab === 'templates' ? 'bg-teal-700 text-white' : 'bg-slate-100 text-slate-700 hover:bg-slate-200'}`}
				>
					Templates ({filteredTemplates.length})
				</button>
			</div>

			{#if !catalog}
				<p class="px-4 py-5 text-sm text-slate-500">Loading catalog...</p>
			{:else if catalogTab === 'tools'}
				{#if filteredTools.length === 0}
					<p class="px-4 py-5 text-sm text-slate-500">No tools loaded (open an MCP session or connect an upstream first).</p>
				{:else}
					<ul class="max-h-96 divide-y divide-slate-100 overflow-auto">
						{#each filteredTools as item (item.exposed_name)}
							<li class="px-4 py-3">
								<div class="flex flex-wrap items-center gap-2">
									<span class="font-mono text-sm font-semibold text-slate-900">{item.exposed_name}</span>
									<span class="rounded bg-slate-100 px-2 py-0.5 text-xs text-slate-700">{item.upstream_id}</span>
									{#if item.original_name !== item.exposed_name}
										<span class="text-xs text-slate-400">← {item.original_name}</span>
									{/if}
								</div>
								{#if item.description}
									<p class="mt-1 text-xs text-slate-600">{item.description}</p>
								{/if}
							</li>
						{/each}
					</ul>
				{/if}
			{:else if catalogTab === 'prompts'}
				{#if filteredPrompts.length === 0}
					<p class="px-4 py-5 text-sm text-slate-500">No prompts loaded.</p>
				{:else}
					<ul class="max-h-96 divide-y divide-slate-100 overflow-auto">
						{#each filteredPrompts as item (item.exposed_name)}
							<li class="px-4 py-3">
								<div class="flex flex-wrap items-center gap-2">
									<span class="font-mono text-sm font-semibold text-slate-900">{item.exposed_name}</span>
									<span class="rounded bg-slate-100 px-2 py-0.5 text-xs text-slate-700">{item.upstream_id}</span>
									{#if item.original_name !== item.exposed_name}
										<span class="text-xs text-slate-400">← {item.original_name}</span>
									{/if}
								</div>
								{#if item.description}
									<p class="mt-1 text-xs text-slate-600">{item.description}</p>
								{/if}
							</li>
						{/each}
					</ul>
				{/if}
			{:else if catalogTab === 'resources'}
				{#if filteredResources.length === 0}
					<p class="px-4 py-5 text-sm text-slate-500">No resources loaded.</p>
				{:else}
					<ul class="max-h-96 divide-y divide-slate-100 overflow-auto">
						{#each filteredResources as item (item.exposed_uri)}
							<li class="px-4 py-3">
								<div class="flex flex-wrap items-center gap-2">
									<span class="font-mono text-sm font-semibold text-slate-900">{item.name}</span>
									<span class="rounded bg-slate-100 px-2 py-0.5 text-xs text-slate-700">{item.upstream_id}</span>
								</div>
								<p class="mt-1 break-all font-mono text-xs text-slate-500">{item.exposed_uri}</p>
								{#if item.original_uri !== item.exposed_uri}
									<p class="mt-1 break-all text-xs text-slate-400">← {item.original_uri}</p>
								{/if}
								{#if item.description}
									<p class="mt-1 text-xs text-slate-600">{item.description}</p>
								{/if}
							</li>
						{/each}
					</ul>
				{/if}
			{:else if filteredTemplates.length === 0}
				<p class="px-4 py-5 text-sm text-slate-500">No resource templates loaded.</p>
			{:else}
				<ul class="max-h-96 divide-y divide-slate-100 overflow-auto">
					{#each filteredTemplates as item (item.exposed_uri_template)}
						<li class="px-4 py-3">
							<div class="flex flex-wrap items-center gap-2">
								<span class="font-mono text-sm font-semibold text-slate-900">{item.name}</span>
								<span class="rounded bg-slate-100 px-2 py-0.5 text-xs text-slate-700">{item.upstream_id}</span>
							</div>
							<p class="mt-1 break-all font-mono text-xs text-slate-500">{item.exposed_uri_template}</p>
							{#if item.original_uri_template !== item.exposed_uri_template}
								<p class="mt-1 break-all text-xs text-slate-400">← {item.original_uri_template}</p>
							{/if}
							{#if item.description}
								<p class="mt-1 text-xs text-slate-600">{item.description}</p>
							{/if}
						</li>
					{/each}
				</ul>
			{/if}
		</section>

		<section class="rounded-lg border border-slate-200 bg-white shadow-xs">
			<div class="border-b border-slate-200 px-4 py-3">
				<h2 class="text-base font-semibold text-slate-900">Live Events</h2>
			</div>
			{#if events.length === 0}
				<p class="px-4 py-5 text-sm text-slate-500">Waiting for proxy and OAuth events...</p>
			{:else}
				<ul class="max-h-64 divide-y divide-slate-100 overflow-auto text-xs">
					{#each events as item, index (index)}
						<li class="flex items-center gap-3 px-4 py-2">
							<span class="shrink-0 font-mono text-slate-400">{item.time}</span>
							<span class="shrink-0 rounded bg-slate-100 px-1.5 py-0.5 font-mono text-slate-700">
								{item.kind}
							</span>
							<span class="text-slate-700">{item.message}</span>
						</li>
					{/each}
				</ul>
			{/if}
		</section>
	</div>
</div>
