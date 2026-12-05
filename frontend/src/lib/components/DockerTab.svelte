<script>
  import { onMount } from 'svelte';

  let { toast = () => {}, nodes = [], wgPeers = [], initialTarget = '' } = $props();

  let available = $state(true);
  let containers = $state([]);
  let error = $state('');
  let loading = $state(true);
  let busyId = $state('');
  let logs = $state(null);
  let logsLoading = $state(false);
  let targetNode = $state(initialTarget || '');

  function endpoint(path) {
    if (!targetNode) return `/api/${path}`;
    const separator = path.includes('?') ? '&' : '?';
    const target = targetNode.startsWith('peer:')
      ? `peer=${encodeURIComponent(targetNode.slice(5))}`
      : `node=${encodeURIComponent(targetNode)}`;
    return `/api/manage/${path}${separator}${target}`;
  }

  onMount(() => {
    load();
    const timer = setInterval(load, 10000);
    return () => clearInterval(timer);
  });

  async function load() {
    const res = await fetch(endpoint('docker'));
    if (!res.ok) {
      available = false;
      error = await res.text();
    } else {
      const data = await res.json();
      available = data.available;
      containers = data.containers || [];
      error = data.error || '';
    }
    loading = false;
  }

  async function act(container, action) {
    busyId = container.id;
    const res = await fetch(endpoint('docker/action'), {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ id: container.id, action })
    });
    busyId = '';
    if (!res.ok) {
      toast(await res.text());
      return;
    }
    toast(`${action} ${container.name}`);
    await load();
  }

  async function openLogs(container) {
    logsLoading = true;
    logs = { name: container.name, text: '' };
    const res = await fetch(endpoint(`docker/logs?id=${encodeURIComponent(container.id)}&tail=300`));
    if (res.ok) {
      const data = await res.json();
      logs = { name: container.name, text: data.logs || '', truncated: data.truncated };
    } else {
      logs = { name: container.name, text: await res.text() };
    }
    logsLoading = false;
  }

  function switchTarget() {
    logs = null;
    loading = true;
    load();
  }

</script>

<div class="card">
  <div class="toolbar toolbar-row">
    <div>
      <div class="section-title" style="margin:0">Docker containers</div>
      <div class="help">Containers on this host through the Docker CLI. Registered nodes with an SSH user use SSH; nodes without one use the Pingora agent. The list refreshes every 10 seconds.</div>
    </div>
    <div class="check-row" style="margin:0">
      <select bind:value={targetNode} onchange={switchTarget} class="inp sm">
        <option value="">Control plane</option>
        {#each nodes as node}<option value={node.id}>{node.name}</option>{/each}
        {#each wgPeers as peer}<option value={`peer:${peer.wg_ip}`}>{peer.name || peer.wg_ip} ({peer.interface})</option>{/each}
      </select>
      <button class="btn ghost" onclick={load}>Refresh</button>
    </div>
  </div>

  {#if loading}
    <div class="muted">Loading Docker containers...</div>
  {:else if !available}
    <div class="callout error"><strong>Docker unavailable.</strong> {error || 'The Docker socket is not reachable.'}</div>
  {:else if !containers.length}
    <div class="muted">No containers found.</div>
  {:else}
    <table>
      <thead>
        <tr><th>Container</th><th>Image</th><th>State</th><th>Status</th><th>Ports</th><th class="right">Actions</th></tr>
      </thead>
      <tbody>
        {#each containers as c}
          <tr>
            <td>
              <div class="bold">{c.name}</div>
              <div class="mono muted">{c.id.slice(0, 12)}</div>
            </td>
            <td class="mono">{c.image}</td>
            <td><span class="status" class:ok={c.state === 'running'} class:err={c.state !== 'running' && c.state !== 'paused'} class:warn={c.state === 'paused'}>{c.state}</span></td>
            <td class="muted" style="margin:0">{c.status}</td>
            <td class="mono">{c.ports || '—'}</td>
            <td class="right">
              {#if c.state === 'running'}
                <button class="btn ghost" onclick={() => act(c, 'stop')} disabled={busyId === c.id}>Stop</button>
                <button class="btn ghost" onclick={() => act(c, 'restart')} disabled={busyId === c.id}>Restart</button>
              {:else}
                <button class="btn ghost" onclick={() => act(c, 'start')} disabled={busyId === c.id}>Start</button>
              {/if}
              <button class="btn ghost" onclick={() => openLogs(c)}>Logs</button>
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  {/if}
</div>

{#if logs}
  <div class="modal-backdrop" onclick={() => (logs = null)}>
    <div class="modal wide" role="dialog" aria-modal="true" onclick={(e) => e.stopPropagation()}>
      <div class="modal-head">
        <div>
          <div class="modal-title">Logs: {logs.name}</div>
          <div class="muted">Last 300 lines, with timestamps.</div>
        </div>
        <button class="btn ghost" onclick={() => (logs = null)}>Close</button>
      </div>
      <div class="modal-body">
        {#if logsLoading}
          <div class="muted">Loading logs...</div>
        {:else}
          <pre class="cmd log-pre">{logs.text || '(no output)'}</pre>
          {#if logs.truncated}<div class="help">Output was truncated at 512 KiB.</div>{/if}
        {/if}
      </div>
    </div>
  </div>
{/if}
