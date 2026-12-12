<script>
  import { onMount } from 'svelte';
  import '../app.css';
  import Sidebar from '$lib/shared/Sidebar.svelte';
  import Topbar from '$lib/shared/Topbar.svelte';
  import { features, getFeature } from '$lib/features/index';

  let activeTab = $state(features[0]?.id ?? 'routes');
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

  let activeFeature = $derived(getFeature(activeTab));
  let ActiveComponent = $derived(activeFeature?.component);
  let title = $derived(activeFeature?.title || 'PingoraOS');
  let upstreams = $derived(stats.upstreams || {});
  let unregisteredPeers = $derived(
    wgPeers.filter((peer) => !nodes.some((node) => node.wg_ip === peer.wg_ip))
  );

  let ctx = $derived({
    routes,
    certs,
    users,
    nodes,
    wgPeers,
    unregisteredPeers,
    dockerTarget,
    terminalTarget,
    stats,
    upstreams,
    toast,
    openNodeTool
  });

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
    go(tool);
  }

  function tabFromHash() {
    const id = decodeURIComponent(location.hash.replace(/^#\/?/, ''));
    return features.some((feature) => feature.id === id) ? id : null;
  }

  function go(tab) {
    activeTab = tab;
    const hash = `#${tab}`;
    if (location.hash !== hash) history.pushState(null, '', hash);
  }

  function selectTab(tab) {
    if (tab === 'docker') dockerTarget = '';
    if (tab === 'terminal') terminalTarget = '';
    go(tab);
  }

  onMount(() => {
    const initial = tabFromHash();
    if (initial) activeTab = initial;
    const sync = () => {
      const tab = tabFromHash();
      if (tab && tab !== activeTab) activeTab = tab;
    };
    window.addEventListener('popstate', sync);
    window.addEventListener('hashchange', sync);
    return () => {
      window.removeEventListener('popstate', sync);
      window.removeEventListener('hashchange', sync);
    };
  });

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
    {features}
    {ctx}
    heapMb={stats.heapMb}
    onSelect={selectTab}
  />

  <div class="content">
    <Topbar {title} {toastMsg} />

    <main class="main">
      {#if ActiveComponent}
        <ActiveComponent {...activeFeature.getProps(ctx)} />
      {/if}
    </main>
  </div>
</div>
