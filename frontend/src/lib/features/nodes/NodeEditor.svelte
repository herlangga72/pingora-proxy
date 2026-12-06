<script>
  import RouteEditor from '$lib/features/routes/RouteEditor.svelte';
  import { blankRouteDraft, buildUpstream, draftFromRoute, validateDraft } from '$lib/features/routes/routes';

  let { node, nodes = $bindable([]), nodeInstall = $bindable(''), toast = () => {}, onOpenTool, onClose } = $props();

  let draft = $state({ ...node });
  let nodeRoutes = $state({ ...(node.routes || {}) });
  let routesJson = $state(JSON.stringify(node.routes || {}, null, 2));
  let showRouteEditor = $state(false);
  let editingRouteHost = $state('');
  let routeDraft = $state(blankRouteDraft());
  let sshCheck = $state(null);
  let sshChecking = $state(false);

  async function testSsh() {
    sshCheck = null;
    sshChecking = true;
    try {
      const res = await fetch(`/api/manage/docker?node=${encodeURIComponent(draft.id)}`);
      const text = await res.text();
      if (!res.ok) {
        sshCheck = { ok: false, message: text };
      } else {
        const data = JSON.parse(text);
        if (data.available === false) {
          sshCheck = { ok: false, message: data.error || 'Docker is not reachable over SSH' };
          return;
        }
        const count = Array.isArray(data.containers) ? data.containers.length : 0;
        sshCheck = { ok: true, message: `SSH and Docker reachable (${count} containers)` };
      }
    } catch (err) {
      sshCheck = { ok: false, message: err.message };
    } finally {
      sshChecking = false;
    }
  }

  function applyRoutes(next) {
    nodeRoutes = next;
    routesJson = JSON.stringify(next, null, 2);
    draft = { ...draft, routes: next };
    nodes = nodes.map((n) =>
      n.id === draft.id ? { ...n, routes: next, routes_count: Object.keys(next).length } : n
    );
  }

  async function saveDetails() {
    const res = await fetch('/api/nodes/update', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(draft)
    });
    if (!res.ok) {
      toast(await res.text());
      return;
    }
    const data = await res.json();
    nodes = nodes.map((n) => (n.id === data.node.id ? data.node : n));
    draft = {
      ...draft,
      ...data.node,
      online: draft.online,
      tcp_ok: draft.tcp_ok,
      tcp_checked_unix: draft.tcp_checked_unix,
      last_seen_unix: draft.last_seen_unix,
      wg_interface: draft.wg_interface,
      wg_name: draft.wg_name,
      wg_connected: draft.wg_connected,
      wg_handshake_unix: draft.wg_handshake_unix,
      wg_endpoint: draft.wg_endpoint
    };
    toast(`Saved node ${data.node.name}`);
  }

  async function persistRoutes(next) {
    const res = await fetch('/api/nodes/routes', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ id: draft.id, routes: next })
    });
    if (!res.ok) {
      toast(await res.text());
      return false;
    }
    applyRoutes(next);
    return true;
  }

  async function saveRoutesJson() {
    let parsed;
    try {
      parsed = JSON.parse(routesJson);
      if (!parsed || Array.isArray(parsed) || typeof parsed !== 'object') throw new Error('Routes must be a JSON object');
    } catch (err) {
      toast(err.message);
      return;
    }
    if (await persistRoutes(parsed)) toast('Node routes saved');
  }

  function addNodeRoute() {
    editingRouteHost = '';
    routeDraft = blankRouteDraft();
    showRouteEditor = true;
  }

  function editNodeRoute(host, upstream) {
    editingRouteHost = host;
    routeDraft = draftFromRoute(host, upstream);
    showRouteEditor = true;
  }

  async function saveNodeRoute({ draft: value, mode }) {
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
    const next = { ...nodeRoutes };
    if (editingRouteHost && editingRouteHost !== host) delete next[editingRouteHost];
    next[host] = upstream;
    if (await persistRoutes(next)) {
      toast(`Saved node service ${host}`);
      showRouteEditor = false;
    }
  }

  async function deleteNodeRoute(host) {
    if (!confirm(`Delete node service ${host}? The node applies this on its next sync.`)) return;
    const next = { ...nodeRoutes };
    delete next[host];
    if (await persistRoutes(next)) toast(`Deleted node service ${host}`);
  }

  async function rotateToken() {
    if (!confirm('Rotate this node token? The node will need the new install command.')) return;
    const res = await fetch('/api/nodes/token', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ id: draft.id })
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

  async function copyInstall() {
    try {
      await navigator.clipboard.writeText(nodeInstall);
      toast('Install command copied');
    } catch {
      toast('Copy failed; select the command manually');
    }
  }

  function formatAgo(unixSec) {
    if (!unixSec) return 'never';
    const diff = Math.max(0, Math.floor(Date.now() / 1000) - unixSec);
    if (diff < 60) return `${diff}s ago`;
    if (diff < 3600) return `${Math.floor(diff / 60)}m ago`;
    return `${Math.floor(diff / 3600)}h ago`;
  }
</script>

