# [S] Make moq-egress and moq-studio destination dial policies and targets fail closed

## Goal

Eliminate SSRF-by-default, degenerate redial/stall configs, empty-catalog
egress dials, and unredacted WHIP error paths by making `moq-egress` and
`moq-studio` default to `DialPolicy::public()`, validate `Dialer` and `Target`
invariants at construction time, and harden `Endpoint` validation and
redaction.

Non-goals: adding custom CIDR allowlists or per-destination dial policies,
changing RTMP/WHIP protocol framing upstream in `moq-dev/moq`, or refactoring
encoder sharing in `rs/moq-studio/src/engine/outputs.rs`.

## Plan

Verified current gaps on `main` (`9d1b2b8c`):

- **SSRF-by-default**: `rs/moq-egress/src/dialer.rs:15-42` sets
  `Config::default().policy = DialPolicy::any()` with only a prose doc warning
  that server hosts want `DialPolicy::public()`. Its primary caller,
  `rs/moq-studio/src/engine/outputs.rs:219`, calls
  `Dialer::new(Default::default())?`, inheriting `DialPolicy::any()`. Any
  authenticated API caller (producer UI, script, or AI co-producer) on a
  cloud-hosted `moq-studio` instance can POST a destination targeting
  `169.254.169.254`, `127.0.0.1`, or internal RFC1918 networks and make the
  mixer dial it.
- **Degenerate `Dialer` timing configs**: `Dialer::new`
  (`rs/moq-egress/src/dialer.rs:100-112`) accepts `stall == Duration::ZERO`
  (disconnecting every live destination on the first 1 s sample tick at
  `destination.rs:384`), `backoff.initial == Duration::ZERO` (tight 0 ms redial
  spin loop), and `backoff.max < backoff.initial` (prematurely resetting
  backoff and clamping below `initial`).
- **Empty-rendition `Target` dials**: `Target`
  (`rs/moq-egress/src/destination.rs:24-48`) has a public `renditions` field
  and an infallible `with_renditions(select::Broadcast)`. Passing an empty
  `select::Broadcast::default()` (neither video nor audio) makes
  `Driver::complete` (`destination.rs:341-345`) return `true` vacuously,
  stripping every track via `retain` and dialing the RTMP/WHIP endpoint with
  an empty catalog.
- **Incomplete `Endpoint` validation & WHIP redaction**: `Endpoint::whip`
  (`rs/moq-egress/src/endpoint.rs:55-63`) accepts URL fragments (`#...`, never
  sent over HTTP); `Endpoint::rtmp` (`endpoint.rs:26-50`) accepts
  whitespace-only stream keys and ASCII control characters (`\r`, `\n`, `\0`);
  `Endpoint::redact` (`endpoint.rs:67-76`) returns `message` unmodified for
  `Protocol::Whip`, relying solely on upstream `moq-webrtc` never echoing the
  URL/path/query/userinfo.

Decided 2026-12-28 (afk, /quest-afk):

- **Default dial policy (breaking):** ✅ change `moq_egress::Config::default()`
  to `DialPolicy::public()` and default `moq-studio` to `DialPolicy::public()`,
  adding an explicit `--allow-private-destinations` CLI flag (mirroring
  `--allow-insecure-http`) and `Launch::destination_policy: DialPolicy`
  (rejected: keeping `DialPolicy::any()` as the library default and overriding
  only in `moq-studio`; auto-allowing private destinations when `--listen` is
  loopback, which would still permit local SSRF and surprise users switching
  bind addresses).
- **Validated `Target` and `Dialer::new` (breaking):** ✅ make
  `Target.renditions` private (with `renditions(&self) -> &select::Broadcast`),
  make `Target::with_renditions(...) -> Result<Self>` fail with
  `Error::Config` when `!renditions.has_video() && !renditions.has_audio()`,
  and validate `stall > Duration::ZERO`, `backoff.initial > Duration::ZERO`,
  and `backoff.max >= backoff.initial` in `Dialer::new` (rejected: failing
  lazily after dialing or silently clamping zero durations).
