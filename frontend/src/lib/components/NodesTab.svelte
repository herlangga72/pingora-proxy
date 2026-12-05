<script>
  import NodeEditor from './NodeEditor.svelte';

  let { nodes = $bindable([]), toast = () => {}, onOpenTool } = $props();

  let nodeName = $state('');
  let nodeHost = $state('');
  let nodeWgIp = $state('10.8.0.');
  let nodePort = $state(18080);
  let nodeSshUser = $state('root');
  let nodeSshPort = $state(22);
  let nodeInstall = $state('');
  let generatedWireguard = $state(null);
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
        port: Number(nodePort) || 18080,
        ssh_user: nodeSshUser.trim() || 'root',
        ssh_port: Number(nodeSshPort) || 22
      })
    });
    if (!res.ok) {
      toast(await res.text());
      return;
    }
    const data = await res.json();
    nodes = [...nodes, data.node];
    nodeInstall = data.install;
    generatedWireguard = data.enrollment
      ? { ...data.enrollment, ...(data.wireguard || {}) }
      : null;
    nodeName = '';
    nodeHost = '';
    toast('Node created; copy the one-time enrollment command');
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

  async function copyText(text, label) {
    try {
      await navigator.clipboard.writeText(text);
      toast(`${label} copied`);
    } catch {
      toast('Copy failed; select the text manually');
    }
  }
</script>

<div class="card">
  <div class="form-grid">
    <input bind:value={nodeName} placeholder="Node name (e.g. home-2)" class="inp" />
    <input bind:value={nodeHost} placeholder="Public host (e.g. node2.example.com)" class="inp" />
    <input bind:value={nodeWgIp} placeholder="WireGuard IP" class="inp sm" />
    <input type="number" bind:value={nodePort} placeholder="Port" class="inp sm" />
    <input bind:value={nodeSshUser} placeholder="SSH user" class="inp sm" />
    <input type="number" bind:value={nodeSshPort} placeholder="SSH port" class="inp sm" />
    <button onclick={createNode} class="btn primary">Add Node</button>
  </div>
  <div class="help" style="margin:-.6rem 0 1rem">Adding a node creates its WireGuard peer, installs the control-plane SSH key on the node, and returns a one-time enrollment command. Docker and terminal management then work over SSH without the Pingora agent. Set SSH user/port for the account the control plane should use.</div>
  {#if generatedWireguard}
    <div class="install-box" style="margin-bottom:1rem">
      <div class="install-head">
        <span>One-time enrollment for {generatedWireguard.interface}</span>
        <button onclick={() => copyText(generatedWireguard.one_liner, 'Enrollment command')} class="btn ghost">Copy command</button>
      </div>
      <pre class="cmd log-pre">{generatedWireguard.one_liner}</pre>
      <div class="muted" style="margin-top:.4rem">
        Run this on the new node. The link works once, expires in one hour, and contains the private key.
        It also installs the control-plane SSH key for <strong>{generatedWireguard.ssh_user || 'root'}</strong> on port {generatedWireguard.ssh_port || 22}.
        {#if generatedWireguard.metadata_file}Peer metadata: {generatedWireguard.metadata_file}.{/if}
      </div>
      <div class="install-head" style="margin-top:.6rem">
        <span class="mono muted">{generatedWireguard.url}</span>
        <button onclick={() => copyText(generatedWireguard.url, 'Enrollment URL')} class="btn ghost">Copy URL</button>
      </div>
    </div>
  {/if}
  {#if nodeInstall}
    <div class="install-box">
      <div class="install-head">
        <span>Optional Pingora node agent install command:</span>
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
          <td class="mono">
            {#if n.host}
              <a href={`https://${n.host}`} target="_blank" rel="noreferrer" onclick={(e) => e.stopPropagation()}>{n.host}</a>
            {:else}
              —
            {/if}
          </td>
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
            <button onclick={(e) => { e.stopPropagation(); onOpenTool?.('terminal', n.id); }} class="btn ghost">Terminal</button>
            <button onclick={(e) => { e.stopPropagation(); onOpenTool?.('docker', n.id); }} class="btn ghost">Docker</button>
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
    {onOpenTool}
    onClose={() => (showNodeEditor = false)}
  />
{/if}
