import S3CacheTab from './S3CacheTab.svelte';

export default {
  id: 's3cache',
  label: 'S3 Cache',
  title: 'S3 L2 Cache',
  component: S3CacheTab,
  getProps: (ctx) => ({ toast: ctx.toast })
};
