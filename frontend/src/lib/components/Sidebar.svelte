<script>
  let { activeTab, routesCount = 0, certsCount = 0, nodesCount = 0, usersCount = 0, heapMb = 0, onSelect } = $props();

  const tabs = [
    { id: 'routes', label: 'Routes' },
    { id: 'certs', label: 'TLS Certs' },
    { id: 'nodes', label: 'Edge Nodes' },
    { id: 'wireguard', label: 'WireGuard' },
    { id: 'docker', label: 'Docker' },
    { id: 'terminal', label: 'Terminal' },
    { id: 'users', label: 'Users' },
    { id: 'system', label: 'System' }
  ];

  function countFor(id) {
    if (id === 'routes') return routesCount;
    if (id === 'certs') return certsCount;
    if (id === 'nodes') return nodesCount;
    if (id === 'users') return usersCount;
    return null;
  }
</script>

<aside class="sidebar">
  <div class="brand">
    <div class="dot"></div>
    <div>
      <div class="brand-title">PingoraOS</div>
      <div class="brand-sub">Edge Gateway</div>
    </div>
  </div>

  <nav class="nav">
    {#each tabs as tab}
      <button class:active={activeTab === tab.id} onclick={() => onSelect?.(tab.id)}>
        <span>{tab.label}</span>
        {#if countFor(tab.id) !== null}
          <span class="pill">{countFor(tab.id)}</span>
        {/if}
      </button>
    {/each}
  </nav>

  <div class="sidebar-foot">
    <div class="mem-mini">Heap: {heapMb} MiB</div>
    <a href="/auth/logout" class="logout">Sign Out</a>
  </div>
</aside>
