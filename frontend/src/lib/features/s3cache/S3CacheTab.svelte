<script>
  import { onMount } from 'svelte';

  let { toast = () => {} } = $props();

  let loaded = $state(false);
  let saving = $state(false);
  let enabled = $state(false);
  let bucket = $state('');
  let region = $state('ap-southeast-1');
  let prefix = $state('pingora-cache');
  let endpoint = $state('');
  let cdnBaseUrl = $state('');
  let pathStyle = $state(false);
  let accessKey = $state('');
  let secretKey = $state('');
  let secretKeySet = $state(false);
  let sessionToken = $state('');
  let sessionTokenSet = $state(false);
  let ttlSecs = $state(86400);
  let maxObjectMb = $state(4);
  let hostsText = $state('');
  let pathsText = $state('');
  let extensionsText = $state('');
  let active = $state(false);
  let stats = $state({ hits: 0, misses: 0, puts: 0, errors: 0 });

  function splitList(value) {
    return value
      .split(',')
      .map((item) => item.trim())
      .filter(Boolean);
  }

  function apply(payload) {
    const config = payload.config ?? {};
    enabled = !!config.enabled;
    bucket = config.bucket ?? '';
    region = config.region ?? 'ap-southeast-1';
    prefix = config.prefix ?? 'pingora-cache';
    endpoint = config.endpoint ?? '';
    cdnBaseUrl = config.cdn_base_url ?? '';
    pathStyle = !!config.path_style;
    accessKey = config.access_key ?? '';
    secretKey = '';
    secretKeySet = !!payload.secret_key_set;
    sessionToken = '';
    sessionTokenSet = !!payload.session_token_set;
    ttlSecs = config.ttl_secs ?? 86400;
    maxObjectMb = Math.round(((config.max_object_bytes ?? 4194304) / 1048576) * 10) / 10;
    hostsText = (config.hosts ?? []).join(', ');
    pathsText = (config.paths ?? []).join(', ');
    extensionsText = (config.extensions ?? []).join(', ');
    active = !!payload.active;
    stats = payload.stats ?? { hits: 0, misses: 0, puts: 0, errors: 0 };
    loaded = true;
  }

  async function load() {
    const res = await fetch('/api/s3-cache');
    if (res.ok) {
      apply(await res.json());
    } else {
      toast(await res.text());
    }
  }

  async function save() {
    saving = true;
    try {
      const res = await fetch('/api/s3-cache', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          enabled,
          bucket: bucket.trim(),
          region: region.trim(),
          prefix: prefix.trim(),
          endpoint: endpoint.trim(),
          cdn_base_url: cdnBaseUrl.trim(),
          path_style: pathStyle,
          access_key: accessKey.trim(),
          secret_key: secretKey,
          session_token: sessionToken,
          ttl_secs: Number(ttlSecs) || 0,
          max_object_bytes: Math.round((Number(maxObjectMb) || 0) * 1048576),
          hosts: splitList(hostsText),
          paths: splitList(pathsText),
          extensions: splitList(extensionsText)
        })
      });
      if (!res.ok) {
        toast(await res.text());
        return;
      }
      apply(await res.json());
      toast(enabled ? 'S3 cache saved and reloaded' : 'S3 cache disabled');
    } finally {
      saving = false;
    }
  }

  onMount(load);
</script>

<div class="stats-grid">
  <div class="stat-card">
    <div class="stat-lbl">Status</div>
    <div class="stat-val">{active ? 'Active' : enabled ? 'Not active' : 'Off'}</div>
    <div class="stat-sub">L2 for selected static responses</div>
  </div>
  <div class="stat-card">
    <div class="stat-lbl">S3 Hits</div>
    <div class="stat-val">{stats.hits ?? 0}</div>
    <div class="stat-sub">Misses: {stats.misses ?? 0}</div>
  </div>
  <div class="stat-card">
    <div class="stat-lbl">Uploads</div>
    <div class="stat-val">{stats.puts ?? 0}</div>
    <div class="stat-sub">Errors: {stats.errors ?? 0}</div>
  </div>
