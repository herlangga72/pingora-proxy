<script>
  let { users = $bindable([]), toast = () => {} } = $props();
  let newEmail = $state('');

  async function addUser() {
    if (!newEmail.trim()) return;
    const email = newEmail.trim().toLowerCase();
    const res = await fetch('/api/users', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ email })
    });
    if (res.ok) {
      if (!users.includes(email)) users = [...users, email];
      toast(`Added ${email}`);
      newEmail = '';
    } else {
      toast(await res.text());
    }
  }

  async function delUser(email) {
    if (!confirm(`Remove access for ${email}?`)) return;
    const res = await fetch('/api/users', {
      method: 'DELETE',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ email })
    });
    if (res.ok) {
      users = users.filter((u) => u !== email);
      toast(`Removed ${email}`);
    } else {
      toast(await res.text());
    }
  }
</script>

<div class="card">
  <div class="form-grid">
    <input bind:value={newEmail} placeholder="Google Email (e.g. teammate@example.com)" class="inp" />
    <button onclick={addUser} class="btn primary">Add User</button>
  </div>
  <table>
    <thead><tr><th>Authorized Email</th><th class="right">Action</th></tr></thead>
    <tbody>
      {#each users as u}
        <tr>
          <td class="bold">{u}</td>
          <td class="right"><button onclick={() => delUser(u)} class="btn danger">Remove</button></td>
        </tr>
      {/each}
    </tbody>
  </table>
</div>
