<script>
  let { certs = $bindable([]), toast = () => {} } = $props();

  let acmeDomain = $state('');
  let acmeEmail = $state('');
  let dnsProvider = $state('cloudflare');
  let dnsToken = $state('');
  let cPat = $state('');
  let cCert = $state('');
  let cKey = $state('');

  let isWildcard = $derived(acmeDomain.includes('*'));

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
  <div class="form-grid" style="padding-bottom:1rem;border-bottom:1px solid #e5e7ef;margin-bottom:1rem">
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
  <div class="help" style="margin:-.4rem 0 1rem">
    Issue uses DNS validation for wildcards. Manual mappings are matched by certificate pattern and hot-reloaded by the proxy.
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
