import SystemTab from './SystemTab.svelte';

export default {
  id: 'system',
  label: 'System',
  title: 'System Status',
  component: SystemTab,
  getProps: (ctx) => ({
    stats: ctx.stats,
    toast: ctx.toast
  })
};
