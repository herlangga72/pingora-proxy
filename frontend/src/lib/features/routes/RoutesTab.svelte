<script>
  import RouteEditor from './RouteEditor.svelte';
  import { blankRouteDraft, buildUpstream, draftFromRoute, routeMode, validateDraft } from './routes';

  let { routes = $bindable({}), upstreams = {}, toast = () => {} } = $props();

  let filter = $state('');
  let showEditor = $state(false);
  let editingHost = $state('');
  let draft = $state(blankRouteDraft());

  let filteredRoutes = $derived(
    Object.entries(routes)
      .filter(([h, u]) => {
        const haystack = `${h} ${u.description || ''} ${u.addr || ''} ${u.static_root || ''}`.toLowerCase();
        return !filter || haystack.includes(filter.toLowerCase());
      })
      .sort(([a], [b]) => a.localeCompare(b))
  );

  function formatAgo(unixSec) {
    if (!unixSec) return '—';
    const diff = Math.max(0, Math.floor(Date.now() / 1000) - unixSec);
    if (diff < 60) return `${diff}s ago`;
    if (diff < 3600) return `${Math.floor(diff / 60)}m ago`;
    return `${Math.floor(diff / 3600)}h ago`;
  }

  function openNewRoute() {
    editingHost = '';
    draft = blankRouteDraft();
    showEditor = true;
  }

  function editRoute(host, upstream) {
    editingHost = host;
    draft = draftFromRoute(host, upstream);
    showEditor = true;
  }

  async function saveRoute({ draft: value, mode }) {
    const validation = validateDraft(value, mode);
    if (validation) {
      toast(validation);
      return;
    }
    const host = value.host.trim();
    let upstream;
    try {
      upstream = buildUpstream(value, mode);
    } catch (err) {
      toast(err.message);
      return;
    }

    const res = await fetch('/api/routes', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ host, upstream })
    });
    if (!res.ok) {
      toast(await res.text());
      return;
    }
    if (editingHost && editingHost !== host) {
      await fetch('/api/routes', {
        method: 'DELETE',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ host: editingHost })
      });
    }
    const next = await fetch('/api/routes');
    if (next.ok) routes = await next.json();
    toast(`Saved ${host}`);
    showEditor = false;
  }

  async function delRoute(host) {
    if (!confirm(`Delete route ${host}?`)) return;
    const res = await fetch('/api/routes', {
      method: 'DELETE',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ host })
    });
    if (res.ok) {
      const next = { ...routes };
      delete next[host];
      routes = next;
      toast(`Deleted ${host}`);
    }
  }

  async function reprobe(host) {
    const res = await fetch('/api/routes/optimize', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ host })
    });
    if (res.ok) {
      if (routes[host]) routes = { ...routes, [host]: { ...routes[host], protocol: 'auto' } };
      toast(`Re-probing ${host} on next request`);
    }
  }

  async function purgeCache(host) {
    const res = await fetch('/api/cache/purge', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ host })
    });
    if (!res.ok) {
      toast(await res.text());
      return;
    }
    const result = await res.json();
    const total = (result.memory_purged ?? 0) + (result.s3_purged ?? 0);
    toast(
      result.s3_error
        ? `Purged ${result.memory_purged ?? 0} memory entries; S3: ${result.s3_error}`
        : `Purged ${total} cached entries for ${host}`
    );
  }
</script>

<div class="card">
  <div class="toolbar toolbar-row">
    <input bind:value={filter} placeholder="Filter host, upstream, or static directory..." class="inp search" />
    <button onclick={openNewRoute} class="btn primary">Add Upstream</button>
  </div>
  <table>
    <thead>
      <tr><th>Host / Purpose</th><th>Type / Target</th><th>Last Result</th><th class="right">Actions</th></tr>
    </thead>
    <tbody>
      {#each filteredRoutes as [h, u]}
        {@const st = upstreams[h]}
        {@const mode = routeMode(u)}
        <tr onclick={() => editRoute(h, u)} class="row-click">
          <td>
            <div class="bold">{h}</div>
            <div class="muted">{u.description || 'No description yet'}</div>
          </td>
          <td>
            {#if mode === 'static'}
              <span class="badge static">static</span>
              <span class="mono">{u.static_root}</span>
            {:else}
              <span class="mono">{u.addr}</span>
              <span class="badge">{u.tls ? 'TLS' : 'TCP'}</span>
              {#if u.wireguard}<span class="badge wg">WG</span>{/if}
              {#if u.backends?.length}<span class="badge">{u.backends.length} backends</span>{/if}
              {#if u.lb_mode}<span class="badge">{u.lb_mode}</span>{/if}
              {#if u.redirect_url}<span class="badge">redirect</span>{/if}
            {/if}
            {#if u.compression?.length}<span class="badge compression">{u.compression.join(' / ')}</span>{/if}
          </td>
          <td>
            {#if st}
              <span class="status" class:ok={st.ok} class:err={!st.ok}>{st.status}</span>
              <span class="muted">{formatAgo(st.last_seen_unix)}</span>
            {:else}
              <span class="muted">—</span>
            {/if}
          </td>
          <td class="right">
            {#if mode !== 'static'}
              <button onclick={(e) => { e.stopPropagation(); purgeCache(h); }} class="btn ghost">Purge cache</button>
            {/if}
            <button onclick={(e) => { e.stopPropagation(); reprobe(h); }} class="btn ghost">Re-probe</button>
            <button onclick={(e) => { e.stopPropagation(); delRoute(h); }} class="btn danger">Delete</button>
          </td>
        </tr>
      {/each}
    </tbody>
  </table>
</div>

{#if showEditor}
  <RouteEditor {draft} {editingHost} onSave={saveRoute} onClose={() => (showEditor = false)} />
{/if}