</div>

<div class="card" style="margin-top:1rem">
  <div class="section-title">Bucket</div>
  <div class="grid2">
    <label class="field">
      Bucket
      <input class="inp" bind:value={bucket} placeholder="my-proxy-cache" />
    </label>
    <label class="field">
      Region
      <input class="inp" bind:value={region} placeholder="ap-southeast-1" />
    </label>
    <label class="field">
      Key prefix
      <input class="inp" bind:value={prefix} placeholder="pingora-cache" />
    </label>
    <label class="field">
      Custom endpoint <span class="help">Optional, for MinIO or another S3-compatible service.</span>
      <input class="inp" bind:value={endpoint} placeholder="https://s3.example.com" />
    </label>
    <label class="field">
      CloudFront base URL <span class="help">Optional. Reads cached objects through CloudFront instead of S3.</span>
      <input class="inp" bind:value={cdnBaseUrl} placeholder="https://cdn.example.com" />
    </label>
  </div>

  <div class="section-title">Credentials</div>
  <div class="grid2">
    <label class="field">
      Access key
      <input class="inp" bind:value={accessKey} autocomplete="off" spellcheck="false" />
    </label>
    <label class="field">
      Secret key
      <input
        class="inp"
        type="password"
        bind:value={secretKey}
        autocomplete="new-password"
        placeholder={secretKeySet ? 'Stored; leave blank to keep' : 'Required when enabled'}
      />
    </label>
    <label class="field">
      Session token <span class="help">Optional, for temporary IAM credentials.</span>
      <input
        class="inp"
        type="password"
        bind:value={sessionToken}
        autocomplete="new-password"
        placeholder={sessionTokenSet ? 'Stored; leave blank to keep' : 'Optional'}
      />
    </label>
  </div>

  <div class="section-title">Scope</div>
  <div class="grid2">
    <label class="field">
      Hosts <span class="help">Comma separated. <code>*</code> and <code>*.domain</code> are supported.</span>
      <input class="inp" bind:value={hostsText} placeholder="pdf.example.com, *.example.com" />
    </label>
    <label class="field">
      Path prefixes <span class="help">Comma separated. Leave empty for all paths.</span>
      <input class="inp" bind:value={pathsText} placeholder="/assets, /static" />
    </label>
    <label class="field">
      Extensions <span class="help">Comma separated. Leave empty for all files.</span>
      <input class="inp" bind:value={extensionsText} placeholder=".js, .css, .woff2" />
    </label>
  </div>

  <div class="section-title">Limits</div>
  <div class="grid2">
    <label class="field">
      Object TTL <span class="help">Seconds. Capped by the origin response.</span>
      <input class="inp" type="number" min="1" max="604800" bind:value={ttlSecs} />
    </label>
    <label class="field">
      Max object size <span class="help">MiB. Larger responses skip the L2 cache.</span>
      <input class="inp" type="number" min="0.0625" max="64" step="0.5" bind:value={maxObjectMb} />
    </label>
  </div>

  <div class="option-grid">
    <label class="option">
      <input type="checkbox" bind:checked={enabled} />
      <span>
        <strong>Enable S3 L2 cache</strong>
        <small>Serve selected cacheable responses from S3 when the in-memory cache misses.</small>
      </span>
    </label>
    <label class="option">
      <input type="checkbox" bind:checked={pathStyle} />
      <span>
        <strong>Path-style addressing</strong>
        <small>Required by most non-AWS endpoints. Bucket names with dots also need this.</small>
      </span>
    </label>
  </div>

  <div class="toolbar-row" style="margin-top:1rem">
    <button class="btn primary" onclick={save} disabled={saving || !loaded}>
      {saving ? 'Saving...' : 'Save and reload'}
    </button>
    <button class="btn ghost" onclick={load} disabled={saving}>Reload</button>
    <span class="muted">Stored in the control-plane database. No environment variables.</span>
  </div>
</div>
