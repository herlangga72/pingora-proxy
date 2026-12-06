import NodesTab from './NodesTab.svelte';

export default {
  id: 'nodes',
  label: 'Edge Nodes',
  title: 'Edge Nodes',
  component: NodesTab,
  getCount: (ctx) => ctx.nodes.length,
  getProps: (ctx) => ({
    nodes: ctx.nodes,
    toast: ctx.toast,
    onOpenTool: ctx.openNodeTool
  })
};
