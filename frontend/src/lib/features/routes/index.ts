import RoutesTab from './RoutesTab.svelte';

export default {
  id: 'routes',
  label: 'Routes',
  title: 'Routing & Upstreams',
  component: RoutesTab,
  getCount: (ctx) => Object.keys(ctx.routes).length,
  getProps: (ctx) => ({
    routes: ctx.routes,
    upstreams: ctx.upstreams,
    toast: ctx.toast
  })
};
