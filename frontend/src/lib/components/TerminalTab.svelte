<script>
  import { onMount, onDestroy } from 'svelte';
  import { Terminal } from '@xterm/xterm';
  import { FitAddon } from '@xterm/addon-fit';
  import '@xterm/xterm/css/xterm.css';

  let { nodes = [], wgPeers = [], initialTarget = '' } = $props();
  let screenEl;
  let term;
  let fitAddon;
  let observer;
  let sessionId = $state(null);
  let status = $state('disconnected');
  let cursor = 0;
  let pollTimer;
  let pollGeneration = 0;
  let resizeTimer;
  let targetNode = $state(initialTarget || '');
  let sessionTarget = '';

  function endpointFor(target, path) {
    if (!target) return `/api/${path}`;
    const separator = path.includes('?') ? '&' : '?';
    const query = target.startsWith('peer:')
      ? `peer=${encodeURIComponent(target.slice(5))}`
      : `node=${encodeURIComponent(target)}`;
    return `/api/manage/${path}${separator}${query}`;
  }

  onMount(() => {
    term = new Terminal({
      cursorBlink: true,
      convertEol: false,
      scrollback: 5000,
      fontFamily: '"JetBrains Mono", "SFMono-Regular", Consolas, monospace',
      fontSize: 13,
      theme: {
        background: '#0f1220',
        foreground: '#e6e9f5',
        cursor: '#ffb800',
        cursorAccent: '#0f1220',
        selectionBackground: '#2f318b88',
        black: '#1a1d2e',
        red: '#ff6b81',
        green: '#1cbdb3',
        yellow: '#ffb800',
        blue: '#7aa2ff',
        magenta: '#c792ea',
        cyan: '#89ddff',
        white: '#e6e9f5'
      }
    });
    fitAddon = new FitAddon();
    term.loadAddon(fitAddon);
    term.open(screenEl);
    term.onData(sendInput);
    term.onResize(() => scheduleResize());
    observer = new ResizeObserver(() => {
      try {
        fitAddon.fit();
      } catch {
        // The terminal can be measured before its container has a size.
      }
    });
    observer.observe(screenEl);
    setTimeout(() => {
      try {
        fitAddon.fit();
      } catch {}
      connect();
    }, 30);
    return () => {
      observer?.disconnect();
      clearTimeout(resizeTimer);
      stopPoll();
      term?.dispose();
      if (sessionId) {
        fetch(endpointFor(sessionTarget, 'terminal/sessions'), {
          method: 'DELETE',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ id: sessionId })
        }).catch(() => {});
      }
    };
  });

  onDestroy(() => {
    stopPoll();
  });

  async function connect() {
    if (sessionId) await disconnect();
    status = 'connecting';
    term.writeln('\x1b[2mConnecting to server shell...\x1b[0m');
    const connectTarget = targetNode;
    const res = await fetch(endpointFor(connectTarget, 'terminal/sessions'), {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ cols: term.cols, rows: term.rows })
    });
    if (!res.ok) {
      status = 'error';
      term.writeln(`\r\n\x1b[31m${await res.text()}\x1b[0m`);
      return;
    }
    const data = await res.json();
    sessionId = data.id;
    sessionTarget = connectTarget;
    cursor = 0;
    status = 'connected';
    term.clear();
    term.focus();
    pollGeneration += 1;
    poll(pollGeneration);
  }

  async function disconnect() {
    stopPoll();
    const id = sessionId;
    const target = sessionTarget;
    sessionId = null;
    sessionTarget = '';
    status = 'disconnected';
    if (id) {
      await fetch(endpointFor(target, 'terminal/sessions'), {
        method: 'DELETE',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ id })
      }).catch(() => {});
    }
  }

  function stopPoll() {
    clearTimeout(pollTimer);
    pollGeneration += 1;
  }

  async function poll(generation) {
    if (!sessionId || generation !== pollGeneration) return;
    const id = sessionId;
    const res = await fetch(
      endpointFor(sessionTarget, `terminal/output?id=${encodeURIComponent(id)}&cursor=${cursor}`)
    );
    if (!sessionId || sessionId !== id || generation !== pollGeneration) return;
    if (!res.ok) {
      status = 'error';
      term.writeln(`\r\n\x1b[31m${await res.text()}\x1b[0m`);
      return;
    }
    const data = await res.json();
    cursor = data.cursor;
    if (data.data) {
      const raw = atob(data.data);
      const bytes = new Uint8Array(raw.length);
      for (let i = 0; i < raw.length; i += 1) bytes[i] = raw.charCodeAt(i);
      term.write(bytes);
    }
    if (!data.alive) {
      status = 'exited';
      return;
    }
    pollTimer = setTimeout(() => poll(generation), 90);
  }

  async function sendInput(data) {
    if (!sessionId) return;
    const res = await fetch(endpointFor(sessionTarget, 'terminal/input'), {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ id: sessionId, data: bytesToBase64(new TextEncoder().encode(data)) })
    }).catch(() => null);
    if (res && !res.ok) status = 'error';
  }

  function scheduleResize() {
    clearTimeout(resizeTimer);
    resizeTimer = setTimeout(() => {
      if (!sessionId || !term) return;
      try {
        fitAddon.fit();
      } catch {}
      fetch(endpointFor(sessionTarget, 'terminal/resize'), {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ id: sessionId, cols: term.cols, rows: term.rows })
      }).catch(() => {});
    }, 150);
  }

  function bytesToBase64(bytes) {
    let binary = '';
    for (let i = 0; i < bytes.length; i += 1) binary += String.fromCharCode(bytes[i]);
    return btoa(binary);
  }

  async function switchTarget() {
    await disconnect();
    term?.clear();
    await connect();
  }
</script>

<div class="card term-card">
  <div class="toolbar toolbar-row">
    <div>
      <div class="section-title" style="margin:0">Server shell</div>
      <div class="help">PTY-backed bash session. Control plane runs as root. Edge nodes and other WireGuard peers are reached over the tunnel on port 18080, so the peer must be running the Pingora node agent.</div>
    </div>
    <div class="check-row" style="margin:0">
      <select bind:value={targetNode} onchange={switchTarget} class="inp sm">
        <option value="">Control plane</option>
        {#each nodes as node}<option value={node.id}>{node.name}</option>{/each}
        {#each wgPeers as peer}<option value={`peer:${peer.wg_ip}`}>{peer.name || peer.wg_ip} ({peer.interface})</option>{/each}
      </select>
      <span class="term-status" class:connected={status === 'connected'} class:error={status === 'error' || status === 'exited'}>{status}</span>
      {#if sessionId}
        <button class="btn ghost" onclick={disconnect}>Disconnect</button>
        <button class="btn ghost" onclick={() => term?.clear()}>Clear</button>
      {:else}
        <button class="btn primary" onclick={connect}>Connect</button>
      {/if}
    </div>
  </div>
  <div class="term-screen" bind:this={screenEl}></div>
</div>
