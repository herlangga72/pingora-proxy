<script>
  import { onMount } from 'svelte';

  let { certs = $bindable([]), toast = () => {} } = $props();

  const providers = [
    ['cloudflare', 'Cloudflare'],
    ['digitalocean', 'DigitalOcean'],
    ['hetzner', 'Hetzner'],
    ['duckdns', 'DuckDNS'],
    ['linode', 'Linode'],
    ['gandi', 'Gandi'],
    ['namecheap', 'Namecheap'],
    ['google', 'Google Cloud DNS'],
    ['route53', 'Route 53']
  ];

  let acmeDomain = $state('');
  let acmeEmail = $state('');
  let method = $state('auto');
  let dnsConfigId = $state('');
  let dnsProvider = $state('cloudflare');
  let dnsToken = $state('');
  let webroot = $state('/var/www/certbot');
  let cPat = $state('');
  let cCert = $state('');
  let cKey = $state('');

  let dnsConfigs = $state([]);
  let dnsForm = $state({
    id: '',
    name: '',
    provider: 'cloudflare',
    token: '',
    email: '',
    api_key: '',
    username: '',
    access_key: '',
    secret_key: '',
    region: '',
    project: ''
  });
  let editingDns = $state(false);

  let isWildcard = $derived(acmeDomain.includes('*'));
  let effectiveMethod = $derived(isWildcard ? 'dns' : method);

  onMount(() => {
    loadDnsConfigs();
  });

  async function loadDnsConfigs() {
    const res = await fetch('/api/dns-configs');
    if (res.ok) dnsConfigs = await res.json();
  }

  function resetDnsForm() {
    editingDns = false;
    dnsForm = {
      id: '',
      name: '',
      provider: 'cloudflare',
      token: '',
      email: '',
      api_key: '',
      username: '',
      access_key: '',
      secret_key: '',
      region: '',
      project: ''
    };
  }

  function editDnsConfig(config) {
    editingDns = true;
    dnsForm = {
      id: config.id,
      name: config.name || '',
      provider: config.provider || 'cloudflare',
      token: '',
      email: config.email || '',
      api_key: '',
      username: config.username || '',
      access_key: '',
      secret_key: '',
      region: config.region || '',
      project: config.project || ''
    };
  }

  async function saveDnsConfig() {
    const res = await fetch('/api/dns-configs', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(dnsForm)
    });
    if (!res.ok) {
      toast(await res.text());
      return;
    }
    toast(`Saved DNS configuration ${dnsForm.name || dnsForm.provider}`);
    resetDnsForm();
    await loadDnsConfigs();
  }

  async function delDnsConfig(config) {
    if (!confirm(`Delete DNS configuration ${config.name}?`)) return;
    const res = await fetch('/api/dns-configs', {
      method: 'DELETE',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ id: config.id })
    });
    if (!res.ok) {
      toast(await res.text());
      return;
    }
    if (dnsConfigId === config.id) dnsConfigId = '';
    toast(`Deleted DNS configuration ${config.name}`);
    await loadDnsConfigs();
  }

  function credentialSummary(config) {
    const parts = [];
    if (config.has_token) parts.push('token set');
    if (config.has_api_key) parts.push('API key set');
    if (config.has_secret) parts.push('secret set');
    if (config.email) parts.push(config.email);
    if (config.username) parts.push(config.username);
    if (config.region) parts.push(config.region);
    if (config.project) parts.push(config.project);
    return parts.join(' · ') || 'no credentials';
  }

  async function issueAcme() {
    if (!acmeDomain.trim() || !acmeEmail.trim()) return;
    if (effectiveMethod === 'dns' && !dnsConfigId && !dnsToken.trim()) {
      toast('DNS validation requires a saved DNS configuration or inline token');
      return;
    }
    toast(`Requesting Let's Encrypt cert for ${acmeDomain} (${effectiveMethod})...`);
    const res = await fetch('/api/certs/issue', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        domain: acmeDomain.trim(),
        email: acmeEmail.trim(),
        method: effectiveMethod,
        webroot: webroot.trim() || '/var/www/certbot',
        dns_config_id: effectiveMethod === 'dns' ? dnsConfigId : '',
        dns_provider: effectiveMethod === 'dns' && !dnsConfigId ? dnsProvider : '',
        dns_token: effectiveMethod === 'dns' && !dnsConfigId ? dnsToken.trim() : ''
      })
    });
    if (res.ok) {
      const cRes = await fetch('/api/certs');
      if (cRes.ok) certs = await cRes.json();
      toast(`Issued cert for ${acmeDomain}`);
      acmeDomain = '';
      dnsToken = '';
    } else {
      const text = (await res.text()).trim();
      toast(text ? text.slice(0, 400) : 'Certbot failed (check DNS / token / port 80)');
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
      certs = [
        ...certs.filter((c) => c.pattern !== cPat.trim()),
        { pattern: cPat.trim(), cert_path: cCert.trim(), key_path: cKey.trim() }
      ];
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
</script>

<div class="card">
  <div class="toolbar toolbar-row">
    <div>
      <div class="section-title" style="margin:0">DNS provider configurations</div>
      <div class="help">Save multiple DNS accounts and API tokens for DNS-01 certificate validation, including several Cloudflare tokens or zones. Secrets are stored on the server and never returned to the browser.</div>
    </div>
    {#if editingDns}
      <button class="btn ghost" onclick={resetDnsForm}>New configuration</button>
    {/if}
  </div>

  <div class="grid2">
    <label class="field">Name
      <input bind:value={dnsForm.name} class="inp" placeholder="e.g. Cloudflare main account" />
    </label>
    <label class="field">Provider
      <select bind:value={dnsForm.provider} class="inp">
        {#each providers as [value, label]}
          <option {value}>{label}</option>
        {/each}
      </select>
    </label>

    {#if dnsForm.provider === 'cloudflare'}
      <label class="field">API token
        <input type="password" bind:value={dnsForm.token} class="inp" placeholder="Cloudflare API token (Zone.DNS edit)" />
        <span class="help">Recommended. Leave empty when editing to keep the saved token.</span>
      </label>
      <div></div>
      <label class="field">Account email (global key mode)
        <input bind:value={dnsForm.email} class="inp" placeholder="you@example.com" />
      </label>
      <label class="field">Global API key
        <input type="password" bind:value={dnsForm.api_key} class="inp" placeholder="optional, legacy global API key" />
      </label>
    {:else if dnsForm.provider === 'namecheap'}
      <label class="field">Username
        <input bind:value={dnsForm.username} class="inp" placeholder="Namecheap username" />
      </label>
      <label class="field">API key
        <input type="password" bind:value={dnsForm.token} class="inp" placeholder="Namecheap API key" />
      </label>
    {:else if dnsForm.provider === 'google'}
      <label class="field">Service account JSON
        <textarea bind:value={dnsForm.token} class="inp mono" rows="3" placeholder="Paste service account JSON key"></textarea>
      </label>
      <label class="field">Project id
        <input bind:value={dnsForm.project} class="inp" placeholder="optional GCP project id" />
      </label>
    {:else if dnsForm.provider === 'route53'}
      <label class="field">Access key id
        <input bind:value={dnsForm.access_key} class="inp" placeholder="AKIA..." />
      </label>
      <label class="field">Secret access key
        <input type="password" bind:value={dnsForm.secret_key} class="inp" placeholder="AWS secret access key" />
      </label>
      <label class="field">Region
        <input bind:value={dnsForm.region} class="inp" placeholder="us-east-1" />
      </label>
    {:else}
      <label class="field">API token
        <input type="password" bind:value={dnsForm.token} class="inp" placeholder="Provider API token" />
        <span class="help">Leave empty when editing to keep the saved token.</span>
      </label>
    {/if}
  </div>
  <div class="check-row" style="margin-bottom:1rem">
    <button class="btn primary" onclick={saveDnsConfig}>{editingDns ? 'Update DNS configuration' : 'Add DNS configuration'}</button>
    {#if editingDns}
      <button class="btn ghost" onclick={resetDnsForm}>Cancel</button>
    {/if}
  </div>

  {#if dnsConfigs.length}
    <table>
      <thead><tr><th>Name</th><th>Provider</th><th>Credentials</th><th class="right">Action</th></tr></thead>
      <tbody>
        {#each dnsConfigs as config}
          <tr>
            <td class="bold">{config.name}</td>
            <td><span class="badge">{config.provider}</span></td>
            <td class="muted">{credentialSummary(config)}</td>
            <td class="right">
              <button class="btn ghost" onclick={() => editDnsConfig(config)}>Edit</button>
              <button class="btn danger" onclick={() => delDnsConfig(config)}>Delete</button>
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  {:else}
    <div class="muted" style="margin-bottom:.5rem">No DNS configurations saved yet.</div>
  {/if}
</div>

<div class="card" style="margin-top:1rem">
  <div class="form-grid" style="padding-bottom:1rem;border-bottom:1px solid #e5e7ef;margin-bottom:1rem">
    <input bind:value={acmeDomain} placeholder="Domain (app.example.com or *.example.com)" class="inp" />
    <input bind:value={acmeEmail} placeholder="ACME Email" class="inp" />
    {#if isWildcard}
      <select class="inp sm warn" disabled><option>DNS challenge (required for wildcard)</option></select>
    {:else}
      <select bind:value={method} class="inp sm">
        <option value="auto">Auto (webroot)</option>
        <option value="webroot">Webroot (port 80)</option>
        <option value="standalone">Standalone (port 80)</option>
        <option value="dns">DNS API</option>
      </select>
    {/if}
    {#if effectiveMethod === 'webroot'}
      <input bind:value={webroot} placeholder="Webroot (/var/www/certbot)" class="inp" />
    {/if}
    <button onclick={issueAcme} class="btn success">Issue Let's Encrypt</button>
  </div>

  {#if effectiveMethod === 'dns'}
    <div class="grid2" style="margin-bottom:1rem">
      <label class="field">DNS configuration
        <select bind:value={dnsConfigId} class="inp sm">
          <option value="">Inline / one-off config</option>
          {#each dnsConfigs as config}
            <option value={config.id}>{config.name} ({config.provider})</option>
          {/each}
        </select>
        <span class="help">Pick a saved configuration or enter a one-off provider and token below.</span>
      </label>
      {#if !dnsConfigId}
        <label class="field">Provider
          <select bind:value={dnsProvider} class="inp sm">
            <option value="cloudflare">Cloudflare</option>
            <option value="digitalocean">DigitalOcean</option>
            <option value="hetzner">Hetzner</option>
            <option value="duckdns">DuckDNS</option>
            <option value="linode">Linode</option>
            <option value="gandi">Gandi</option>
          </select>
        </label>
        <label class="field">API token
          <input type="password" bind:value={dnsToken} placeholder="DNS API token" class="inp warn" />
        </label>
      {/if}
    </div>
  {/if}

  <div class="form-grid">
    <input bind:value={cPat} placeholder="Pattern (*.example.com)" class="inp" />
    <input bind:value={cCert} placeholder="Cert path" class="inp" />
    <input bind:value={cKey} placeholder="Key path" class="inp" />
    <button onclick={saveCert} class="btn primary">Save Cert</button>
  </div>
  <div class="help" style="margin:-.4rem 0 1rem">
    Issue uses webroot for single domains and DNS-01 for wildcards. Manual mappings are matched by certificate pattern and hot-reloaded by the proxy.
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