<div class="modal-backdrop" onclick={onClose}>
  <div class="modal wide" role="dialog" aria-modal="true" onclick={(e) => e.stopPropagation()}>
    <div class="modal-head">
      <div>
        <div class="modal-title">Node {draft.name}</div>
        <div class="muted">{draft.id}</div>
      </div>
      <button class="btn ghost" onclick={onClose}>Close</button>
    </div>
    <div class="modal-body">
      <div class="callout">
        <strong>{draft.online ? 'Node is online.' : 'Node is offline.'}</strong>
        TCP {draft.tcp_checked_unix ? (draft.tcp_ok ? 'open' : 'closed') : 'not checked'} {formatAgo(draft.tcp_checked_unix)}.
        WireGuard {draft.wg_interface || 'interface'} / {draft.wg_name || 'unnamed peer'}
        {draft.wg_connected ? `handshake ${formatAgo(draft.wg_handshake_unix)}` : 'has no handshake'}.
        Last config pull {formatAgo(draft.last_seen_unix)}.
      </div>

      <div class="check-row" style="margin:.75rem 0 1rem">
        <button class="btn primary" onclick={() => onOpenTool?.('terminal', draft.id)}>Open Terminal</button>
        <button class="btn ghost" onclick={() => onOpenTool?.('docker', draft.id)}>Open Docker</button>
        {#if draft.host}
          <a href={`https://${draft.host}`} target="_blank" rel="noreferrer" class="btn ghost">Open {draft.host}</a>
        {/if}
      </div>

      <div class="section-title">Identity and endpoint</div>
      <div class="grid2">
        <label class="field">Name<input bind:value={draft.name} class="inp" /><span class="help">Display name in the registry and logs. It does not change routing.</span></label>
        <label class="field">Public host<input bind:value={draft.host} class="inp" placeholder="node2.example.com" /><span class="help">Hostname routed to this node. Changing it moves the public route and removes the old host route.</span></label>
        <label class="field">WireGuard IP<input bind:value={draft.wg_ip} class="inp" /><span class="help">Node address on the WireGuard backbone. The edge and health checks connect here.</span></label>
        <label class="field">Listener port<input type="number" bind:value={draft.port} class="inp" /><span class="help">Pingora listener port on that WireGuard address. The public route and monitoring targets use this port.</span></label>
        <label class="field">SSH user<input bind:value={draft.ssh_user} class="inp" placeholder="root" /><span class="help">Account the control plane uses for SSH-backed Docker and terminal management. Leave empty to use the node agent instead.</span></label>
        <label class="field">SSH port<input type="number" bind:value={draft.ssh_port} class="inp" placeholder="22" /><span class="help">SSH port on the node's WireGuard address.</span></label>
      </div>
      <div class="check-row">
        <button class="btn primary" onclick={saveDetails}>Save Node</button>
        <button class="btn ghost" onclick={rotateToken}>Rotate Token</button>
        <button class="btn ghost" onclick={testSsh} disabled={sshChecking}>
          {sshChecking ? 'Testing…' : 'Test SSH + Docker'}
        </button>
      </div>
      {#if sshCheck}
        <div class="help" style={`margin-top:-.5rem;color:${sshCheck.ok ? 'var(--ok, #16803c)' : 'var(--danger, #b42318)'}`}>
          {sshCheck.message}
        </div>
      {/if}
      {#if nodeInstall}
        <div class="install-box" style="margin-top:1rem">
          <div class="install-head"><span>New one-time install command</span><button class="btn ghost" onclick={copyInstall}>Copy</button></div>
          <pre class="cmd">{nodeInstall}</pre>
        </div>
      {/if}

      <div class="toolbar toolbar-row" style="margin-top:1.25rem">
        <div>
          <div class="section-title" style="margin:0">Services on this node</div>
          <div class="help">Hostnames this node serves directly. The node pulls these routes every 30 seconds.</div>
        </div>
        <button class="btn primary" onclick={addNodeRoute}>Add Service</button>
      </div>

      {#if Object.keys(nodeRoutes).length}
        <table>
          <thead>
            <tr><th>Host / Purpose</th><th>Target</th><th class="right">Actions</th></tr>
          </thead>
          <tbody>
            {#each Object.entries(nodeRoutes) as [host, upstream]}
              <tr onclick={() => editNodeRoute(host, upstream)} class="row-click">
                <td>
                  <div class="bold">{host}</div>
                  <div class="muted">{upstream.description || 'No description yet'}</div>
                </td>
                <td>
                  {#if upstream.static_root}
                    <span class="badge static">static</span>
                    <span class="mono">{upstream.static_root}</span>
                  {:else}
                    <span class="mono">{upstream.addr}</span>
                    {#if upstream.wireguard}<span class="badge wg">WG</span>{/if}
                  {/if}
                </td>
                <td class="right">
                  <button onclick={(e) => { e.stopPropagation(); editNodeRoute(host, upstream); }} class="btn ghost">Edit</button>
                  <button onclick={(e) => { e.stopPropagation(); deleteNodeRoute(host); }} class="btn danger">Delete</button>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      {:else}
        <div class="muted">No services yet. Add one to use this node as an edge origin.</div>
      {/if}

      <details style="margin-top:1rem">
        <summary class="muted">Advanced: edit the route table as JSON</summary>
        <textarea bind:value={routesJson} rows="12" class="inp mono" spellcheck="false" style="margin-top:.6rem"></textarea>
        <div class="help">Each key is a hostname served by this node. Use the same fields as the edge route editor. Changes apply on the next 30-second sync.</div>
        <div class="check-row" style="margin-top:.75rem">
          <button class="btn ghost" onclick={saveRoutesJson}>Save JSON</button>
          <button class="btn ghost" onclick={() => (routesJson = JSON.stringify(nodeRoutes, null, 2))}>Reset JSON</button>
        </div>
      </details>
    </div>
  </div>
</div>

{#if showRouteEditor}
  <RouteEditor
    draft={routeDraft}
    editingHost={editingRouteHost}
    onSave={saveNodeRoute}
    onClose={() => (showRouteEditor = false)}
  />
{/if}
