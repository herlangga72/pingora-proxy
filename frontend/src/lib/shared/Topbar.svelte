<script>
  let { title = '', toastMsg = '' } = $props();
</script>

<header class="topbar">
  <h1>{title}</h1>
  {#if toastMsg}
    <div class="toast">{toastMsg}</div>
  {/if}
</header>
