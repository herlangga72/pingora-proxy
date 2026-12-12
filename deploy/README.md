# wan-qos - gateway traffic control

Per-client traffic control for the WireGuard gateway (`digital-ocean-bastion`).
Applied 2026-12-12. Keeps the gateway usable when a peer hammers it: every client
gets its own cap and fair share, and interactive traffic keeps its own lane.

## Why

Measured on the box (eth0, DigitalOcean):

| direction | capacity | before |
|---|---|---|
| download | ~360 Mbit (multi-stream) | no shaping, `fq` root qdisc |
| upload | ~31-41 Mbit | no shaping |

Topology: peers on `wg0` (10.144.240.0/20) are forwarded and masqueraded out
`eth0`. A single peer pulling or pushing hard could fill the uplink queue, so
everyone else's tunnel latency spiked and SSH to the box stalled.

## Policy

```
wg0 rx  (client uploads)   -> ifb-wgup : cake, 28 Mbit, dual-srchost
                                         fair share per tunnel IP, ack-filter
wg0 tx  (client downloads) -> HTB 1:1 root class 300 Mbit
  1:10 bulk/unclassified              fq_codel, prio 3
  1:99 interactive lane    30 Mbit    fq_codel, prio 0, DSCP CS4
  1:N  per peer   rate=300/peers, ceil 100 Mbit, fq_codel, prio 2
eth0 tx  (box's own traffic) -> HTB 1:1 : 28 Mbit, matched on fwmark 0x1
eth0 tx  (forwarded)         -> HTB 1:2 : 900 Mbit ceiling
```

The per-peer classes must be children of the root class `1:1`, not siblings of
it. As siblings they were pinned to their `rate` (measured 54 Mbit against a
100 Mbit ceil); as children they borrow correctly (101.6 and 254 Mbit measured
against 100 and 250 Mbit ceils).

Interactive packets are marked CS4 by nftables (`table inet wanqos`): DNS, SSH,
ICMP, and any packet under 300 bytes. They land in the priority lane on the way
to clients and in the voice/video tin of cake on the way out.

The guard loop re-syncs peer classes every 60 s, so peers added or removed by the
panel are picked up automatically without touching the config.

## Install

```
scp wan-qos root@gateway:/usr/local/sbin/wan-qos     # or copy to ~/deploy then install
install -m 0755 wan-qos /usr/local/sbin/wan-qos
install -m 0644 wan-qos.service wan-qos-ensure.service wan-qos-ensure.timer /etc/systemd/system/
systemctl daemon-reload
systemctl enable --now wan-qos.service wan-qos-ensure.timer
```

Reboot is handled by `wan-qos.service`. `wan-qos-ensure.timer` runs
`wan-qos ensure` every 2 minutes, so if `wg0` is recreated by the panel the
shaping comes back on its own. Both are enabled and active:

```
systemctl status wan-qos.service wan-qos-ensure.timer
systemctl list-timers wan-qos-ensure.timer
```

All runs take a `flock` on `/run/wan-qos.lock`, so a manual `wan-qos apply`
cannot interleave with a timer run.

## Operate

```
wan-qos status      # qdiscs, classes, counters
wan-qos apply       # (re)apply, picks up the current peer list
wan-qos ensure      # apply only if state is missing or the peer set changed
wan-qos off         # remove everything, restore eth0 root qdisc to fq
```

Tunables via environment (put them in `wan-qos.service` if you change them):

| var | default | meaning |
|---|---|---|
| `UP_MBIT` | 28 | pacing for client uploads + box-originated traffic |
| `DOWN_MBIT` | 300 | aggregate cap for client downloads |
| `CLIENT_CEIL` | 100 | per-client burst ceiling |
| `INTERACTIVE_MBIT` | 30 | guaranteed priority-lane rate |

## Verified

Test harness: a throwaway peer (10.144.240.250) in a network namespace, so the
traffic really traverses `wg0`. Download source was the box itself
(`http://10.144.240.1:8081`), which removes external-server noise.

| check | result |
|---|---|
| per-client download, `ceil=100` | 101.6 Mbit/s |
| per-client download, `ceil=250` | 254.0 Mbit/s |
| same path, shaper off | 1078 Mbit/s |
| client upload, `UP_MBIT=28` | 29.8 Mbit/s |
| packets to 10.144.240.3, unmarked | 300/300 into that peer's class |
| packets to 10.144.240.3, CS4 | 100/100 into priority lane 1:99 |
| box upload cap | 26.4 Mbit/s; box download unthrottled |
| `wan-qos ensure` after deleting wg0 qdisc | restored all classes |
| `systemd-analyze verify` | clean, both units active, timer firing |

Latency of the tunnel client while the link is being hammered (ping to 1.1.1.1,
`-i 0.2`):

| scenario | ping avg | ping max |
|---|---|---|
| idle | 1.40 ms | 2.48 ms |
| bulk upload, shaped | 1.59 ms | 5.14 ms |
| bulk upload, unshaped | 6.18 ms | 10.82 ms |
| bulk download 95 Mbit, shaped | 1.24 ms | 3.45 ms |
| bulk download 249 Mbit, unshaped | 1.41 ms | 4.17 ms |

Upload is where shaping pays: 6.18 ms average and 10.8 ms worst case becomes
1.59 / 5.1 ms for the same load, because the upstream is the scarce resource and
queueing there was previously unbounded.

Cost: a single client is capped at `CLIENT_CEIL` (100 Mbit) instead of taking
~250-360 Mbit. Raise it if your clients have faster lines than that.

## Not verified / limits

* Only one test client was used, so per-peer fairness was verified by
  classification counters plus the per-client ceiling, not by two live clients
  fighting for the same link.
* The latency numbers come from a test client on the same host, so the outer
  UDP leg never crossed the transit network. Real client bufferbloat includes
  their own last mile, which this box cannot shape.
* Downlink capacity fluctuates (measured 185-360 Mbit on different runs). Rerun
  `speedtest-cli` and adjust `DOWN_MBIT` / `CLIENT_CEIL` if you see unused
  headroom.
* A client's own last mile still buffers. Per-client caps stop us flooding it,
  but the final queue is their router's problem.
