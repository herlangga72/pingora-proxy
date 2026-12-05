<script>
  import { onMount } from 'svelte';

  let activeTab = $state('routes');
  let routes = $state({});
  let certs = $state([]);
  let users = $state([]);
  let nodes = $state([]);
  let upstreams = $state({});
  let rssMb = $state(0);
  let heapMb = $state(0);
  let activeConns = $state(0);
  let totalReqs = $state(0);
  let uptimeSecs = $state(0);
  let filter = $state('');
  let host = $state('');
  let addr = $state('');
  let wireguard = $state(false);
  let tls = $state(false);
  let readTimeoutMs = $state(30000);
  let protocol = $state('auto');
  let cPat = $state('');
  let cCert = $state('');
  let cKey = $state('');
  let acmeDomain = $state('');
  let acmeEmail = $state('');
  let dnsProvider = $state('cloudflare');
  let dnsToken = $state('');
  let newEmail = $state('');
  let toastMsg = $state('');
  let nodeName = $state('');
  let nodeHost = $state('');
  let nodeWgIp = $state('10.8.0.');
  let nodePort = $state(18080);
  let nodeInstall = $state('');

  let isWildcard = $derived(acmeDomain.includes('*'));

  function toast(msg) {
    toastMsg = msg;
    setTimeout(() => (toastMsg = ''), 2500);
  }

  let filteredRoutes = $derived(
    Object.entries(routes)
      .filter(([h, u]) => !filter || h.toLowerCase().includes(filter.toLowerCase()) || u.addr.toLowerCase().includes(filter.toLowerCase()))
      .sort(([a], [b]) => a.localeCompare(b))
  );

  onMount(async () => {
    const [rRes, cRes, sRes, uRes, nRes] = await Promise.all([
      fetch('/api/routes'),
      fetch('/api/certs'),
      fetch('/api/status'),
      fetch('/api/users'),
      fetch('/api/nodes')
    ]);
    if (rRes.ok) routes = await rRes.json();
    if (cRes.ok) certs = await cRes.json();
    if (uRes.ok) users = await uRes.json();
    if (nRes.ok) nodes = await nRes.json();
    if (sRes.ok) {
      const s = await sRes.json();
      rssMb = s.rss_mb ?? 0;
      heapMb = s.heap_mb ?? 0;
      activeConns = s.active_conns ?? 0;
      totalReqs = s.total_reqs ?? 0;
      uptimeSecs = s.uptime_secs ?? 0;
      upstreams = s.upstreams ?? {};
    }
  });

  function formatAgo(unixSec) {
    if (!unixSec) return '—';
    const diff = Math.max(0, Math.floor(Date.now() / 1000) - unixSec);
    if (diff < 60) return `${diff}s ago`;
    if (diff < 3600) return `${Math.floor(diff / 60)}m ago`;
    return `${Math.floor(diff / 3600)}h ago`;
  }

  async function saveRoute() {
    if (!host.trim() || !addr.trim()) return;
    const h = host.trim();
    const a = addr.trim();
    const res = await fetch('/api/routes', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        host: h,
        upstream: { addr: a, wireguard, tls, read_timeout_ms: Number(readTimeoutMs) || 30000, protocol }
      })
    });
    if (res.ok) {
      routes = { ...routes, [h]: { addr: a, tls, read_timeout_ms: Number(readTimeoutMs) || 30000, wireguard, protocol } };
      toast(`Saved ${h}`);
      host = '';
      addr = '';
    }
  }

  async function delRoute(h) {
    const res = await fetch('/api/routes', {
      method: 'DELETE',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ host: h })
    });
    if (res.ok) {
      const next = { ...routes };
      delete next[h];
      routes = next;
      toast(`Deleted ${h}`);
    }
  }

  async function reprobe(h) {
    const res = await fetch('/api/routes/optimize', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ host: h })
    });
    if (res.ok) {
      if (routes[h]) routes = { ...routes, [h]: { ...routes[h], protocol: 'auto' } };
      toast(`Re-probing ${h} on next request`);
    }
  }

  function editRoute(h, u) {
    host = h;
    addr = u.addr;
    wireguard = !!u.wireguard;
    tls = !!u.tls;
    readTimeoutMs = u.read_timeout_ms || 30000;
    protocol = u.protocol || 'auto';
  }

  async function issueAcme() {
    if (!acmeDomain.trim() || !acmeEmail.trim()) return;
    if (isWildcard && !dnsToken.trim()) {
      toast('Wildcard cert requires a DNS API token');
      return;
    }
    toast(`Requesting Let's Encrypt cert for ${acmeDomain}...`);
    const res = await fetch('/api/certs/issue', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        domain: acmeDomain.trim(),
        email: acmeEmail.trim(),
        dns_provider: isWildcard ? dnsProvider : '',
        dns_token: isWildcard ? dnsToken.trim() : ''
      })
    });
    if (res.ok) {
      const cRes = await fetch('/api/certs');
      if (cRes.ok) certs = await cRes.json();
      toast(`Issued cert for ${acmeDomain}`);
      acmeDomain = '';
      dnsToken = '';
    } else {
      toast('Certbot failed (check DNS / token / port 80)');
    }
  }

  async function saveCert() {
    if (!cPat.trim() || !cCert.trim() || !cKey.trim()) return;
    const res = await fetch('/api/certs', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ pattern: cPat.trim(), cert_path: cCert.trim(), key_path: cKey.trim() })
    });
    if (res.ok) {
      certs = [...certs.filter((c) => c.pattern !== cPat.trim()), { pattern: cPat.trim(), cert_path: cCert.trim(), key_path: cKey.trim() }];
      toast(`Saved cert ${cPat.trim()}`);
      cPat = '';
      cCert = '';
      cKey = '';
    }
  }

  async function delCert(pattern) {
    const res = await fetch('/api/certs', {
      method: 'DELETE',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ pattern })
    });
    if (res.ok) {
      certs = certs.filter((c) => c.pattern !== pattern);
      toast(`Deleted cert ${pattern}`);
    }
  }

  async function addUser() {
    if (!newEmail.trim()) return;
    const email = newEmail.trim().toLowerCase();
    const res = await fetch('/api/users', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ email })
    });
    if (res.ok) {
      if (!users.includes(email)) users = [...users, email];
      toast(`Added ${email}`);
      newEmail = '';
    }
  }

  async function delUser(email) {
    const res = await fetch('/api/users', {
      method: 'DELETE',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ email })
    });
    if (res.ok) {
      users = users.filter((u) => u !== email);
      toast(`Removed ${email}`);
    } else {
      toast(await res.text());
    }
  }

  async function createNode() {
    if (!nodeWgIp.trim()) return;
    const res = await fetch('/api/nodes', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        name: nodeName.trim(),
        host: nodeHost.trim(),
        wg_ip: nodeWgIp.trim(),
        port: Number(nodePort) || 18080
      })
    });
    if (!res.ok) {
      toast(await res.text());
      return;
    }
    const data = await res.json();
    nodes = [...nodes, data.node];
    nodeInstall = data.install;
    nodeName = '';
    nodeHost = '';
    toast('Node created; copy the install command');
  }

  async function delNode(node) {
    const res = await fetch('/api/nodes', {
      method: 'DELETE',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ id: node.id })
    });
    if (res.ok) {
      nodes = nodes.filter((n) => n.id !== node.id);
      toast(`Deleted ${node.name}`);
    }
  }

  async function toggleNode(node) {
    const res = await fetch('/api/nodes/toggle', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ id: node.id, enabled: !node.enabled })
    });
    if (res.ok) {
      nodes = nodes.map((n) => (n.id === node.id ? { ...n, enabled: !n.enabled } : n));
    }
  }

  async function copyInstall() {
    try {
      await navigator.clipboard.writeText(nodeInstall);
      toast('Install command copied');
    } catch {
      toast('Copy failed; select the command manually');
    }
  }
