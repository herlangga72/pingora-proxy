<script>
  import { onMount } from 'svelte';

  let { toast = () => {} } = $props();

  let interfaces = $state([]);
  let loading = $state(true);
  let error = $state('');
  let showAdd = $state(false);
  let busy = $state(false);
  let generated = $state(null);
  let draft = $state({
    interface: '',
    public_key: '',
    allowed_ips: '',
    endpoint: '',
    persistent_keepalive: 0,
    generate: true,
    generate_psk: true,
    preshared_key: ''
  });

  onMount(load);

  async function load() {
    loading = true;
    error = '';
    const res = await fetch('/api/wireguard');
    if (res.ok) {
      const data = await res.json();
      interfaces = data.interfaces || [];
      if (!draft.interface && interfaces.length) draft.interface = interfaces[0].name;
    } else {
      error = await res.text();
    }
    loading = false;
  }

  function openAdd(interfaceName = '') {
    draft = {
      interface: interfaceName || interfaces[0]?.name || '',
      public_key: '',
      allowed_ips: '',
      endpoint: '',
      persistent_keepalive: 0,
      generate: true,
      generate_psk: true,
      preshared_key: ''
    };
    generated = null;
    showAdd = true;
  }

  async function addPeer() {
    if (!draft.interface) {
      toast('Choose an interface');
      return;
    }
    if (!draft.allowed_ips.trim()) {
      toast('Allowed IPs are required');
      return;
    }
    busy = true;
    const res = await fetch('/api/wireguard/peers', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(draft)
    });
    busy = false;
    if (!res.ok) {
      toast(await res.text());
      return;
    }
    generated = await res.json();
    showAdd = false;
    await load();
    toast(generated.persisted ? 'Peer added and saved' : 'Peer added for this boot only');
  }

  async function removePeer(iface, peer) {
    if (!confirm(`Remove peer ${peer.name || peer.wg_ip} from ${iface}?`)) return;
    busy = true;
    const res = await fetch('/api/wireguard/peers', {
      method: 'DELETE',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ interface: iface, public_key: peer.public_key })
    });
    busy = false;
    if (!res.ok) {
      toast(await res.text());
      return;
    }
    await load();
    toast('Peer removed');
  }

  async function copy(text, label) {
    try {
      await navigator.clipboard.writeText(text);
      toast(`${label} copied`);
    } catch {
      toast('Copy failed');
    }
  }

  function formatAgo(unixSec) {
    if (!unixSec) return 'never';
    const diff = Math.max(0, Math.floor(Date.now() / 1000) - unixSec);
    if (diff < 60) return `${diff}s ago`;
    if (diff < 3600) return `${Math.floor(diff / 60)}m ago`;
    if (diff < 86400) return `${Math.floor(diff / 3600)}h ago`;
    return `${Math.floor(diff / 86400)}d ago`;
  }

  function formatBytes(value) {
    const n = Number(value || 0);
    if (n < 1024) return `${n} B`;
    if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KiB`;
    if (n < 1024 * 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MiB`;
    return `${(n / (1024 * 1024 * 1024)).toFixed(2)} GiB`;
  }
</script>

