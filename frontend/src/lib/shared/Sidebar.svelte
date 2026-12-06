<script>
  let { activeTab, features = [], ctx = {}, heapMb = 0, onSelect } = $props();
</script>

<aside class="sidebar">
  <div class="brand">
    <div class="dot"></div>
    <div>
      <div class="brand-title">PingoraOS</div>
      <div class="brand-sub">Edge Gateway</div>
    </div>
  </div>

  <nav class="nav">
    {#each features as feature}
      {@const count = feature.getCount ? feature.getCount(ctx) : null}
      <button class:active={activeTab === feature.id} onclick={() => onSelect?.(feature.id)}>
        <span>{feature.label}</span>
        {#if count !== null && count !== undefined}
          <span class="pill">{count}</span>
        {/if}
      </button>
    {/each}
  </nav>

  <div class="sidebar-foot">
    <div class="mem-mini">Heap: {heapMb} MiB</div>
    <a href="/auth/logout" class="logout">Sign Out</a>
  </div>
</aside>
