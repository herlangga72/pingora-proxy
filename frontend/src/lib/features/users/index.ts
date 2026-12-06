import UsersTab from './UsersTab.svelte';

export default {
  id: 'users',
  label: 'Users',
  title: 'Access Control',
  component: UsersTab,
  getCount: (ctx) => ctx.users.length,
  getProps: (ctx) => ({
    users: ctx.users,
    toast: ctx.toast
  })
};
