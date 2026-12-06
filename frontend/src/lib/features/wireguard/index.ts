import WireGuardTab from './WireGuardTab.svelte';

export default {
  id: 'wireguard',
  label: 'WireGuard',
  title: 'WireGuard Mesh',
  component: WireGuardTab,
  getProps: (ctx) => ({
    toast: ctx.toast
  })
};
