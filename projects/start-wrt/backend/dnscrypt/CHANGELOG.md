# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/)
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

Pre-1.0, a minor bump (`0.x`) is where breaking changes land; patch releases stay
compatible.

## [Unreleased]

### Added

- Added `Client::exchange`, which sends a complete DNS query unchanged and
  returns the resolver's response, so a DNS forwarder can pass through the
  client's flags and EDNS0 options, such as the DO bit.
- Added the `Sockets` trait and `ClientBuilder::sockets`, which open every
  socket that the client uses, for example to bind them to a network interface.
- Added `ClientBuilder::clock_trusted`. While it reports the clock untrusted,
  certificates are accepted outside their validity window and sessions do not
  expire, so a device that sets its clock from the network can resolve its time
  servers first. Signatures are always checked.

### Changed

- This copy is vendored into StartWRT from the crates.io release of 0.3.0 and
  is not published. Clippy's `cargo` lint group is off, because it judges every
  manifest in the workspace.

### Removed

- Removed the upstream GitHub Actions workflow.
- Removed everything that StartWRT does not call: `Client::lookup`,
  `Client::query`, the response cache, `localhost` and special-use name
  handling, `ClientBuilder::host`, `Error::LocalName`, `Error::NoRecord`, the
  `reqwest` feature and the integration tests, which asked public resolvers.

## 0.3.0 - 2026-09-26

### Added

- Added this changelog, reconstructed from the full Git history.
- Added `Client`, which owns its sessions, response cache and `Timeouts`, and is
  shared cheaply by cloning. With the `reqwest` feature it implements
  `reqwest::dns::Resolve` directly.
- Added configurable `Timeouts` for UDP attempts and whole TCP exchanges.
- Added `Error::ServerFailure`, returned when a resolver answers with a
  failure RCODE such as SERVFAIL or REFUSED.
- Added `Client::builder()` / `ClientBuilder` for resolvers, relays,
  timeouts, certificate refresh and local host entries.
- Added Anonymized DNSCrypt: `Relay` and `ClientBuilder::relays` route all
  traffic, certificate fetches included, through relays on a different IP
  than each resolver, never directly.
- Added DNS stamp parsing: `Resolver::from_stamp` and `Relay::from_stamp`.
- Added `Client::query` for any `RecordType`, returning a `Response` with
  its `Record`s, RCODE and the resolver's DNSSEC verdict (AD bit). Queries
  now carry EDNS0 and set the AD bit (RFC 6840 §5.7).
- Added periodic certificate refresh (default 4 hours) via
  `ClientBuilder::cert_refresh`; a failed refresh keeps using still-valid
  sessions.
- Added local name handling: `localhost` resolves to loopback;
  `.local`, `.onion`, `.home.arpa`, `.internal` and `.invalid` are refused
  with `Error::LocalName` instead of leaking to a resolver, as are dotless
  names in `Client::lookup`; and `ClientBuilder::host` adds static entries.
- Added `Error::InvalidStamp` and `Error::LocalName`.

### Changed

- **Breaking:** replaced `resolve`, `establish_dnscrypt_session`,
  `resolve_domain_via_dnscrypt_session`, `DnscryptClientState` and
  `DnscryptResolver` with `Client::lookup`. Sessions are now reused across
  lookups instead of being re-established on every `resolve` call.
- **Breaking:** renamed `HardcodedResolver` to `Resolver` (field `ip` is now
  `addr`, `provider_name` is a `Cow<'static, str>`) and `HARDCODED_RESOLVERS`
  to `DEFAULT_RESOLVERS`. Resolver lists no longer need a `'static` lifetime.
- **Breaking:** the `cert`, `crypto`, `net`, `packet` and `resolver` modules
  are no longer public.
- **Breaking:** `Error` is now `#[non_exhaustive]` and typed: added
  `InvalidDomain`, `InvalidCertificate` and `AllResolversFailed`, removed
  `CertificateError`, `Network` wraps `std::io::Error` (exposed via
  `source()`), and the string-sniffing `From<String>` impl is gone.
- Certificates are fetched from all resolvers concurrently.
- Sessions are refreshed when any certificate expires, or once every session
  has failed; concurrent lookups share a single refresh. A failed session is
  skipped until then instead of forcing every session to be re-established.
