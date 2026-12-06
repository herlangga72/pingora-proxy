# Frontend and Workers

Part 5 of the [architecture guide](README.md).
Previous: [Admin and Nodes](04-admin-nodes.md).
Next: [Operations](06-operations.md).

This part covers the Svelte control panel and the background worker threads.

## 12. Frontend architecture

### 12.1 Build model

The frontend is SvelteKit with `@sveltejs/adapter-static`:

- `pages: build`, `assets: build`;
- `fallback: index.html`;
- no server-side runtime;
- Tailwind compiles through PostCSS.

The output is a static SPA bundle. `rust-embed` includes it in the release
binary. There is no separate frontend server in production.

### 12.2 Component map

```text
frontend/src/routes/+page.svelte
├── lib/shared/Sidebar.svelte
├── lib/shared/Topbar.svelte
└── active tab
    ├── RoutesTab.svelte
    │   └── RouteEditor.svelte
    ├── CertsTab.svelte
    ├── NodesTab.svelte
    │   └── NodeEditor.svelte
    ├── WireGuardTab.svelte
    ├── DockerTab.svelte
    ├── TerminalTab.svelte
    ├── UsersTab.svelte
    └── SystemTab.svelte
```

`+page.svelte` owns:

- the active tab;
- initial data fetch for route/cert/user/node counts and system stats;
- the toast queue;
- bindings to child data arrays.

Each tab owns its own form state and API calls. Child reassignment of a
`$bindable()` array updates the parent count in the sidebar.

### 12.3 Routes tab and editor

`RoutesTab.svelte`:

- filters routes by host, upstream address, or static directory;
- shows the route description under the host so old services stay identifiable;
- opens the editor for a new or existing route;
- validates and serializes the route;
- calls `/api/routes` and refreshes the list;
- supports re-probe and delete.

`RouteEditor.svelte` has two levels of tabs:

1. **Serving mode**
   - Proxy upstream
   - Static file server
2. **Settings section**
   - Serving
   - Compression
   - Limits
   - Access
   - Headers

Switching mode does not discard the other mode's values. The save step filters
the draft through `src/lib/features/routes/routes.ts`, so a static save clears proxy-only fields
and a proxy save clears `static_root`.

`src/lib/features/routes/routes.ts` owns:

- `blankRouteDraft()`;
- `description` (human purpose stored with the route);
- `draftFromRoute()`;
- `validateDraft()`;
- `buildUpstream()`;
- `routeMode()`;
- list and JSON-map parsing.

This keeps serialization and validation out of the Svelte markup and makes it
testable with plain Node.

### 12.4 Certificates tab

`CertsTab.svelte` owns:

- ACME domain and email fields;
- wildcard DNS provider and token fields;
- manual certificate pattern/path fields;
- calls to `/api/certs/issue`, `/api/certs`, and delete.

Wildcard detection is a simple `domain.includes('*')`. DNS tokens are sent to
the admin API and used to create a temporary certbot credentials file with mode
`0600`.

### 12.5 Nodes tab

`NodesTab.svelte` owns:

- node creation fields;
- one-time enrollment one-liner, URL, expiry, and copy buttons;
- optional agent install command;
- online status, route count, and last-seen rendering;
- WireGuard interface/name/handshake state;
- quick **Terminal** and **Docker** actions for each node;
- enable/disable and delete calls.

`NodeEditor.svelte` owns:

- live health summary and quick terminal/Docker/site actions;
- identity and endpoint fields;
- token rotation;
- a structured node-local service table with add/edit/delete using the same
  route editor as the public routes;
- the node-local route JSON editor behind an advanced disclosure;
- save/reset actions.

### 12.6 WireGuard, Docker, and Terminal tabs

`WireGuardTab.svelte` lists every interface and peer. Peer names come from the
`/etc/wireguard/wgc-<interface>/*.toml` filenames, with the public key shown
underneath as secondary information. Adding a peer returns the private and
preshared key once; removing a peer saves the interface with `wg-quick save`.

`DockerTab.svelte` lists containers and supports start/stop/restart/logs.
`TerminalTab.svelte` runs an xterm.js PTY. Both have a target picker:

- **Control plane** calls `/api/docker` and `/api/terminal/*` locally.
- **Node with SSH user** calls `/api/manage/*?node=<id>` and the control plane
  runs Docker/PTY commands over SSH.
- **Node without SSH user** calls `/api/manage/*?node=<id>` and uses the node
  agent.
- **WireGuard peer** calls `/api/manage/*?peer=<wg_ip>` and assumes the peer runs
  the node agent on port 18080.

The node editor stores the SSH user and port used for this transport and has a
**Test SSH + Docker** button that calls the node's Docker list endpoint.

The terminal binds an open session to the target that created it, so changing
the dropdown mid-session cannot send input or close the wrong PTY.

### 12.7 System tab

`SystemTab.svelte` refreshes `/api/status` on mount and provides connection log
search. The parent shell also fetches status once for the sidebar heap value.

### 12.8 Styling

`app.css` uses Tailwind `@apply` component classes. Design tokens are in
`tailwind.config.js`:

| Token | Value |
|---|---|
| `sd-primary` | `#2F318B` |
| `sd-primaryDark` | `#24266B` |
| `sd-secondary` | `#FFB800` |
| `sd-tertiary` | `#1CBDB3` |
| `sd-background` | `#F6F8F9` |
| `sd-line` | `#E4E9F0` |
| `sd-text` | `#2C2C2E` |
| `sd-muted` | `#6E7C87` |
| `sd-chip` | `#EBEBFF` |
| `sd-soft` | `#F1F8FF` |

Fonts are Open Sans for body text and Plus Jakarta Sans for headings and
branding.

---

## 13. Background workers

### 13.1 ClickHouse TCP relay

`spawn_clickhouse_stream_proxy()` starts a current-thread Tokio runtime on its
own OS thread.

- listen: `CLICKHOUSE_LISTEN`, default `0.0.0.0:9000`;
- backend: `CLICKHOUSE_BACKEND`, default `10.8.0.2:30001`;
- disabled with `DISABLE_CLICKHOUSE=1`.

Each accepted connection is proxied bidirectionally through
`tokio::io::copy_bidirectional`.

This is a raw TCP relay, not HTTP. The default bind is all interfaces, so it
should be disabled or firewalled unless that exposure is intentional.

### 13.2 Certificate renewal watcher

Every 12 hours:

1. Run `openssl x509 -checkend 2592000 -noout -in $TLS_CERT`.
2. If fewer than 30 days remain, run `certbot renew --quiet --non-interactive`.
3. On success, call `std::process::exit(0)`.

The exit relies on systemd `Restart=always` to start the proxy again, which
reloads the certificate from `TLS_CERT` and `TLS_KEY`.

If `TLS_ENABLED=0` or `DISABLE_CERT_RENEWAL=1`, the watcher is not started.

---
