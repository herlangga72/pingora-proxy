import TerminalTab from './TerminalTab.svelte';

export default {
  id: 'terminal',
  label: 'Terminal',
  title: 'Server Terminal',
  component: TerminalTab,
  getProps: (ctx) => ({
    nodes: ctx.nodes,
    wgPeers: ctx.unregisteredPeers,
    initialTarget: ctx.terminalTarget
  })
};
