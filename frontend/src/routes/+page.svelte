<script>
  import { onMount } from 'svelte';
  import '../app.css';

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
  let showRouteEditor = $state(false);
  let editingHost = $state('');
  let routeDraft = $state(blankRouteDraft());
  let showNodeEditor = $state(false);
  let nodeDraft = $state({});
  let nodeRoutesJson = $state('{}');
  let connQuery = $state('');
  let connResults = $state([]);

  function blankRouteDraft() {
    return {
      host: '',
      addr: '',
      backends: '',
      lb_mode: 'round_robin',
      tls: false,
      sni: '',
      wireguard: false,
      protocol: 'auto',
      connect_timeout_ms: 5000,
      read_timeout_ms: 30000,
      write_timeout_ms: 30000,
      idle_timeout_secs: 60,
      tcp_keepalive: true,
      path_prefix: '',
      strip_prefix: false,
      request_headers: '{}',
      response_headers: '{}',
      max_body_size_mb: '',
      redirect_url: '',
      redirect_code: '',
      gzip: false,
      br: false,
      zstd: false,
      deflate: false,
      allowed_ips: '',
      blocked_ips: '',
      rate_limit_rps: '',
      static_root: ''
    };
  }

  function draftFromRoute(h, u) {
    const configured = new Set(u.compression || (u.gzip ? ['gzip'] : []));
    return {
      host: h,
      addr: u.addr || '',
      backends: (u.backends || []).join(', '),
      lb_mode: u.lb_mode || 'round_robin',
      tls: !!u.tls,
      sni: u.sni || '',
      wireguard: !!u.wireguard,
      protocol: u.protocol || 'auto',
      connect_timeout_ms: u.connect_timeout_ms ?? 5000,
      read_timeout_ms: u.read_timeout_ms ?? 30000,
      write_timeout_ms: u.write_timeout_ms ?? 30000,
      idle_timeout_secs: u.idle_timeout_secs ?? 60,
      tcp_keepalive: u.tcp_keepalive ?? true,
      path_prefix: u.path_prefix || '',
      strip_prefix: !!u.strip_prefix,
      request_headers: JSON.stringify(u.request_headers || {}, null, 2),
      response_headers: JSON.stringify(u.response_headers || {}, null, 2),
      max_body_size_mb: u.max_body_size_mb ?? '',
      redirect_url: u.redirect_url || '',
      redirect_code: u.redirect_code ?? '',
      gzip: configured.has('gzip') || !!u.gzip,
      br: configured.has('br') || configured.has('brotli'),
      zstd: configured.has('zstd'),
      deflate: configured.has('deflate'),
      allowed_ips: (u.allowed_ips || []).join(', '),
      blocked_ips: (u.blocked_ips || []).join(', '),
      rate_limit_rps: u.rate_limit_rps ?? '',
      static_root: u.static_root || ''
    };
  }

  function splitList(value) {
    return value
      .split(/[\s,]+/)
      .map((v) => v.trim())
      .filter(Boolean);
  }

  function parseMapJson(value, label) {
    if (!value.trim()) return {};
    try {
      const parsed = JSON.parse(value);
      if (!parsed || Array.isArray(parsed) || typeof parsed !== 'object') throw new Error('not an object');
      return Object.fromEntries(Object.entries(parsed).map(([k, v]) => [k, String(v)]));
    } catch {
      throw new Error(`${label} must be a JSON object`);
    }
  }

  function buildUpstream(d) {
    const num = (v, fallback) => {
      const n = Number(v);
      return Number.isFinite(n) ? n : fallback;
    };
    const optionalNum = (v) => (v === '' || v === null || v === undefined ? null : Number(v));
    return {
      addr: d.addr.trim(),
      backends: splitList(d.backends),
      lb_mode: d.lb_mode,
      tls: d.tls,
      sni: d.sni.trim(),
      connect_timeout_ms: num(d.connect_timeout_ms, 5000),
      read_timeout_ms: num(d.read_timeout_ms, 30000),
      write_timeout_ms: num(d.write_timeout_ms, 30000),
      idle_timeout_secs: num(d.idle_timeout_secs, 60),
      tcp_keepalive: d.tcp_keepalive,
      wireguard: d.wireguard,
      protocol: d.protocol,
      path_prefix: d.path_prefix.trim() || null,
      strip_prefix: d.strip_prefix,
      request_headers: parseMapJson(d.request_headers, 'Request headers'),
      response_headers: parseMapJson(d.response_headers, 'Response headers'),
      max_body_size_mb: optionalNum(d.max_body_size_mb),
      redirect_url: d.redirect_url.trim() || null,
      redirect_code: optionalNum(d.redirect_code),
      gzip: d.gzip,
      compression: [
        d.gzip ? 'gzip' : '',
        d.br ? 'br' : '',
        d.zstd ? 'zstd' : '',
        d.deflate ? 'deflate' : ''
      ].filter(Boolean),
      allowed_ips: splitList(d.allowed_ips),
      blocked_ips: splitList(d.blocked_ips),
      rate_limit_rps: optionalNum(d.rate_limit_rps),
      static_root: d.static_root.trim() || null
    };
  }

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

  function openNewRoute() {
    editingHost = '';
    routeDraft = blankRouteDraft();
    showRouteEditor = true;
  }

  async function saveRoute() {
    const h = routeDraft.host.trim();
    if (!h || !routeDraft.addr.trim()) {
      toast('Host and upstream address are required');
      return;
    }
    let upstream;
    try {
      upstream = buildUpstream(routeDraft);
    } catch (err) {
      toast(err.message);
      return;
    }
    const res = await fetch('/api/routes', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ host: h, upstream })
    });
    if (!res.ok) {
      toast(await res.text());
      return;
    }
    if (editingHost && editingHost !== h) {
      await fetch('/api/routes', {
        method: 'DELETE',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ host: editingHost })
      });
    }
    const next = await fetch('/api/routes');
    if (next.ok) routes = await next.json();
    toast(`Saved ${h}`);
    showRouteEditor = false;
  }

  async function delRoute(h) {
    if (!confirm(`Delete route ${h}?`)) return;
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
    editingHost = h;
    routeDraft = draftFromRoute(h, u);
    showRouteEditor = true;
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
    if (!confirm(`Delete certificate mapping ${pattern}?`)) return;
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
    if (!confirm(`Remove access for ${email}?`)) return;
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
    if (!confirm(`Delete node ${node.name}? Its public route will also be removed.`)) return;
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

  function openNode(node) {
    nodeDraft = {
      id: node.id,
      name: node.name,
      host: node.host || '',
      wg_ip: node.wg_ip || '',
      port: node.port || 18080,
      routes: node.routes || {}
    };
    nodeRoutesJson = JSON.stringify(node.routes || {}, null, 2);
    showNodeEditor = true;
  }

  async function saveNodeDetails() {
    const res = await fetch('/api/nodes/update', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(nodeDraft)
    });
    if (!res.ok) {
      toast(await res.text());
      return;
    }
    const data = await res.json();
    nodes = nodes.map((n) => (n.id === data.node.id ? data.node : n));
    toast(`Saved node ${data.node.name}`);
  }

  async function saveNodeRoutes() {
    let parsed;
    try {
      parsed = JSON.parse(nodeRoutesJson);
      if (!parsed || Array.isArray(parsed) || typeof parsed !== 'object') throw new Error('Routes must be a JSON object');
    } catch (err) {
      toast(err.message);
      return;
    }
    const res = await fetch('/api/nodes/routes', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ id: nodeDraft.id, routes: parsed })
    });
    if (!res.ok) {
      toast(await res.text());
      return;
    }
    nodes = nodes.map((n) => (n.id === nodeDraft.id ? { ...n, routes: parsed, routes_count: Object.keys(parsed).length } : n));
    nodeDraft = { ...nodeDraft, routes: parsed };
    toast('Node routes saved');
  }

  async function rotateNodeToken() {
    if (!confirm('Rotate this node token? The node will need the new install command.')) return;
    const res = await fetch('/api/nodes/token', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ id: nodeDraft.id })
    });
    if (!res.ok) {
      toast(await res.text());
      return;
    }
    const data = await res.json();
    nodes = nodes.map((n) => (n.id === data.node.id ? data.node : n));
    nodeInstall = data.install;
    toast('Token rotated; copy the new install command');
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
          <div class="toolbar toolbar-row">
            <input bind:value={filter} placeholder="Filter host or upstream..." class="inp search" />
            <button onclick={openNewRoute} class="btn primary">New Route</button>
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
                    {#if u.backends?.length}<span class="badge">{u.backends.length} backends</span>{/if}
                    {#if u.lb_mode}<span class="badge">{u.lb_mode}</span>{/if}
                    {#if u.static_root}<span class="badge">static</span>{/if}
                    {#if u.redirect_url}<span class="badge">redirect</span>{/if}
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
        {#if showRouteEditor}
          <div class="modal-backdrop" onclick={() => (showRouteEditor = false)}>
            <div class="modal" role="dialog" aria-modal="true" onclick={(e) => e.stopPropagation()}>
              <div class="modal-head">
                <div>
                  <div class="modal-title">{editingHost ? `Edit ${editingHost}` : 'New route'}</div>
                  <div class="muted">All fields are preserved when saving.</div>
                </div>
                <button class="btn ghost" onclick={() => (showRouteEditor = false)}>Close</button>
              </div>
              <div class="modal-body">
                <div class="section-title">Target</div>
                <div class="grid2">
                  <label class="field">Host
                    <input bind:value={routeDraft.host} placeholder="app.example.com" class="inp" />
                    <span class="help">Public hostname matched from the request Host header. This is the key for the whole route.</span>
                  </label>
                  <label class="field">Primary upstream
                    <input bind:value={routeDraft.addr} placeholder="10.8.0.2:8080" class="inp" />
                    <span class="help">Fallback <code>host:port</code>. Used when Backends is empty. Required even for static routes, use a placeholder.</span>
                  </label>
                  <label class="field">Backends
                    <textarea bind:value={routeDraft.backends} rows="2" placeholder="10.8.0.2:8080, 10.8.0.3:8080" class="inp"></textarea>
                    <span class="help">Optional list of <code>host:port</code> targets. If present, the load balancer picks one per request instead of using Primary upstream.</span>
                  </label>
                  <label class="field">Load balancing
                    <select bind:value={routeDraft.lb_mode} class="inp">
                      <option value="round_robin">Round robin</option>
                      <option value="least_conn">Least connections</option>
                      <option value="ip_hash">IP hash</option>
                      <option value="random">Random</option>
                    </select>
                    <span class="help">Round robin rotates. Least connections picks the target with fewest in-flight requests. IP hash keeps one client on one backend. Random picks uniformly.</span>
                  </label>
                  <label class="field">Protocol
                    <select bind:value={routeDraft.protocol} class="inp">
                      <option value="auto">Auto</option>
                      <option value="h2">HTTP/2</option>
                      <option value="h1">HTTP/1.1</option>
                    </select>
                    <span class="help">Auto probes once and locks HTTP/2 when TLS works, otherwise HTTP/1.1. H2 forces HTTP/2 and requires a TLS upstream. H1 forces HTTP/1.1.</span>
                  </label>
                  <label class="field">SNI override
                    <input bind:value={routeDraft.sni} placeholder="optional" class="inp" />
                    <span class="help">TLS server name sent to the upstream. Empty uses the backend host. Useful when the upstream certificate does not match its IP.</span>
                  </label>
                  <label class="field">Static root
                    <input bind:value={routeDraft.static_root} placeholder="/srv/site" class="inp" />
                    <span class="help">Serve files directly from this absolute directory. The upstream is never contacted. Traversal and symlink escapes are blocked.</span>
                  </label>
                  <label class="field">Path prefix
                    <input bind:value={routeDraft.path_prefix} placeholder="/api" class="inp" />
                    <span class="help">Prefix removed from the forwarded path when Strip prefix is enabled. It does not restrict which paths reach the route.</span>
                  </label>
                </div>
                <div class="option-grid">
                  <label class="option"><input type="checkbox" bind:checked={routeDraft.tls} /><span><strong>TLS upstream</strong><small>Encrypt the proxy-to-upstream leg. Certificate verification uses SNI or the backend host.</small></span></label>
                  <label class="option"><input type="checkbox" bind:checked={routeDraft.wireguard} /><span><strong>WireGuard</strong><small>Mark the backend as tunneled. Tightens TCP keepalive for the tunnel. The address must be reachable over WG.</small></span></label>
                  <label class="option"><input type="checkbox" bind:checked={routeDraft.tcp_keepalive} /><span><strong>TCP keepalive</strong><small>Send keepalive probes so idle upstream sockets stay open.</small></span></label>
                  <label class="option"><input type="checkbox" bind:checked={routeDraft.strip_prefix} /><span><strong>Strip prefix</strong><small>Remove Path prefix before forwarding, for example <code>/api/x</code> becomes <code>/x</code>.</small></span></label>
                </div>

                <div class="section-title">Response compression</div>
                <div class="option-grid compact">
                  <label class="option"><input type="checkbox" bind:checked={routeDraft.gzip} /><span><strong>Gzip</strong><small>Broad compatibility.</small></span></label>
                  <label class="option"><input type="checkbox" bind:checked={routeDraft.br} /><span><strong>Brotli</strong><small>Best text ratio for modern browsers.</small></span></label>
                  <label class="option"><input type="checkbox" bind:checked={routeDraft.zstd} /><span><strong>Zstandard</strong><small>Fast compression with good ratio.</small></span></label>
                  <label class="option"><input type="checkbox" bind:checked={routeDraft.deflate} /><span><strong>Deflate</strong><small>Legacy zlib fallback.</small></span></label>
                </div>
                <div class="help">The proxy negotiates the highest-q encoding the client advertises. It removes Content-Length, adds Content-Encoding and Vary, and skips already-encoded, ranged, small, or non-text responses.</div>

                <div class="section-title">Timeouts and limits</div>
                <div class="grid4">
                  <label class="field">Connect ms<input type="number" bind:value={routeDraft.connect_timeout_ms} class="inp" /><span class="help">Maximum time to establish TCP or TLS to the upstream.</span></label>
                  <label class="field">Read ms<input type="number" bind:value={routeDraft.read_timeout_ms} class="inp" /><span class="help">Maximum wait for response data from the upstream.</span></label>
                  <label class="field">Write ms<input type="number" bind:value={routeDraft.write_timeout_ms} class="inp" /><span class="help">Maximum time to write the request body to the upstream.</span></label>
                  <label class="field">Idle secs<input type="number" bind:value={routeDraft.idle_timeout_secs} class="inp" /><span class="help">How long an idle pooled upstream connection is kept before closing.</span></label>
                  <label class="field">Max body MB<input type="number" bind:value={routeDraft.max_body_size_mb} placeholder="unlimited" class="inp" /><span class="help">Reject request bodies larger than this. Empty means unlimited.</span></label>
                  <label class="field">Rate limit rps<input type="number" bind:value={routeDraft.rate_limit_rps} placeholder="off" class="inp" /><span class="help">Reserved field. It is stored but not enforced by this build.</span></label>
                </div>

                <div class="section-title">Redirect and access</div>
                <div class="grid2">
                  <label class="field">Redirect URL<input bind:value={routeDraft.redirect_url} placeholder="https://example.com" class="inp" /><span class="help">Return a redirect instead of proxying. Leave empty to proxy normally.</span></label>
                  <label class="field">Redirect code<input type="number" bind:value={routeDraft.redirect_code} placeholder="301" class="inp" /><span class="help">HTTP status for the redirect. Defaults to 301 when a URL is set.</span></label>
                  <label class="field">Allowed IPs<textarea bind:value={routeDraft.allowed_ips} rows="2" placeholder="one per line or comma separated" class="inp"></textarea><span class="help">If non-empty, only these exact client IP strings may use the route.</span></label>
                  <label class="field">Blocked IPs<textarea bind:value={routeDraft.blocked_ips} rows="2" placeholder="one per line or comma separated" class="inp"></textarea><span class="help">Client IPs denied access. Blocked wins over allowed.</span></label>
                </div>

                <div class="section-title">Headers, JSON objects</div>
                <div class="grid2">
                  <label class="field">Request headers<textarea bind:value={routeDraft.request_headers} rows="5" class="inp mono"></textarea><span class="help">JSON object merged into the upstream request. Values override client headers, for example <code>&#123;"X-Env":"prod"&#125;</code>.</span></label>
                  <label class="field">Response headers<textarea bind:value={routeDraft.response_headers} rows="5" class="inp mono"></textarea><span class="help">JSON object injected into the client response. Tag-style, Server, and X-Powered-By headers are stripped afterward.</span></label>
                </div>
                <div class="muted" style="margin-top:.5rem">A static route ignores `addr`; keep a placeholder upstream such as `127.0.0.1:1`.</div>
              </div>
              <div class="modal-foot">
                <button class="btn ghost" onclick={() => (showRouteEditor = false)}>Cancel</button>
                <button class="btn primary" onclick={saveRoute}>Save Route</button>
              </div>
            </div>
          </div>
        {/if}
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
          <div class="help" style="margin:-.6rem 0 1rem">Name is for display. Public host becomes the edge route. WireGuard IP and port are the node listener. The generated install command contains a one-time token.</div>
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
                <tr onclick={() => openNode(n)} class="row-click">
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
                    <button onclick={(e) => { e.stopPropagation(); openNode(n); }} class="btn ghost">Manage</button>
                    <button onclick={(e) => { e.stopPropagation(); toggleNode(n); }} class="btn ghost">{n.enabled ? 'Disable' : 'Enable'}</button>
                    <button onclick={(e) => { e.stopPropagation(); delNode(n); }} class="btn danger">Delete</button>
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
        {#if showNodeEditor}
          <div class="modal-backdrop" onclick={() => (showNodeEditor = false)}>
            <div class="modal" role="dialog" aria-modal="true" onclick={(e) => e.stopPropagation()}>
              <div class="modal-head">
                <div>
                  <div class="modal-title">Node {nodeDraft.name}</div>
                  <div class="muted">{nodeDraft.id}</div>
                </div>
                <button class="btn ghost" onclick={() => (showNodeEditor = false)}>Close</button>
              </div>
              <div class="modal-body">
                <div class="section-title">Identity and endpoint</div>
                <div class="grid2">
                  <label class="field">Name<input bind:value={nodeDraft.name} class="inp" /><span class="help">Display name in the registry and logs. It does not change routing.</span></label>
                  <label class="field">Public host<input bind:value={nodeDraft.host} class="inp" placeholder="node2.example.com" /><span class="help">Hostname routed to this node. Changing it moves the public route and removes the old host route.</span></label>
                  <label class="field">WireGuard IP<input bind:value={nodeDraft.wg_ip} class="inp" /><span class="help">Node address on the WireGuard backbone. Prometheus and the edge connect here.</span></label>
                  <label class="field">Listener port<input type="number" bind:value={nodeDraft.port} class="inp" /><span class="help">Pingora listener port on that WireGuard address. The public route and monitoring targets use this port.</span></label>
                </div>
                <div class="check-row">
                  <button class="btn primary" onclick={saveNodeDetails}>Save Node</button>
                  <button class="btn ghost" onclick={rotateNodeToken}>Rotate Token</button>
                </div>
                {#if nodeInstall}
                  <div class="install-box" style="margin-top:1rem">
                    <div class="install-head"><span>New one-time install command</span><button class="btn ghost" onclick={copyInstall}>Copy</button></div>
                    <pre class="cmd">{nodeInstall}</pre>
                  </div>
                {/if}

                <div class="section-title">Node-local routes, JSON</div>
                <div class="muted" style="margin-bottom:.4rem">This is the route table the node pulls. It maps hostnames to services on that node.</div>
                <textarea bind:value={nodeRoutesJson} rows="16" class="inp mono" spellcheck="false"></textarea>
                <div class="help">Each key is a hostname served by this node. Use the same route fields as the edge editor, for example a local upstream or static root. The node applies changes on its next 30-second sync.</div>
                <div class="check-row" style="margin-top:.75rem">
                  <button class="btn primary" onclick={saveNodeRoutes}>Save Node Routes</button>
                  <button class="btn ghost" onclick={() => (nodeRoutesJson = JSON.stringify(nodeDraft.routes || {}, null, 2))}>Reset</button>
                </div>
              </div>
            </div>
          </div>
        {/if}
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
      {/if}
    </main>
  </div>
</div>