</script>

<div class="shell">
  <aside class="sidebar">
    <div class="brand">
      <div class="dot"></div>
      <div>
        <div class="brand-title">PingoraOS</div>
        <div class="brand-sub">Edge Gateway</div>
      </div>
    </div>

    <nav class="nav">
      <button class:active={activeTab === 'routes'} onclick={() => (activeTab = 'routes')}>
        <span>Routes</span><span class="pill">{Object.keys(routes).length}</span>
      </button>
      <button class:active={activeTab === 'certs'} onclick={() => (activeTab = 'certs')}>
        <span>TLS Certs</span><span class="pill">{certs.length}</span>
      </button>
      <button class:active={activeTab === 'nodes'} onclick={() => (activeTab = 'nodes')}>
        <span>Nodes</span><span class="pill">{nodes.length}</span>
      </button>
      <button class:active={activeTab === 'users'} onclick={() => (activeTab = 'users')}>
        <span>Users</span><span class="pill">{users.length}</span>
      </button>
      <button class:active={activeTab === 'system'} onclick={() => (activeTab = 'system')}>
        <span>System</span>
      </button>
    </nav>

    <div class="sidebar-foot">
      <div class="mem-mini">Heap: {heapMb} MiB</div>
      <a href="/auth/logout" class="logout">Sign Out</a>
    </div>
  </aside>

  <div class="content">
    <header class="topbar">
      <h1>{activeTab === 'routes' ? 'Routing & Upstreams' : activeTab === 'certs' ? 'TLS Certificates' : activeTab === 'nodes' ? 'Edge Nodes' : activeTab === 'users' ? 'Access Control' : 'System Status'}</h1>
      {#if toastMsg}
        <div class="toast">{toastMsg}</div>
      {/if}
    </header>

    <main class="main">
      {#if activeTab === 'routes'}
        <div class="card">
          <div class="toolbar">
            <input bind:value={filter} placeholder="Filter host or upstream..." class="inp search" />
          </div>
          <div class="form-grid">
            <input bind:value={host} placeholder="Host (e.g. app.example.com)" class="inp" />
            <input bind:value={addr} placeholder="Upstream (e.g. 10.8.0.2:8080)" class="inp" />
            <input type="number" bind:value={readTimeoutMs} placeholder="Timeout ms" class="inp sm" />
            <select bind:value={protocol} class="inp sm">
              <option value="auto">Auto</option>
              <option value="h2">HTTP/2</option>
              <option value="h1">HTTP/1.1</option>
            </select>
            <label class="chk"><input type="checkbox" bind:checked={tls} /> TLS</label>
            <label class="chk"><input type="checkbox" bind:checked={wireguard} /> WG</label>
            <button onclick={saveRoute} class="btn primary">Save</button>
          </div>
          <table>
            <thead>
              <tr><th>Host</th><th>Upstream</th><th>Last Result</th><th class="right">Actions</th></tr>
            </thead>
            <tbody>
              {#each filteredRoutes as [h, u]}
                {@const st = upstreams[h]}
                <tr onclick={() => editRoute(h, u)} class="row-click">
                  <td class="bold">{h}</td>
                  <td>
                    <span class="mono">{u.addr}</span>
                    <span class="badge">{u.tls ? 'TLS' : 'TCP'}</span>
                    {#if u.wireguard}<span class="badge wg">WG</span>{/if}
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
                    <button onclick={(e) => { e.stopPropagation(); reprobe(h); }} class="btn ghost">Re-probe</button>
                    <button onclick={(e) => { e.stopPropagation(); delRoute(h); }} class="btn danger">Delete</button>
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {:else if activeTab === 'certs'}
        <div class="card">
          <div class="form-grid" style="padding-bottom:1rem;border-bottom:1px solid #1e293b;margin-bottom:1rem">
            <input bind:value={acmeDomain} placeholder="Domain (app.example.com or *.example.com)" class="inp" />
            <input bind:value={acmeEmail} placeholder="ACME Email" class="inp" />
            {#if isWildcard}
              <select bind:value={dnsProvider} class="inp sm warn">
                <option value="cloudflare">Cloudflare</option>
                <option value="digitalocean">DigitalOcean</option>
              </select>
              <input type="password" bind:value={dnsToken} placeholder="DNS API Token (required for *)" class="inp warn" />
            {/if}
            <button onclick={issueAcme} class="btn success">Issue Let's Encrypt</button>
          </div>
          <div class="form-grid">
            <input bind:value={cPat} placeholder="Pattern (*.example.com)" class="inp" />
            <input bind:value={cCert} placeholder="Cert path" class="inp" />
            <input bind:value={cKey} placeholder="Key path" class="inp" />
            <button onclick={saveCert} class="btn primary">Save Cert</button>
          </div>
          <table>
            <thead><tr><th>Pattern</th><th>Cert Path</th><th class="right">Action</th></tr></thead>
            <tbody>
              {#each certs as c}
                <tr>
                  <td class="bold">{c.pattern}</td>
                  <td class="mono muted">{c.cert_path}</td>
                  <td class="right"><button onclick={() => delCert(c.pattern)} class="btn danger">Delete</button></td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {:else if activeTab === 'nodes'}
        <div class="card">
          <div class="form-grid">
            <input bind:value={nodeName} placeholder="Node name (e.g. home-2)" class="inp" />
            <input bind:value={nodeHost} placeholder="Public host (e.g. node2.example.com)" class="inp" />
            <input bind:value={nodeWgIp} placeholder="WireGuard IP" class="inp sm" />
            <input type="number" bind:value={nodePort} placeholder="Port" class="inp sm" />
            <button onclick={createNode} class="btn primary">Add Node</button>
          </div>
          {#if nodeInstall}
            <div class="install-box">
              <div class="install-head">
                <span>Run on the node from the extracted bundle:</span>
                <button onclick={copyInstall} class="btn ghost">Copy</button>
              </div>
              <pre class="cmd">{nodeInstall}</pre>
              <div class="muted" style="margin-top:.4rem">The token is shown once. Add the WireGuard peer/config before or after this command.</div>
            </div>
          {/if}
          <table>
            <thead>
              <tr><th>Node</th><th>Host</th><th>WG Endpoint</th><th>Status</th><th>Routes</th><th>Last Seen</th><th class="right">Actions</th></tr>
            </thead>
            <tbody>
              {#each nodes as n}
                <tr>
                  <td class="bold">{n.name}<div class="muted">{n.id}</div></td>
                  <td class="mono">{n.host || '—'}</td>
                  <td class="mono">{n.wg_ip}:{n.port}</td>
                  <td>
                    <span class="status" class:ok={n.online} class:err={!n.online}>{n.online ? 'online' : 'offline'}</span>
                    {#if !n.enabled}<span class="badge">disabled</span>{/if}
                    <div class="muted">{n.hostname || ''} {n.version || ''}</div>
                  </td>
                  <td>{n.routes_count}</td>
                  <td class="muted">{formatAgo(n.last_seen_unix)}</td>
                  <td class="right">
                    <button onclick={() => toggleNode(n)} class="btn ghost">{n.enabled ? 'Disable' : 'Enable'}</button>
                    <button onclick={() => delNode(n)} class="btn danger">Delete</button>
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {:else if activeTab === 'users'}
        <div class="card">
          <div class="form-grid">
            <input bind:value={newEmail} placeholder="Google Email (e.g. teammate@example.com)" class="inp" />
            <button onclick={addUser} class="btn primary">Add User</button>
          </div>
          <table>
            <thead><tr><th>Authorized Email</th><th class="right">Action</th></tr></thead>
            <tbody>
              {#each users as u}
                <tr>
                  <td class="bold">{u}</td>
                  <td class="right"><button onclick={() => delUser(u)} class="btn danger">Remove</button></td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {:else}
        <div class="stats-grid">
          <div class="stat-card"><div class="stat-lbl">Active Connections</div><div class="stat-val">{activeConns}</div><div class="stat-sub">Total Requests: {totalReqs}</div></div>
          <div class="stat-card"><div class="stat-lbl">Proxy Heap (excl. UI)</div><div class="stat-val">{heapMb} MiB</div><div class="stat-sub">Total RSS: {rssMb} MiB</div></div>
          <div class="stat-card"><div class="stat-lbl">Uptime</div><div class="stat-val">{Math.floor(uptimeSecs / 3600)}h {Math.floor((uptimeSecs % 3600) / 60)}m</div><div class="stat-sub">jemalloc + ArcSwap</div></div>
          <div class="stat-card"><div class="stat-lbl">TLS Auto-Renewal</div><div class="stat-val">Active (&lt; 30d)</div><div class="stat-sub">Google OAuth 2.0 (24h)</div></div>
        </div>
      {/if}
    </main>
  </div>
</div>

<style>
  .shell { display: flex; min-height: 100vh; background: #090d16; color: #e2e8f0; font-family: system-ui, -apple-system, sans-serif; }
  .sidebar { width: 220px; background: #0f172a; border-right: 1px solid #1e293b; display: flex; flex-direction: column; padding: 1.25rem 1rem; }
  .brand { display: flex; align-items: center; gap: .75rem; padding: 0 .5rem 1.5rem; border-bottom: 1px solid #1e293b; }
  .dot { width: 10px; height: 10px; border-radius: 50%; background: #22c55e; box-shadow: 0 0 8px #22c55e; }
  .brand-title { font-weight: 700; font-size: 1rem; color: #fff; }
  .brand-sub { font-size: .75rem; color: #64748b; }
  .nav { display: flex; flex-direction: column; gap: .35rem; margin-top: 1.25rem; flex: 1; }
  .nav button { display: flex; justify-content: space-between; align-items: center; padding: .6rem .75rem; border-radius: 8px; border: none; background: transparent; color: #94a3b8; cursor: pointer; font-size: .9rem; font-weight: 500; text-align: left; }
  .nav button:hover { background: #1e293b; color: #f8fafc; }
  .nav button.active { background: #2563eb; color: #fff; }
  .pill { font-size: .75rem; padding: .1rem .45rem; border-radius: 999px; background: rgba(255,255,255,.12); }
  .sidebar-foot { border-top: 1px solid #1e293b; padding-top: 1rem; display: flex; justify-content: space-between; align-items: center; font-size: .8rem; }
  .mem-mini { color: #64748b; }
  .logout { color: #93c5fd; text-decoration: none; }
  .content { flex: 1; display: flex; flex-direction: column; min-width: 0; }
  .topbar { height: 60px; border-bottom: 1px solid #1e293b; padding: 0 1.75rem; display: flex; align-items: center; justify-content: space-between; background: #0b1120; }
  .topbar h1 { font-size: 1.1rem; font-weight: 600; margin: 0; color: #fff; }
  .toast { padding: .4rem .85rem; border-radius: 6px; background: #1e3a8a; color: #bfdbfe; font-size: .85rem; border: 1px solid #2563eb; }
  .main { padding: 1.5rem 1.75rem; }
  .card { background: #0f172a; border: 1px solid #1e293b; border-radius: 10px; padding: 1.25rem; overflow-x: auto; }
  .toolbar { margin-bottom: 1rem; }
  .form-grid { display: flex; gap: .5rem; flex-wrap: wrap; margin-bottom: 1.25rem; align-items: center; }
  .inp { flex: 1; min-width: 160px; padding: .5rem .75rem; border-radius: 6px; border: 1px solid #334155; background: #090d16; color: #f8fafc; font-size: .9rem; }
  .inp.sm { flex: 0 0 110px; min-width: 90px; }
  .inp.search { width: 100%; box-sizing: border-box; }
  .inp.warn { border-color: #f59e0b; }
  .chk { display: flex; align-items: center; gap: .35rem; font-size: .85rem; color: #cbd5e1; padding: 0 .35rem; }
  .btn { padding: .5rem .95rem; border-radius: 6px; border: none; cursor: pointer; font-weight: 600; font-size: .85rem; }
  .btn.primary { background: #2563eb; color: #fff; }
  .btn.success { background: #059669; color: #fff; }
  .btn.danger { background: #dc2626; color: #fff; padding: .35rem .7rem; }
  .btn.ghost { background: #1e293b; color: #cbd5e1; padding: .35rem .7rem; margin-right: .35rem; }
  table { width: 100%; border-collapse: collapse; }
  th { padding: .6rem .75rem; text-align: left; font-size: .75rem; text-transform: uppercase; color: #64748b; border-bottom: 1px solid #1e293b; }
  td { padding: .7rem .75rem; border-bottom: 1px solid #1e293b; font-size: .9rem; }
  .row-click { cursor: pointer; }
  .row-click:hover { background: #1e293b44; }
  .right { text-align: right; }
  .bold { font-weight: 500; color: #f8fafc; }
  .mono { font-family: ui-monospace, monospace; font-size: .85rem; }
  .muted { color: #64748b; font-size: .8rem; margin-left: .3rem; }
  .badge { font-size: .7rem; padding: .15rem .4rem; border-radius: 4px; background: #1e293b; color: #94a3b8; margin-left: .35rem; }
  .badge.wg { background: #064e3b; color: #6ee7b7; }
  .status { font-weight: 600; font-size: .85rem; }
  .status.ok { color: #4ade80; }
  .status.err { color: #f87171; }
  .stats-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(210px, 1fr)); gap: 1rem; }
  .stat-card { background: #0f172a; border: 1px solid #1e293b; border-radius: 10px; padding: 1.15rem; }
  .stat-lbl { font-size: .8rem; color: #64748b; text-transform: uppercase; }
  .stat-val { font-size: 1.25rem; font-weight: 700; color: #fff; margin: .35rem 0 .2rem; }
  .stat-sub { font-size: .8rem; color: #94a3b8; }
  .install-box { background: #090d16; border: 1px solid #1e293b; border-radius: 8px; padding: .75rem; margin-bottom: 1rem; }
  .install-head { display: flex; justify-content: space-between; align-items: center; gap: 1rem; font-size: .85rem; color: #cbd5e1; margin-bottom: .5rem; }
  .cmd { margin: 0; white-space: pre-wrap; word-break: break-all; color: #86efac; font-family: ui-monospace, monospace; font-size: .8rem; }
</style>
