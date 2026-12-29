# `moq-egress`

Fans one MoQ broadcast out to multiple RTMP, RTMPS, and WHIP destinations.

`Egress` reads the source broadcast once through a `moq_net::origin::Consumer`
and remuxes the selected renditions to each `Destination` independently. It
never decodes, encodes, or links system codec libraries—a destination needing a
different codec or bitrate selects a matching rendition from the broadcast.
Slow or disconnected destinations skip stale media and redial with backoff
without stalling other outputs.

## Key types

- `Dialer` & `Config` — shared connection/TLS configuration and `kuic_sock::DialPolicy`
- `Endpoint` — validated `rtmp://`, `rtmps://`, or WHIP `http(s)://` target
- `Target` — an `Endpoint` plus optional rendition selection
- `Egress` & `Destination` — fan-out handle and per-destination state stream (`State`, `Stats`)

`Config::default` uses `DialPolicy::public`, so a host that accepts destination
settings cannot reach loopback, link-local, or private addresses by default.
Set `Config::policy` explicitly to `DialPolicy::any` only for trusted internal
destinations.

## Testing

```sh
cargo nextest run --locked -p moq-egress
```

See [Egress and recording](../../doc/egress-and-recording.md) for how
`moq-studio` drives `moq-egress`.
