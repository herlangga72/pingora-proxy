<script>
  let { draft, editingHost = '', onSave, onClose } = $props();
  let mode = $state(draft.static_root ? 'static' : 'proxy');
  let section = $state('serving');
  let saving = $state(false);

  const sections = [
    { id: 'serving', label: 'Serving' },
    { id: 'compression', label: 'Compression' },
    { id: 'limits', label: 'Limits' },
    { id: 'access', label: 'Access' },
    { id: 'headers', label: 'Headers' }
  ];

  async function submit() {
    saving = true;
    try {
      await onSave?.({ draft, mode });
    } finally {
      saving = false;
    }
  }
</script>

<div class="modal-backdrop" onclick={onClose}>
  <div class="modal wide" role="dialog" aria-modal="true" onclick={(e) => e.stopPropagation()}>
    <div class="modal-head">
      <div>
        <div class="modal-title">{editingHost ? `Edit ${editingHost}` : 'Add upstream'}</div>
        <div class="muted">Choose a serving mode, then move between settings tabs without losing edits.</div>
      </div>
      <button class="btn ghost" onclick={onClose}>Close</button>
    </div>

    <div class="modal-body">
      <div class="mode-tabs" role="tablist" aria-label="Upstream type">
        <button
          type="button"
          role="tab"
          aria-selected={mode === 'proxy'}
          class="mode-tab"
          class:active={mode === 'proxy'}
          onclick={() => (mode = 'proxy')}
        >
          <span class="mode-mark">P</span>
          <span>
            <strong>Proxy upstream</strong>
            <small>Forward requests to a server, optionally compress the transfer.</small>
          </span>
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={mode === 'static'}
          class="mode-tab"
          class:active={mode === 'static'}
          onclick={() => (mode = 'static')}
        >
          <span class="mode-mark">S</span>
          <span>
            <strong>Static file server</strong>
            <small>Serve a directory directly from the edge. No upstream server is contacted.</small>
          </span>
        </button>
      </div>

      <div class="editor-tabs" role="tablist" aria-label="Route settings">
        {#each sections as tab}
          <button
            type="button"
            role="tab"
            aria-selected={section === tab.id}
            class="editor-tab"
            class:active={section === tab.id}
            onclick={() => (section = tab.id)}
          >
            {tab.label}
          </button>
        {/each}
      </div>

      {#if section === 'serving'}
        <div class="section-title">Identity</div>
        <label class="field">What is this route for?
          <input bind:value={draft.description} placeholder="e.g. Home dashboard, Grafana, customer PDF API" class="inp" />
          <span class="help">Short human note stored with the route. It appears in the route list so you can tell services apart months later.</span>
        </label>
        <div class="grid2">
          <label class="field">Host
            <input bind:value={draft.host} placeholder="app.example.com" class="inp" />
            <span class="help">Public hostname matched from the request Host header. This is the key for the whole route.</span>
          </label>
          {#if mode === 'static'}
            <label class="field">Static directory
              <input bind:value={draft.static_root} placeholder="/srv/site" class="inp" />
              <span class="help">Absolute directory served by the edge. Files are read from here and no upstream address is used.</span>
            </label>
          {:else}
            <label class="field">Primary upstream
              <input bind:value={draft.addr} placeholder="10.8.0.2:8080" class="inp" />
              <span class="help">Fallback <code>host:port</code>. Used when Backends is empty.</span>
            </label>
          {/if}
        </div>

        {#if mode === 'static'}
          <div class="callout">
            <strong>Static route.</strong>
            The proxy stores <code>127.0.0.1:1</code> as a placeholder address and never connects to it.
            Compression and access controls still apply to every file response.
          </div>
        {:else}
          <div class="section-title">Upstream pool</div>
          <div class="grid2">
            <label class="field">Backends
              <textarea bind:value={draft.backends} rows="2" placeholder="10.8.0.2:8080, 10.8.0.3:8080" class="inp"></textarea>
              <span class="help">Optional list of <code>host:port</code> targets. If present, the load balancer picks one per request instead of using Primary upstream.</span>
            </label>
            <label class="field">Load balancing
              <select bind:value={draft.lb_mode} class="inp">
                <option value="round_robin">Round robin</option>
                <option value="least_conn">Least connections</option>
                <option value="ip_hash">IP hash</option>
                <option value="random">Random</option>
              </select>
              <span class="help">Round robin rotates. Least connections picks the target with fewest in-flight requests. IP hash keeps one client on one backend. Random picks uniformly.</span>
            </label>
            <label class="field">Protocol
              <select bind:value={draft.protocol} class="inp">
                <option value="auto">Auto</option>
                <option value="h2">HTTP/2</option>
                <option value="h1">HTTP/1.1</option>
              </select>
              <span class="help">Auto probes once and locks HTTP/2 when TLS works, otherwise HTTP/1.1. H2 forces HTTP/2 and requires a TLS upstream. H1 forces HTTP/1.1.</span>
            </label>
            <label class="field">SNI override
              <input bind:value={draft.sni} placeholder="optional" class="inp" />
              <span class="help">TLS server name sent to the upstream. Empty uses the backend host. Useful when the upstream certificate does not match its IP.</span>
            </label>
          </div>

          <div class="option-grid">
            <label class="option"><input type="checkbox" bind:checked={draft.tls} /><span><strong>TLS upstream</strong><small>Encrypt the proxy-to-upstream leg. Certificate verification uses SNI or the backend host.</small></span></label>
            <label class="option"><input type="checkbox" bind:checked={draft.wireguard} /><span><strong>WireGuard</strong><small>Mark the backend as tunneled. Tightens TCP keepalive for the tunnel. The address must be reachable over WG.</small></span></label>
            <label class="option"><input type="checkbox" bind:checked={draft.tcp_keepalive} /><span><strong>TCP keepalive</strong><small>Send keepalive probes so idle upstream sockets stay open.</small></span></label>
            <label class="option"><input type="checkbox" bind:checked={draft.strip_prefix} /><span><strong>Strip prefix</strong><small>Remove Path prefix before forwarding, for example <code>/api/x</code> becomes <code>/x</code>.</small></span></label>
          </div>

          <div class="section-title">Redirect</div>
          <div class="grid2">
            <label class="field">Redirect URL
              <input bind:value={draft.redirect_url} placeholder="https://example.com" class="inp" />
              <span class="help">Return a redirect instead of proxying. Leave empty to proxy normally.</span>
            </label>
            <label class="field">Redirect code
              <input type="number" bind:value={draft.redirect_code} placeholder="301" class="inp" />
              <span class="help">HTTP status for the redirect. Defaults to 301 when a URL is set.</span>
            </label>
          </div>
        {/if}

        <div class="section-title">Path handling</div>
        <div class="grid2">
          <label class="field">Path prefix
            <input bind:value={draft.path_prefix} placeholder="/api" class="inp" />
            <span class="help">Prefix used with Strip prefix. It does not restrict which paths reach the route.</span>
          </label>
        </div>
        {#if mode === 'static'}
          <div class="option-grid">
            <label class="option"><input type="checkbox" bind:checked={draft.strip_prefix} /><span><strong>Strip prefix</strong><small>Remove Path prefix before resolving the file, for example <code>/site/x</code> becomes <code>/x</code>.</small></span></label>
          </div>
        {/if}
      {:else if section === 'compression'}
        <div class="section-title">Compression transfer</div>
        <div class="option-grid compact">
          <label class="option"><input type="checkbox" bind:checked={draft.gzip} /><span><strong>Gzip</strong><small>Broad compatibility.</small></span></label>
          <label class="option"><input type="checkbox" bind:checked={draft.br} /><span><strong>Brotli</strong><small>Best text ratio for modern browsers.</small></span></label>
          <label class="option"><input type="checkbox" bind:checked={draft.zstd} /><span><strong>Zstandard</strong><small>Fast compression with good ratio.</small></span></label>
          <label class="option"><input type="checkbox" bind:checked={draft.deflate} /><span><strong>Deflate</strong><small>Legacy zlib fallback.</small></span></label>
        </div>
        <div class="help">The edge negotiates the highest-q encoding the client advertises. It removes Content-Length, adds Content-Encoding and Vary, and skips already-encoded, ranged, small, or non-text responses.</div>
      {:else if section === 'limits'}
        {#if mode === 'proxy'}
          <div class="section-title">Upstream timeouts</div>
          <div class="grid4">
            <label class="field">Connect ms<input type="number" bind:value={draft.connect_timeout_ms} class="inp" /><span class="help">Maximum time to establish TCP or TLS to the upstream.</span></label>
            <label class="field">Read ms<input type="number" bind:value={draft.read_timeout_ms} class="inp" /><span class="help">Maximum wait for response data from the upstream.</span></label>
            <label class="field">Write ms<input type="number" bind:value={draft.write_timeout_ms} class="inp" /><span class="help">Maximum time to write the request body to the upstream.</span></label>
            <label class="field">Idle secs<input type="number" bind:value={draft.idle_timeout_secs} class="inp" /><span class="help">How long an idle pooled upstream connection is kept before closing.</span></label>
          </div>
        {/if}
        <div class="section-title">Request limits</div>
        <div class="grid2">
          <label class="field">Max body MB
            <input type="number" bind:value={draft.max_body_size_mb} placeholder="unlimited" class="inp" />
            <span class="help">Reject request bodies larger than this. Empty means unlimited.</span>
          </label>
          <label class="field">Rate limit rps
            <input type="number" bind:value={draft.rate_limit_rps} placeholder="off" class="inp" />
            <span class="help">Reserved field. It is stored but not enforced by this build.</span>
          </label>
        </div>
      {:else if section === 'access'}
        <div class="section-title">Access control</div>
        <div class="grid2">
          <label class="field">Allowed IPs<textarea bind:value={draft.allowed_ips} rows="4" placeholder="one per line or comma separated" class="inp"></textarea><span class="help">If non-empty, only these exact client IP strings may use the route.</span></label>
          <label class="field">Blocked IPs<textarea bind:value={draft.blocked_ips} rows="4" placeholder="one per line or comma separated" class="inp"></textarea><span class="help">Client IPs denied access. Blocked wins over allowed.</span></label>
        </div>
      {:else}
        <div class="section-title">{mode === 'proxy' ? 'Headers, JSON objects' : 'Response headers, JSON object'}</div>
        <div class={mode === 'proxy' ? 'grid2' : ''}>
          {#if mode === 'proxy'}
            <label class="field">Request headers<textarea bind:value={draft.request_headers} rows="8" class="inp mono"></textarea><span class="help">JSON object merged into the upstream request. Values override client headers, for example <code>&#123;"X-Env":"prod"&#125;</code>.</span></label>
          {/if}
          <label class="field">Response headers<textarea bind:value={draft.response_headers} rows="8" class="inp mono"></textarea><span class="help">JSON object injected into the client response. Tag-style, Server, and X-Powered-By headers are stripped afterward.</span></label>
        </div>
      {/if}
    </div>

    <div class="modal-foot">
      <button class="btn ghost" onclick={onClose}>Cancel</button>
      <button class="btn primary" onclick={submit} disabled={saving}>
        {saving ? 'Saving...' : mode === 'static' ? 'Save Static Route' : 'Save Proxy Route'}
      </button>
    </div>
  </div>
</div>
