<script>
  let { node, nodes = $bindable([]), nodeInstall = $bindable(''), toast = () => {}, onClose } = $props();

  let draft = $state({ ...node });
  let routesJson = $state(JSON.stringify(node.routes || {}, null, 2));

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
    draft = { ...draft, ...data.node };
    toast(`Saved node ${data.node.name}`);
  }

  async function saveRoutes() {
    let parsed;
    try {
      parsed = JSON.parse(routesJson);
      if (!parsed || Array.isArray(parsed) || typeof parsed !== 'object') throw new Error('Routes must be a JSON object');
    } catch (err) {
      toast(err.message);
      return;
    }
    const res = await fetch('/api/nodes/routes', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ id: draft.id, routes: parsed })
    });
    if (!res.ok) {
      toast(await res.text());
      return;
    }
    nodes = nodes.map((n) =>
      n.id === draft.id ? { ...n, routes: parsed, routes_count: Object.keys(parsed).length } : n
    );
    draft = { ...draft, routes: parsed };
    toast('Node routes saved');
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
</script>

<div class="modal-backdrop" onclick={onClose}>
  <div class="modal" role="dialog" aria-modal="true" onclick={(e) => e.stopPropagation()}>
    <div class="modal-head">
      <div>
        <div class="modal-title">Node {draft.name}</div>
        <div class="muted">{draft.id}</div>
      </div>
      <button class="btn ghost" onclick={onClose}>Close</button>
    </div>
    <div class="modal-body">
      <div class="section-title">Identity and endpoint</div>
      <div class="grid2">
        <label class="field">Name<input bind:value={draft.name} class="inp" /><span class="help">Display name in the registry and logs. It does not change routing.</span></label>
        <label class="field">Public host<input bind:value={draft.host} class="inp" placeholder="node2.example.com" /><span class="help">Hostname routed to this node. Changing it moves the public route and removes the old host route.</span></label>
        <label class="field">WireGuard IP<input bind:value={draft.wg_ip} class="inp" /><span class="help">Node address on the WireGuard backbone. The edge and health checks connect here.</span></label>
        <label class="field">Listener port<input type="number" bind:value={draft.port} class="inp" /><span class="help">Pingora listener port on that WireGuard address. The public route and monitoring targets use this port.</span></label>
      </div>
      <div class="check-row">
        <button class="btn primary" onclick={saveDetails}>Save Node</button>
        <button class="btn ghost" onclick={rotateToken}>Rotate Token</button>
      </div>
      {#if nodeInstall}
        <div class="install-box" style="margin-top:1rem">
          <div class="install-head"><span>New one-time install command</span><button class="btn ghost" onclick={copyInstall}>Copy</button></div>
          <pre class="cmd">{nodeInstall}</pre>
        </div>
      {/if}

      <div class="section-title">Node-local routes, JSON</div>
      <div class="muted" style="margin-bottom:.4rem">This is the route table the node pulls. It maps hostnames to services on that node.</div>
      <textarea bind:value={routesJson} rows="16" class="inp mono" spellcheck="false"></textarea>
      <div class="help">Each key is a hostname served by this node. Use the same route fields as the edge editor, for example a local upstream or static directory. The node applies changes on its next 30-second sync.</div>
      <div class="check-row" style="margin-top:.75rem">
        <button class="btn primary" onclick={saveRoutes}>Save Node Routes</button>
        <button class="btn ghost" onclick={() => (routesJson = JSON.stringify(draft.routes || {}, null, 2))}>Reset</button>
      </div>
    </div>
  </div>
</div>
