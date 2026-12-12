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
wg0 rx  (client uploads)  -> ifb-wgup : cake, 28 Mbit, dual-srchost
                                        fair share per tunnel IP, ack-filter
wg0 tx  (client downloads)-> HTB 1:    one class per peer
                                        rate = 300/npeers, ceil 100 Mbit
                                        fq_codel leaf per class
wg0 tx  priority lane     -> HTB 1:99 : 30 Mbit guaranteed, drained first
                                        matched on DSCP CS4
eth0 tx  (box's own traffic)-> HTB 1:1 : 28 Mbit, matched on fwmark 0x1
                                        (panel, proxy, ssh, dns)
eth0 tx  (forwarded)      -> HTB 1:2  : 900 Mbit ceiling
```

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

* 300 unmarked packets to peer 10.144.240.3 -> landed in that peer's class only.
* 100 CS4-marked packets -> landed in the priority lane 1:99.
* Burst to one peer paced to ~75 Mbit (class rate) instead of line rate.
* Box upload capped at 26.4 Mbit measured; box download unaffected (90 Mbit,
  matching the unshaped baseline).
* Deleting the wg0 qdisc by hand -> `wan-qos ensure` restored 5 classes.
* `systemd-analyze verify` clean; `wan-qos.service` and `wan-qos-ensure.timer` both active, timer firing every 2 min.

## Not verified / limits

* No real second client was available to drive concurrent-load tests; per-peer
  fairness was verified by classification counters, not by two live clients.
* Downlink capacity was measured multi-stream at ~360 Mbit and fluctuates; rerun
  the measurement and adjust `DOWN_MBIT` if you see unused headroom.
* A client's own last mile still buffers. Per-client caps (100 Mbit) stop us from
  flooding it, but the final queue is their router's problem.