- **Endpoint hardening (breaking):** ✅ reject URL fragments in
  `Endpoint::whip`, reject whitespace-only keys and ASCII control characters
  in `Endpoint::rtmp`, and redact WHIP full URL, non-root path, query, and
  password in `Endpoint::redact` as defense in depth (rejected: relying purely
  on upstream error formatting to keep WHIP credentials out of `State`).

Implementation steps:

1. **Harden `rs/moq-egress` (`dialer.rs`, `destination.rs`, `endpoint.rs`, `error.rs`)**:
   - Add `Error::Config(&'static str)` to `rs/moq-egress/src/error.rs`, and
     expose a typed `FailureKind` (e.g., `Policy`, `Rejected`, `Unsupported`)
     on `State::Failed` (or a `pub fn is_policy_refused(&self) -> bool`
     helper backed by `Failure::Policy`) so callers distinguish dial-policy
     refusals from remote ingest rejections without string matching.
   - Set `Config::default().policy = DialPolicy::public()`.
   - In `Dialer::new`, reject `config.stall.is_zero()`,
     `config.backoff.initial.is_zero()`, and
     `config.backoff.max < config.backoff.initial`.
   - Make `Target.renditions` private with `pub fn renditions(&self) -> &select::Broadcast`
     and change `Target::with_renditions` to return `Result<Self>`, returning
     `Err(Error::Config(...))` if `!renditions.has_video() && !renditions.has_audio()`.
   - In `Endpoint::whip`, reject `url.fragment().is_some()`. In
     `Endpoint::rtmp`, reject `key.trim().is_empty()` and
     `key.bytes().any(|b| b.is_ascii_control())`.
   - Extend `Endpoint::redact` for `Protocol::Whip { url }` to strip (longest /
     most-specific first) the full URL, password (if present), query (if
     non-empty), and non-root path (anything past `/`) before falling back to
     `message`.
   - Update loopback test/bench configs (`rs/moq-egress/tests/egress.rs`,
     `tests/stall.rs`, `benches/egress.rs`, `src/test.rs`) to set
     `config.policy = DialPolicy::any()` explicitly, and add unit/integration
     tests verifying default public-only policy, rejected invalid `Dialer`
     configs, rejected empty `Target` renditions, rejected WHIP fragments and
     RTMP control-char keys, and WHIP error redaction.
2. **Thread dial policy through `rs/moq-studio` (`main.rs`, `engine.rs`, `engine/outputs.rs`)**:
   - Add `--allow-private-destinations` to `moq-studio`'s CLI flags in
     `rs/moq-studio/src/main.rs`.
   - Add `pub destination_policy: kuic_sock::DialPolicy` to `engine::Launch`
     (defaulting to `DialPolicy::public()` in `Launch::new`), pass it into
     `outputs::Outputs::new` / `Live::new`, and configure
     `let mut config = moq_egress::Config::default(); config.policy = policy;`
     (keeping `moq_egress::Config` `#[non_exhaustive]`).
   - Update `Live::status` (`rs/moq-studio/src/engine/outputs.rs:342`) so a
     dial-policy refusal reports a clear fixed message naming
     `--allow-private-destinations` instead of
     `"destination did not accept the stream"`.
   - Update loopback egress tests in `rs/moq-studio/src/api/test/outputs.rs` to
     set `launch.destination_policy = DialPolicy::any()`, and add a test
     confirming that loopback RTMP and WHIP destinations fail closed under the
     default `Launch::new` policy without dialing the listener and surface the
     policy-refusal message.
3. **Update documentation**:
   - Document `--allow-private-destinations` and the default public-only
     egress policy in `README.md`, `doc/egress-and-recording.md`,
     `doc/deployment.md`, `rs/moq-egress/README.md`, and
     `rs/moq-egress/src/lib.rs`.

Validation: `just ci` and `just render-sw` pass.

## Related

- [anti-misuse](/quest/m0/anti-misuse/README.md) - sibling fail-closed API and boundary quests
- [delete-desktop-deadwood](/quest/m0/delete-desktop-deadwood.md) - migrates `main.rs` CLI parsing to `usage_rs`
