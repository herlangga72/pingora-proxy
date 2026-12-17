<script>
  import { onMount } from 'svelte';

  let { stats = $bindable({}), toast = () => {} } = $props();
  let connQuery = $state('');
  let connResults = $state([]);
  let version = $state('');
  let upgrading = $state(false);
  let upgradeMsg = $state('');
  let releases = $state([]);
  let releasesError = $state('');
  let loadingReleases = $state(false);

  async function loadReleases() {
    loadingReleases = true;
    releasesError = '';
    try {
      const res = await fetch('/api/system/releases');
      if (res.ok) {
        const data = await res.json();
        releases = data.releases || [];
      } else {
        releasesError = (await res.text()) || 'Cannot load releases';
      }
    } catch (err) {
      releasesError = 'Cannot load releases';
    } finally {
      loadingReleases = false;
    }
  }

  onMount(async () => {
    const res = await fetch('/api/status');
    if (res.ok) {
      const s = await res.json();
      stats = {
        rssMb: s.rss_mb ?? 0,
        heapMb: s.heap_mb ?? 0,
        activeConns: s.active_conns ?? 0,
        totalReqs: s.total_reqs ?? 0,
        uptimeSecs: s.uptime_secs ?? 0,
        version: s.version ?? '',
        upstreams: s.upstreams ?? {}
      };
      version = s.version ?? '';
    }
    loadReleases();
  });

  async function upgrade(tag = '') {
    if (upgrading) return;
    upgrading = true;
    upgradeMsg = '';
    try {
      const res = await fetch('/api/system/upgrade', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(tag ? { tag } : {})
      });
      if (res.ok) {
        const data = await res.json();
        upgradeMsg = `Upgrade started (${data.tag || 'latest'}). The proxy will restart when the new binary is installed.`;
        toast('Upgrade started');
      } else {
        upgradeMsg = (await res.text()) || 'Upgrade failed';
        toast(upgradeMsg);
      }
    } catch (err) {
      upgradeMsg = 'Upgrade request failed';
      toast(upgradeMsg);
    } finally {
      upgrading = false;
    }
  }

  async function searchConnections() {
    if (!connQuery.trim()) return;
    const res = await fetch(`/api/connections?q=${encodeURIComponent(connQuery.trim())}`);
    if (res.ok) {
      connResults = await res.json();
      toast(connResults.length ? `${connResults.length} match(es)` : 'No matches');
    } else {
      toast(await res.text());
    }
  }
</script>

<div class="stats-grid">
  <div class="stat-card"><div class="stat-lbl">Active Connections</div><div class="stat-val">{stats.activeConns ?? 0}</div><div class="stat-sub">Total Requests: {stats.totalReqs ?? 0}</div></div>
  <div class="stat-card"><div class="stat-lbl">Proxy Heap (excl. UI)</div><div class="stat-val">{stats.heapMb ?? 0} MiB</div><div class="stat-sub">Total RSS: {stats.rssMb ?? 0} MiB</div></div>
  <div class="stat-card"><div class="stat-lbl">Uptime</div><div class="stat-val">{Math.floor((stats.uptimeSecs ?? 0) / 3600)}h {Math.floor(((stats.uptimeSecs ?? 0) % 3600) / 60)}m</div><div class="stat-sub">jemalloc + ArcSwap</div></div>
  <div class="stat-card"><div class="stat-lbl">TLS Auto-Renewal</div><div class="stat-val">Active (&lt; 30d)</div><div class="stat-sub">Google OAuth 2.0 (24h)</div></div>
</div>
<div class="card" style="margin-top:1rem">
  <div class="section-title">Server upgrade</div>
  <div class="muted" style="margin-bottom:.6rem">
    Current version: <strong>{version || 'unknown'}</strong>. Installs the latest GitHub release binary, verifies its checksum, then restarts the proxy.
  </div>
  <div class="toolbar-row">
    <button class="btn primary" onclick={() => upgrade()} disabled={upgrading}>
      {upgrading ? 'Starting upgrade...' : 'Upgrade to latest'}
    </button>
    <button class="btn ghost" onclick={loadReleases} disabled={loadingReleases}>
      {loadingReleases ? 'Loading...' : 'Refresh releases'}
    </button>
  </div>
  {#if upgradeMsg}
    <div class="muted" style="margin-top:.75rem">{upgradeMsg}</div>
  {/if}
  {#if releasesError}
    <div class="muted" style="margin-top:.75rem">{releasesError}</div>
  {:else if releases.length}
    <table style="margin-top:.75rem">
      <thead><tr><th>Release</th><th>Published</th><th class="right">Action</th></tr></thead>
      <tbody>
        {#each releases as rel}
          <tr>
            <td class="bold">{rel.tag}{#if rel.prerelease} <span class="muted">pre-release</span>{/if}</td>
            <td class="muted">{rel.published_at ? new Date(rel.published_at).toLocaleString() : ''}</td>
            <td class="right">
              <button class="btn ghost" onclick={() => upgrade(rel.tag)} disabled={upgrading}>Install {rel.tag}</button>
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  {/if}
</div>
<div class="card" style="margin-top:1rem">
  <div class="section-title">Connection lookup</div>
  <div class="muted" style="margin-bottom:.6rem">Search the private daily logs by opaque connection id, host, or URI.</div>
  <div class="toolbar-row">
    <input bind:value={connQuery} placeholder="connection id, host, or URI" class="inp search" onkeydown={(e) => e.key === 'Enter' && searchConnections()} />
    <button class="btn primary" onclick={searchConnections}>Search</button>
  </div>
  {#if connResults.length}
    <pre class="cmd" style="max-height:28rem;overflow:auto;margin-top:.75rem">{JSON.stringify(connResults, null, 2)}</pre>
  {:else}
    <div class="muted" style="margin-top:.75rem">No results loaded.</div>
  {/if}
</div>
