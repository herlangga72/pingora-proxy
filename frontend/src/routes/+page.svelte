<script>
  import { onMount } from 'svelte';
  import '../app.css';
  import Sidebar from '$lib/components/Sidebar.svelte';
  import Topbar from '$lib/components/Topbar.svelte';
  import RoutesTab from '$lib/components/RoutesTab.svelte';
  import CertsTab from '$lib/components/CertsTab.svelte';
  import NodesTab from '$lib/components/NodesTab.svelte';
  import WireGuardTab from '$lib/components/WireGuardTab.svelte';
  import DockerTab from '$lib/components/DockerTab.svelte';
  import TerminalTab from '$lib/components/TerminalTab.svelte';
  import UsersTab from '$lib/components/UsersTab.svelte';
  import SystemTab from '$lib/components/SystemTab.svelte';

  const titles = {
    routes: 'Routing & Upstreams',
    certs: 'TLS Certificates',
    nodes: 'Edge Nodes',
    wireguard: 'WireGuard Mesh',
    docker: 'Docker Containers',
    terminal: 'Server Terminal',
    users: 'Access Control',
    system: 'System Status'
  };

  let activeTab = $state('routes');
  let routes = $state({});
  let certs = $state([]);
  let users = $state([]);
  let nodes = $state([]);
  let wgPeers = $state([]);
  let dockerTarget = $state('');
  let terminalTarget = $state('');
  let stats = $state({
    rssMb: 0,
    heapMb: 0,
    activeConns: 0,
    totalReqs: 0,
    uptimeSecs: 0,
    upstreams: {}
  });
  let toastMsg = $state('');

  let title = $derived(titles[activeTab] || 'PingoraOS');
  let upstreams = $derived(stats.upstreams || {});
  let unregisteredPeers = $derived(
    wgPeers.filter((peer) => !nodes.some((node) => node.wg_ip === peer.wg_ip))
  );

  function toast(msg) {
    toastMsg = msg;
    setTimeout(() => (toastMsg = ''), 2500);
  }

  async function loadPeers() {
    const res = await fetch('/api/wireguard');
    if (!res.ok) return;
    const data = await res.json();
    wgPeers = (data.interfaces || []).flatMap((iface) =>
      (iface.peers || []).map((peer) => ({
        ...peer,
        interface: iface.name
      }))
    );
  }

  function openNodeTool(tool, target) {
    if (tool === 'docker') dockerTarget = target;
    if (tool === 'terminal') terminalTarget = target;
    activeTab = tool;
  }

  function selectTab(tab) {
    if (tab === 'docker') dockerTarget = '';
    if (tab === 'terminal') terminalTarget = '';
    activeTab = tab;
  }

  onMount(async () => {
    loadPeers();
    const [rRes, cRes, sRes, uRes, nRes] = await Promise.all([
      fetch('/api/routes'),
      fetch('/api/certs'),
      fetch('/api/status'),
      fetch('/api/users'),
      fetch('/api/nodes')
    ]);
    if (rRes.ok) routes = await rRes.json();
    if (cRes.ok) certs = await cRes.json();
    if (uRes.ok) users = await uRes.json();
    if (nRes.ok) nodes = await nRes.json();
    if (sRes.ok) {
      const s = await sRes.json();
      stats = {
        rssMb: s.rss_mb ?? 0,
        heapMb: s.heap_mb ?? 0,
        activeConns: s.active_conns ?? 0,
        totalReqs: s.total_reqs ?? 0,
        uptimeSecs: s.uptime_secs ?? 0,
        upstreams: s.upstreams ?? {}
      };
    }
  });
</script>

<div class="shell">
  <Sidebar
    {activeTab}
    routesCount={Object.keys(routes).length}
    certsCount={certs.length}
    nodesCount={nodes.length}
    usersCount={users.length}
    heapMb={stats.heapMb}
    onSelect={selectTab}
  />

  <div class="content">
    <Topbar {title} {toastMsg} />

    <main class="main">
      {#if activeTab === 'routes'}
        <RoutesTab bind:routes {upstreams} {toast} />
      {:else if activeTab === 'certs'}
        <CertsTab bind:certs {toast} />
      {:else if activeTab === 'nodes'}
        <NodesTab bind:nodes {toast} onOpenTool={openNodeTool} />
      {:else if activeTab === 'wireguard'}
        <WireGuardTab {toast} />
      {:else if activeTab === 'docker'}
        <DockerTab {toast} {nodes} wgPeers={unregisteredPeers} initialTarget={dockerTarget} />
      {:else if activeTab === 'terminal'}
        <TerminalTab {nodes} wgPeers={unregisteredPeers} initialTarget={terminalTarget} />
      {:else if activeTab === 'users'}
        <UsersTab bind:users {toast} />
      {:else}
        <SystemTab bind:stats {toast} />
      {/if}
    </main>
  </div>
</div>
