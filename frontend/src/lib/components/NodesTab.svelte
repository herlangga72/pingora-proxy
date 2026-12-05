<script>
  import NodeEditor from './NodeEditor.svelte';

  let { nodes = $bindable([]), toast = () => {} } = $props();

  let nodeName = $state('');
  let nodeHost = $state('');
  let nodeWgIp = $state('10.8.0.');
  let nodePort = $state(18080);
  let nodeInstall = $state('');
  let showNodeEditor = $state(false);
  let nodeDraft = $state(null);

  function formatAgo(unixSec) {
    if (!unixSec) return '—';
    const diff = Math.max(0, Math.floor(Date.now() / 1000) - unixSec);
    if (diff < 60) return `${diff}s ago`;
    if (diff < 3600) return `${Math.floor(diff / 60)}m ago`;
    return `${Math.floor(diff / 3600)}h ago`;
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

  function openNode(node) {
    nodeDraft = node;
    showNodeEditor = true;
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
      <tr><th>Node</th><th>Host</th><th>WireGuard</th><th>Status</th><th>Routes</th><th>Last Seen</th><th class="right">Actions</th></tr>
    </thead>
    <tbody>
      {#each nodes as n}
        <tr onclick={() => openNode(n)} class="row-click">
          <td class="bold">{n.name}<div class="muted">{n.id}</div></td>
          <td class="mono">{n.host || '—'}</td>
          <td>
            <div class="mono">{n.wg_interface || 'wg'} / {n.wg_name || 'unnamed peer'}</div>
            <div class="mono muted">{n.wg_ip}:{n.port}</div>
            <span class="status" class:ok={n.wg_connected} class:err={!n.wg_connected}>{n.wg_connected ? 'handshake' : 'no handshake'}</span>
            {#if n.wg_endpoint}<div class="mono muted">{n.wg_endpoint}</div>{/if}
          </td>
          <td>
            <span class="status" class:ok={n.online} class:err={!n.online}>{n.online ? 'online' : 'offline'}</span>
            {#if !n.enabled}<span class="badge">disabled</span>{/if}
            <div class="muted">TCP {n.tcp_checked_unix ? (n.tcp_ok ? 'open' : 'closed') : 'not checked'} {formatAgo(n.tcp_checked_unix)}</div>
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

{#if showNodeEditor && nodeDraft}
  <NodeEditor
    node={nodeDraft}
    bind:nodes
    bind:nodeInstall
    {toast}
    onClose={() => (showNodeEditor = false)}
  />
{/if}
