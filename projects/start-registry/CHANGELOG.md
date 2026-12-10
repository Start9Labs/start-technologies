# Changelog

All notable changes to `start-registry` (the Start Registry server) are documented here. This project is versioned **independently** (starting at `1.0.0`); its version lives in `Cargo.toml`. Format follows [Keep a Changelog](https://keepachangelog.com/).

## [1.7.0]

### Added

- Each package version now lists the versions its own migrations can move its data to (`canMigrateTo`), beside the versions it accepts data from.
- A package version's source range is renamed from `sourceVersion` to `canMigrateFrom`, matching the manifest. StartOS before 0.4.3 still receives `sourceVersion`.

- Index subscriptions accept an optional `language` and receive registry, category, package and OS text already translated for that locale. A language with no translation falls back to each package's declared default locale. Subscriptions restart when available languages change, letting reconnecting clients select newly published translations.
- `start-registry info set-default-locale` sets the locale the registry's own text falls back to.

- `package.get` reports when the registry first published each package, as `firstPublishedAt`.

### Changed

- Privacy is set per s9pk: a private s9pk is hosted encrypted, and the registry reveals it and its key only to admins, signers authorized for its version, and the reader keys it lists. Admins manage a labeled directory of reader keys with `admin reader` commands. Package-level `package access` commands are removed.

- Answer an encrypted connection signed with a wrong clock with the registry's time, so clients whose clock is wrong can still connect.
- Tell clients why the registry refused an encrypted connection, so they can show the reason.

### Fixed

- Visiting a public registry behind an HTTPS reverse proxy now opens that registry correctly in the marketplace.

### Security

- Removing an entire package requires a registry admin. A package signer can remove only versions within their authorized version range. Reported by tcp-raw.

## [1.6.0]

### Added

- Edit OS release metadata with `os version edit`, preserving omitted fields, assets, and authorized signers.

- Restrict package metadata and icons to admins, publishers, and selected readers, with live subscription revocation and CLI access controls. Reader lists remain admin-only. Public icons remain available when a request signature is rejected. Registry clients can multiplex filtered index subscriptions and ordinary RPC calls on one WebSocket.

- Mirror another registry with `mirror-of`. The mirror follows the upstream index and its package icons live and rejects index changes. Removing the setting promotes it to a writable registry with the synchronized index.

### Changed

- Authoritative registries list package signatures from registered keys and remove other signatures from existing listings on startup. Mirrors preserve the signatures supplied by their upstream.

- Stream OS, package, and signer metadata through opt-in `db.subscribe` streams, with bounded pending revisions and OS-version-compatible views shared across subscribers.

- Reject invalid native encrypted-admission CBOR representations before field interpretation.

- Authenticate client identities through encrypted WebSocket sessions while preserving legacy HTTP request-header authentication.
- Persist the server's handshake signing key in PatchDB.
- Reject unsupported parameter shapes without dropping an authenticated connection.
- Bound replay-cache memory when clock synchronization is unavailable.
- Preserve request IDs on middleware errors.
- Keep encrypted browser RPC available over HTTP/2 connections.
- Cancel timed-out or disposed WebSocket requests without interrupting sibling calls, and release pending handlers when the socket closes.

### Removed

- Remove the unused `headline` field from OS version metadata and publication. Publishers must omit the headline argument when adding versions and use an updated CLI. Older devices continue receiving a synthesized headline for update discovery.

### Fixed

- Preserve floating-point RPC parameter precision when decoding requests.

### Security

- Bound incoming JSON-RPC request bodies to 1 MiB before authentication and decoding to prevent unbounded memory use. Inline registry icons must fit within this budget after encoding. Oversized-request errors remain readable by browser clients.
- Bound incoming legacy subscription frames and blocked writes while allowing large outgoing indexes.

## [1.5.0]

### Added

- Accept named registry profiles in `--from` and `--to` for package and OS promotion.

- Remove retained GPG exports from signers by primary-key fingerprint, preserving their signing keys and publishing permissions.

- Opening a registry's root URL redirects to the public Marketplace with that registry selected.

### Fixed

- Registry admins can sign OS assets for any version without first being added as a signer for that version.

- Preserve verified source signatures when OS versions are promoted into the registry, alongside existing destination signatures and the promoter's signature.

## [1.4.0]

### Added

- Known signers can add their signature to a package version already in the index with `start-cli registry package sign`.

- Accept verified package endorsements submitted by the CLI when adding packages, mirrors, and promoted packages, including when hosted files contain only the base archive. Signer registration and publishing authorization remain unchanged.
- Reject submitted endorsements that do not match the indexed package's exact commitment.

### Fixed

- Re-adding an already indexed package with a different key now adds that key's signature instead of discarding it.

- Registry trust proposals reference selected signer IDs and retain their complete GPG public-key information.

## [1.3.0]

### Added

- Store and serve non-English OS release-note translations for clients to select locally, retaining English notes for older clients.

- OS release metadata records the build's Git commit and whether it includes security updates, and preserves both when promoting between registries.
- OS security-update announcements are disabled by default. Registry operators can opt in with `security-notifications: true` without changing release metadata.

### Changed

- Use compact key and signature encodings in the index, with PEM-compatible responses for older clients.

### Fixed

- StartOS servers older than 0.4.0.3 are no longer offered an OS release they cannot verify, so they update to the newest release they can install.

## [1.2.1]

### Fixed

- StartOS 0.4.0.3 servers now receive pure Ed25519 signatures on OS and package assets. They were previously stripped, which blocked updating to an OS release signed with a gpg-held key.

## [1.2.0]

### Added

- **Package icons are served from a content-addressed store under `/icons/`**, and may be cached indefinitely. Each icon is stored once however many package versions and dependents use it. `package get` refers to an icon by its path under `/icons/` for StartOS 0.4.0.3 and later and for clients that send no device info; earlier StartOS versions still receive icons inline. A reverse proxy in front of the registry must forward `/icons/`.

### Changed

- **Registry signatures carry their actual scheme.** Ed25519ph signatures are now labeled with their own algorithm identifier instead of `id-Ed25519`, which now marks only pure Ed25519 signatures (made by keys held in gpg-agent). Existing signatures are relabeled on upgrade. StartOS 0.4.0.3 and earlier still receive the old labels, without the pure signatures they cannot verify. Older start-cli versions can still publish packages, add mirrors, and add or sign OS assets; accepted legacy signatures receive the correct Ed25519ph label before storage.
- **A registry serving StartWRT must set `startwrt: true`** in its config (or pass `--startwrt`), so routers keep receiving the labels they understand.

### Security

- **Update dependencies with security fixes**, including TLS certificate verification and handshake handling, HTTP/2 flow control, and XML parsing.

- Reject remote requests using unconfigured loopback signing addresses.

## [1.1.1]

- **`info set-icon` and `info set-description` accept `--clear` to remove a registry's icon and description.** Supply either a value or `--clear`, but not both. Over RPC, the existing setters accept `null` in their `icon` or `description` field to clear it; existing values still set it.

- **`package get` hides a revision once a newer revision of the same upstream version runs on all
  the same hardware.** Use `package get <id> full --all-revisions` (`allRevisions: true`,
  `otherVersions: "full"` over RPC) to list every revision the registry holds.

- **Update shared dependencies with security fixes** and replace the unmaintained YAML parser.

- **Each release's container image is published as `ghcr.io/start9labs/startos-registry:v<version>`**, the same image alpha ran for that commit.

- **Fork pull requests validate the registry's multi-architecture container build.** Manual CI dispatches build the selected architecture.

- **A registry accepts admin requests at any loopback address**, such as
  `start-cli -r http://127.0.0.1:5959` on the registry's own host.

## [1.1.0]

- **A registry can declare a description.** `info set-description` stores markdown (a
  `LocaleString`, so it can carry translations), `info` returns it, and the marketplace shows it
  above the registry's services while that registry is selected.

- **A client can follow the registry index over a websocket instead of re-fetching it.**
  `db.subscribe` returns `/index` as it stands plus a continuation id; connecting to
  `/ws/rpc/<id>` then streams its JSON patches. Callers can select `/index` or any subpath,
  including the package or OS index, while the endpoint remains unauthenticated.

- **An indexed package version now advertises which installed versions can migrate into it**, so a
  client asking for an upgrade path is offered a version it can actually install. Entries already
  in an index keep their permissive value until that version is published again.

- **Package metadata exposes hardware virtualization support.** Packages can declare access to
  `/dev/kvm` with `hardwareVirtualization`; manifests that omit the field remain compatible.

- **`os asset remove` can be run.** Its `iso`/`img`/`squashfs` handlers were registered as
  RPC-only with no CLI counterpart, so `remove` parsed as a leaf that accepts no arguments — it
  listed with a blank description and rejected `os asset remove iso 0.4.0 x86_64` as an
  unexpected argument. The three subcommands now take `<VERSION> <PLATFORM>`, mirroring
  `os asset get`. Dropping a version's index entry for a single platform no longer requires
  removing the whole version and re-adding every other platform. Asking to remove a platform the
  version has no asset for now says so instead of reporting success.

- **`start-registry` works on a registry host that listens on a non-loopback address.** With no
  `--registry`, the CLI derives the registry's address from `registry-listen` and authenticates
  with the local authcookie — but it only sent that token when the derived URL was literally
  loopback. A registry reachable from anywhere but the host itself listens on `0.0.0.0:5959`, so
  every local command went out unauthenticated and came back `Unauthorized`. A wildcard listen
  address is now dialled over loopback, and an address derived from the registry's own listen
  configuration counts as naming this machine. An explicit `--registry` URL is unchanged: the
  token still goes only to a loopback URL.

## [1.0.1]

- **Registry responses stay compatible with pre-beta.10 clients.** `package.get` re-adds a
  stubbed (empty-object) manifest `alerts` field for clients older than StartOS `0.4.0-beta.10`,
  which require it present (`alerts` was removed from the manifest in beta.10). Removed the
  long-dead `0.4.0-alpha.17`/`alpha.18` client-compatibility shims.

## [1.0.0]

- **Signer/admin authentication moved to the new request-signature scheme.** Every authenticated
  request is signed with the client's identity key and carried in the `X-Start-Auth-Sig` header,
  bound to the registry hostname; on the registry host itself, the local authcookie is presented
  as an `Authorization: Bearer` token instead of a `Cookie`. Requires `start-cli` ≥ 1.1.0.

- **`--version` reports `start-registry`'s own version** (`1.0.0`), not the StartOS platform
  version.

- **Independent versioning.** `start-registry` now carries its own version (starting at `1.0.0`) in its `Cargo.toml`, decoupled from the StartOS release line; its `.deb` is versioned from the manifest.

## [0.4.0-beta.10] — StartOS 0.4.0-beta.10

The registry server as it ships in this monorepo. Built as the multi-call binary `registrybox`, dispatching to `start-registryd` (server) and `start-registry` (CLI).

### Added

- Combined `index` endpoint exposing registry name, icon, package index, OS index, and signers.
- `info`, `os`, `package`, `admin`, `db`, and `metrics` RPC subcommands, all reachable from the `start-registry` CLI via `call-remote`.
- Package and OS asset hosting with Blake3 content commitments and signer verification.
- HTTP JSON-RPC (`/rpc`), WebSocket RPC continuations (`/ws/rpc`), and a REST continuation channel (`/rest/rpc`).
- Local + signature auth on the RPC route; admin-only commands gated by an `admin` metadata flag.
- Anonymous download/user metrics persisted in a SQLite database, surfaced via `metrics summary` / `metrics users` (admin-only).
- PatchDB-backed registry database (`<datadir>/registry.db`) with a migration runner.
- Configurable listen address (default `127.0.0.1:5959`), public hostname(s), Tor SOCKS proxy, data directory, and config-file path.
- `start-registryd.service` systemd unit and Debian packaging that installs `registrybox` as `/usr/bin/start-registrybox` with `start-registryd` / `start-registry` symlinks.
- **Mirror fallback for package downloads (#3217).** When fetching a package from upstream fails, the registry retries the buffered download and then falls back to alternate mirrors. The buffered HTTP source is unified around a single `UploadingFile` reader type with a new `DownloadHandle::download_from` that owns the per-chunk write loop, `Content-Range` parsing, and truncate/seek-between-attempts, while the retry policy (`MirrorRetry`) lives outside as a factory closure yielding the next response. Uploads keep their `O_DIRECT` path untouched.

### Changed

- **Package manifest schema served by the index updated.** The registry's package index and `get` paths track the StartOS manifest changes shipped this release:
  - `nestedRuntime` is split into `userspaceFilesystems` and `virtualNetworking` (#3271).
  - the package `alerts` field is removed (#3333); the registry no longer indexes or serves alert messages.
- **Legacy OS-version URL mapping removed (#3327).** The registry drops the URL mapping it carried for old StartOS versions.

### Security

- Inherits the workspace-wide dependency and advisory cleanup shipped this release — resolved Dependabot alerts across the Rust workspace (#3301) and forked-dep RUSTSEC advisories in tokio-tar and async-acme (#3303).
- Outbound fetches that route through the host SOCKS proxy now correctly handle `.onion` (Tor) and `.local` (mDNS) targets (b5dec33cf).

[0.4.0-beta.10]: https://github.com/Start9Labs/start-technologies