- Default timeouts are 1 second per UDP attempt and 5 seconds per TCP
  exchange, so an unresponsive resolver is given up on after about 7 seconds
  instead of 16.
- The response cache is per `Client`, keyed by name and record type, and
  honours the lowest answer TTL (capped at 30 seconds) instead of a
  process-wide fixed 30-second TTL.
- Certificate queries are padded (RFC 7830) so relays, which drop answers
  larger than the query, let them through.
- A negative answer is final and is no longer retried against other resolvers.
- When certificates share a serial, `XChaCha20-Poly1305` is preferred.
- Domain names with empty labels (e.g. `a..b`) are now rejected.
- Updated `chacha20` to 0.10.2, as 0.10.1 was yanked.
- Replaced `aws-lc-rs` with pure-Rust crates: `x25519-dalek`, `ed25519-dalek`,
  `subtle` and `getrandom`. Building no longer needs a C toolchain.
  Certificate signatures are now verified strictly, rejecting non-canonical
  and small-order signatures and keys.

### Fixed

- Establishing sessions no longer waits for every endpoint to answer or time
  out once each provider has a session, so one unreachable endpoint no longer
  delays lookups by the full UDP+TCP timeout.
- A SERVFAIL or REFUSED answer is no longer reported as `NoRecord`; the
  lookup fails over to the next session instead.
- A Poly1305 authentication failure is no longer reported as `NoRecord`.
- IPv6 resolvers now work over UDP instead of always falling back to TCP.
- TCP retries of truncated responses are re-encrypted under a fresh nonce.
- An unreachable UDP port (e.g. over Tor) falls back to TCP at once instead
  of retrying UDP first.
- UDP replies that fail validation (wrong txid, magic, nonce or Poly1305 tag)
  are discarded while waiting for the genuine reply, so a spoofed datagram can
  no longer abort a query.
- An empty or certificate-less certificate response is reported as
  `Error::Protocol` instead of `Error::InvalidCertificate`.
- A certificate with a low-order X25519 key now fails with an error instead of
  panicking.

### Security

- Session keys and one-time Poly1305 keys are zeroized on drop, and session
  keys no longer appear in `Debug` output.
- UDP sockets are connected, so the kernel drops responses from other sources.

## 0.2.0

### Added

- Added support for DNSCrypt certificates using the `XSalsa20-Poly1305`
  cipher suite, alongside `XChaCha20-Poly1305`.
- Added CI checks for formatting, Clippy, the minimum supported Rust version,
  dependency advisories, documentation, and the supported feature sets.
- Added AdGuard DNS endpoints to the built-in resolver pool and documented all
  default resolvers.

### Changed

- Replaced the synchronous and asynchronous API variants with a single Tokio
  asynchronous API. Functions such as `resolve_async` and
  `establish_dnscrypt_session_async` are now `resolve` and
  `establish_dnscrypt_session`.
- Moved X25519, Ed25519, constant-time comparison, and secure randomness to
  `aws-lc-rs`.
- Reduced the default feature set to the optional `reqwest` integration;
  Tokio is now always enabled.
- Changed the built-in resolver pool to three Quad9 and two AdGuard DNS
  endpoints, establishing at most three live sessions per resolution.
- Corrected the documented license to 0BSD and updated the package metadata.
- Simplified the implementation, tests, and public surface while tightening
  linting and bounds-checked packet handling.

### Removed

- Removed the `tokio`, `zeroize`, and `max-security` feature flags, including
  the synchronous API and multi-provider consensus mode.
- Removed certificate serial caching after endpoint-specific caching still
  proved unreliable across provider infrastructure.

### Fixed

- Made raw UDP/TCP integration tests try the complete built-in resolver pool
  instead of depending on a small custom subset.
- Fixed certificate cipher negotiation and the live-network tests to use each
  session's advertised cipher suite.
- Fixed certificate rollback tracking for providers that share a public key
  across endpoints before removing the cache entirely.

## 0.1.1

### Added

- Initial DNSCrypt v2 client implementation with pinned resolver keys,
  certificate verification, X25519 session establishment, and
  `XChaCha20-Poly1305` encrypted queries.
- Added synchronous and Tokio asynchronous resolution, randomized query
  padding, UDP-to-TCP fallback, response validation, and short-lived result
  caching.
- Added built-in resolvers, custom resolver support, optional Reqwest
  integration, and multi-provider consensus mode.
- Added unit and live-network integration tests.
