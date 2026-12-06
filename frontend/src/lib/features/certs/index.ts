import CertsTab from './CertsTab.svelte';

export default {
  id: 'certs',
  label: 'TLS Certs',
  title: 'TLS Certificates',
  component: CertsTab,
  getCount: (ctx) => ctx.certs.length,
  getProps: (ctx) => ({
    certs: ctx.certs,
    toast: ctx.toast
  })
};
