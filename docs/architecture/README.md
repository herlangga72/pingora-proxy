# Architecture Guide

This guide explains how PingoraOS is put together and how the code behaves at
runtime. It is split into short parts so each file can be read in one pass.

Read in order:

| Part | File | Covers |
|---|---|---|
| 1 | [Overview and Startup](01-overview.md) | Repository map, runtime topology, process startup. |
| 2 | [Runtime and Requests](02-runtime.md) | Configuration, data model, full request lifecycle. |
| 3 | [Routing and Responses](03-routing.md) | Load balancing, static files, compression. |
| 4 | [Admin and Nodes](04-admin-nodes.md) | OAuth, admin APIs, node registry, observability. |
| 5 | [Frontend and Workers](05-frontend-workers.md) | Svelte structure, component state, background tasks. |
| 6 | [Operations](06-operations.md) | Deployment, testing, extension recipes, limitations. |

For multi-node deployment, one-time enrollment, and WireGuard specifics, see
[Multi-Node Deployment](../node-deployment.md).

## Conventions

- `src/*.rs` paths refer to the Rust service.
- `frontend/src/*` paths refer to the Svelte control panel.
- "control plane" means the public TLS edge and admin server.
- "node" means a headless edge listener behind the control plane.
- All request-path routes are keyed by normalized `Host` without the port.
