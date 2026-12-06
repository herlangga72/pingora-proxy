import DockerTab from './DockerTab.svelte';

export default {
  id: 'docker',
  label: 'Docker',
  title: 'Docker Containers',
  component: DockerTab,
  getProps: (ctx) => ({
    toast: ctx.toast,
    nodes: ctx.nodes,
    wgPeers: ctx.unregisteredPeers,
    initialTarget: ctx.dockerTarget
  })
};