<div class="card">
  <div class="toolbar toolbar-row">
    <div>
      <div class="section-title" style="margin:0">WireGuard interfaces</div>
      <div class="help">Server-level peers on this host. Private keys and preshared keys are never returned except for a peer you just generate.</div>
    </div>
    <div class="check-row" style="margin:0">
      <button class="btn ghost" onclick={load}>Refresh</button>
      <button class="btn primary" onclick={() => openAdd()} disabled={!interfaces.length}>Add Peer</button>
    </div>
  </div>

  {#if loading}
    <div class="muted">Loading WireGuard status...</div>
  {:else if error}
    <div class="callout error"><strong>WireGuard unavailable.</strong> {error}</div>
  {:else if !interfaces.length}
    <div class="muted">No WireGuard interfaces found.</div>
  {:else}
    {#each interfaces as iface}
      <div class="wg-interface">
        <div class="wg-head">
          <div>
            <span class="bold">{iface.name}</span>
            <span class="badge">{iface.peers.length} peers</span>
            <span class="badge">udp {iface.listen_port}</span>
            {#if iface.fwmark}<span class="badge">fwmark {iface.fwmark}</span>{/if}
          </div>
          <button class="btn ghost" onclick={() => openAdd(iface.name)}>Add peer</button>
        </div>
        <div class="mono muted" style="margin-bottom:.5rem">public key {iface.public_key}</div>
        <table>
          <thead>
            <tr><th>Peer</th><th>Allowed IPs</th><th>Endpoint</th><th>Handshake</th><th>Transfer</th><th class="right">Action</th></tr>
          </thead>
          <tbody>
            {#each iface.peers as peer}
              <tr>
                <td>
                  <div class="bold">{peer.name || peer.wg_ip}</div>
                  <div class="mono muted">{peer.public_key}</div>
                  {#if peer.preshared}<span class="badge">PSK</span>{/if}
                </td>
                <td class="mono">{peer.allowed_ips.join(', ')}</td>
                <td class="mono">{peer.endpoint || '—'}</td>
                <td><span class="status" class:ok={peer.latest_handshake_unix > 0} class:err={!peer.latest_handshake_unix}>{formatAgo(peer.latest_handshake_unix)}</span></td>
                <td class="mono">↓ {formatBytes(peer.rx_bytes)} / ↑ {formatBytes(peer.tx_bytes)}</td>
                <td class="right"><button class="btn danger" onclick={() => removePeer(iface.name, peer)}>Remove</button></td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/each}
  {/if}
</div>

{#if showAdd}
  <div class="modal-backdrop" onclick={() => (showAdd = false)}>
    <div class="modal" role="dialog" aria-modal="true" onclick={(e) => e.stopPropagation()}>
      <div class="modal-head">
        <div>
          <div class="modal-title">Add WireGuard peer</div>
          <div class="muted">The peer is applied with <code>wg set</code> and saved with <code>wg-quick save</code> when a config exists.</div>
        </div>
        <button class="btn ghost" onclick={() => (showAdd = false)}>Close</button>
      </div>
      <div class="modal-body">
        <div class="grid2">
          <label class="field">Interface
            <select bind:value={draft.interface} class="inp">
              {#each interfaces as iface}<option value={iface.name}>{iface.name}</option>{/each}
            </select>
            <span class="help">Local WireGuard interface to modify.</span>
          </label>
          <label class="field">Persistent keepalive
            <input type="number" min="0" max="65535" bind:value={draft.persistent_keepalive} class="inp" />
            <span class="help">Seconds between keepalive packets. Use 25 for a peer behind NAT, 0 to disable.</span>
          </label>
        </div>

        <div class="option-grid">
          <label class="option"><input type="checkbox" bind:checked={draft.generate} /><span><strong>Generate keypair</strong><small>Create a new private/public keypair. The private key is shown once.</small></span></label>
          <label class="option"><input type="checkbox" bind:checked={draft.generate_psk} /><span><strong>Generate preshared key</strong><small>Adds an extra symmetric layer. The PSK is shown once.</small></span></label>
        </div>

        {#if !draft.generate}
          <label class="field">Peer public key
            <input bind:value={draft.public_key} placeholder="base64 public key" class="inp mono" />
            <span class="help">44-character WireGuard public key from the client.</span>
          </label>
        {/if}

        <label class="field">Allowed IPs
          <input bind:value={draft.allowed_ips} placeholder="10.8.0.9/32" class="inp mono" />
          <span class="help">Comma-separated CIDRs routed to this peer. For a client use one /32 or /128.</span>
        </label>
        <label class="field">Endpoint
          <input bind:value={draft.endpoint} placeholder="optional, host:port" class="inp mono" />
          <span class="help">Optional initial endpoint. Leave empty when the peer will connect to this server.</span>
        </label>
      </div>
      <div class="modal-foot">
        <button class="btn ghost" onclick={() => (showAdd = false)}>Cancel</button>
        <button class="btn primary" onclick={addPeer} disabled={busy}>{busy ? 'Adding...' : 'Add Peer'}</button>
      </div>
    </div>
  </div>
{/if}

{#if generated}
  <div class="modal-backdrop" onclick={() => (generated = null)}>
    <div class="modal" role="dialog" aria-modal="true" onclick={(e) => e.stopPropagation()}>
      <div class="modal-head">
        <div><div class="modal-title">Peer created</div><div class="muted">Copy these values now. They are not shown again.</div></div>
        <button class="btn ghost" onclick={() => (generated = null)}>Close</button>
      </div>
      <div class="modal-body">
        {#if generated.private_key}
          <div class="install-box">
            <div class="install-head"><span>Client private key</span><button class="btn ghost" onclick={() => copy(generated.private_key, 'Private key')}>Copy</button></div>
            <pre class="cmd">{generated.private_key}</pre>
          </div>
        {/if}
        <div class="install-box">
          <div class="install-head"><span>Peer public key</span><button class="btn ghost" onclick={() => copy(generated.public_key, 'Public key')}>Copy</button></div>
          <pre class="cmd">{generated.public_key}</pre>
        </div>
        {#if generated.preshared_key}
          <div class="install-box">
            <div class="install-head"><span>Preshared key</span><button class="btn ghost" onclick={() => copy(generated.preshared_key, 'Preshared key')}>Copy</button></div>
            <pre class="cmd">{generated.preshared_key}</pre>
          </div>
        {/if}
        <div class="help">Persistence: {generated.persisted ? 'saved to the wg-quick config' : 'runtime only, no wg-quick config was found'}. {generated.warning || ''}</div>
      </div>
    </div>
  </div>
{/if}
