# Architecture — start-registry

`start-registry` is one of the product wrappers in the `start-technologies` monorepo. The wrapper itself is tiny; nearly all logic lives in the shared backend crate `start-core` (`shared-libs/crates/start-core`, package `start-core`, lib name `start_core`).

## Place in the monorepo

`start-registry` lives at `projects/start-registry/` and is the product wrapper for the registry server/CLI (the `registrybox` bin + systemd unit). Its real implementation lives in `shared-libs/crates/start-core` (`src/bins/registry.rs` + `src/registry/`), and its browsing UI is `@start9labs/marketplace` (`shared-libs/ts-modules/marketplace/`). See the root [`ARCHITECTURE.md`](../../ARCHITECTURE.md) for the overall monorepo layout.

## Binary: `registrybox`

`src/main.rs` builds a `MultiExecutable` (from `start_core::bins`) and registers two entry points:

```rust
MultiExecutable::default()
    .enable_start_registry()   // "start-registry"  -> registry::cli  (CLI client)
    .enable_start_registryd()  // "start-registryd" -> registry::main (server daemon)
    .execute()
```

`MultiExecutable::execute` inspects `argv[0]` (and `argv[1]`) to choose which entry point to run, so the single compiled `registrybox` behaves as either binary depending on the name it's launched under. Installation (root `Makefile` `start-registry-install`) places the binary at `/usr/bin/start-registrybox` and symlinks `start-registryd` and `start-registry` to it.

The dispatch table also responds to `--contents` (lists the embedded sub-binaries), which the packaging tooling uses.

## Server (`start-registryd` → `registry::main`)

Defined in `shared-libs/crates/start-core/src/bins/registry.rs`:

1. Parse `RegistryConfig` (CLI flags + config files) and `load()` it.
2. Build a multi-threaded Tokio runtime.
3. `RegistryContext::init` — open/migrate the database, create the data dir, set up the HTTP client (optionally via a Tor SOCKS proxy), auth cookie, and metrics DB.
4. Start a `WebServer` bound to the configured listen address, serving `registry_router(ctx)`.
5. Install SIGINT/SIGQUIT/SIGTERM handlers that broadcast a shutdown, then drain the server gracefully.

## HTTP routing (`registry_router`)

Defined in `shared-libs/crates/start-core/src/registry/mod.rs`:

- `GET /` — HTTP 307 to `https://marketplace.start9.com/?registry=<encoded-origin>`, using the request authority.
  For `.onion`, `.local`, `localhost`, `*.localhost`, and private, loopback, link-local, or shared IP literals, the registry URL
  uses the scheme from `X-Forwarded-Proto` or the absolute request URI, defaulting to HTTP. Other hosts use HTTPS.
- `GET /health` — uncached load and health status for HTTP monitors.
- `POST /rpc/{*path}` — JSON-RPC through outer CORS and shared `Auth` (local + signature auth) and `DeviceInfoMiddleware`.
- `GET /rpc/v2` — encrypted multiplexed JSON-RPC and opt-in `rpcstream` responses. Signed ephemeral-DH admission uses two consecutive CBOR objects per hello, without URL selectors. Valid unknown keys can call public methods; per-method authorization observes current enrollment and permissions on the same open connection. Upgrade headers cannot replace its verified peer identity.
- `GET /rpc/v2/{*path}` — encrypted WebSocket RPC continuations, requiring a fresh signed hello for the exact `Guid` from any identity valid for the server's names.
- `GET /ws/rpc/{*path}` — plaintext redemption of the same single-use GUID capabilities.
- `/rest/rpc/{*path}` — REST continuation channel (e.g. large asset streams), keyed by a `Guid`.
- `GET /icons/{*path}` — a package or dependency icon from the content-addressed store. Access follows the visibility of the package versions referencing the bytes. Public references permit immutable public caching; private-only references require an authorized request signature and return `private, no-store`. Package versions refer to an icon by this path, `blake3/<hash>.<ext>`; `DeviceInfoMiddleware` inlines it as a data URL for StartOS before 0.4.0.3.

## RPC API surface (`registry_api`)

Subcommands (same module), each available over RPC and to the `start-registry` CLI via `with_call_remote`:

| Command   | Module                | Purpose                                                                  |
| --------- | --------------------- | ------------------------------------------------------------------------ |
| `index`   | `mod::get_full_index` | full combined index (name, icon, packages, OS, signers)                  |
| `info`    | `registry/info.rs`    | set/get registry info and categories                                     |
| `os`      | `registry/os/`        | OS version index + asset (image) management                              |
| `package` | `registry/package/`   | add/get/list packages, versions, assets                                  |
| `admin`   | `registry/admin.rs`   | manage admins, signers and reader keys                                   |
| `db`      | `registry/db.rs`      | dump/inspect the registry database; subscribe to `/index` or any subpath |
| `metrics` | `registry/metrics.rs` | download/user metrics summaries (admin-only)                             |

### Registry index subscriptions

The public `db.subscribe` RPC accepts optional `pointer`, `osVersion`, `language` and `since` parameters. The pointer
may select `/index` or any descendant; omitting it or passing `null` selects `/index`. Without
`rpcstream` opt-in, the response contains an initial `{ id, value }` dump and a continuation
`guid`. Connecting to `/rpc/v2/<guid>` streams revisions relative to the selected subtree. This
contract also applies to ordinary calls on the shared WebSocket.

With `rpcstream`, the initial response is `{ epoch, id, value, revisions }`. `since: { epoch, id }`
from an earlier response of the same view and subtree replays what the subscriber lacks in
`revisions`, with `value` null; otherwise the response is a dump with `revisions` null. Revision
ids are the registry database's own, so they increase but may skip numbers. A view's epoch is
derived from the database lineage and the view, so a rebuilt view recognizes cursors from
that lineage. When the view's own history does not reach the cursor, `IndexHistory`
(`registry/history.rs`) rebuilds the database as of the cursor from the inverse patches it
keeps in the private `<datadir>/index-history` cache. The mirror shares the resulting bridge
between requests for the same cursor and target revision, then scopes it to each subscription.
Replay requires the projected subtree at the cursor to advance to the same value a dump would
return, including array positions. A restart retains the lineage when the recorded tip matches
the database on open. With unavailable history the registry still serves the index and dumps
when it cannot replay. Clients that read only `{ id, value }` are unaffected.

Full dumps outside `/index/os` are admitted by a semaphore of `--max-concurrent-dumps` permits
(default 16). A dump waits up to 10 seconds for a permit, then fails with `RateLimited`; a streamed
dump holds its permit until its initiating response is written to the transport or discarded.
Legacy continuation requests hold a permit through handler completion, not response transmission.
Replays need no permit.

`GET /health` (`registry/health.rs`) reports open streamed subscriptions, including redeemed
legacy continuations, live mirrors, dumps in flight against the limit, dump, replay and refusal
counts since start, the history's lineage and reach, and the process's resident and peak memory.
It answers 503 with `status: "degraded"` for five minutes after any refused dump, and 200 otherwise.

`language` resolves every `LocaleString` in the view with `LocaleString::localize_for`:
the exact or same-language translation, else the owner's declared default locale
(`PackageMetadata::default_locale` for package text, `FullIndex::default_locale` for
registry text, set by `info set-default-locale`), else an arbitrary stored one. The
requested language is first matched against the locales in the reader's visible index
(`best_locale`); a language matching none of them shares the default view, where
every string resolves to its owner's default, so requests cannot create views beyond
the index's own languages.
`IndexLocaleTracker` (`registry/locales.rs`) holds those locales per package. It
captures the database and locale metadata together, recomputing the locales when
`/index` changes. A subscription with `language` waits for a snapshot at or after its initiating
database revision and resolves both reader access and language against that snapshot,
without walking the index. Root revisions also advance snapshot freshness when
permissions outside `/index` change. Each distinct reader, `osVersion`
compatibility and `language` combination is an `IndexView` served by a lazily
created in-memory PatchDB mirror (`registry/mirror.rs`), shared by its
subscribers and dropped with the last of them. A localized mirror ends its subscriptions
when the reader-visible locale inventory changes; reconnecting resolves the requested
language again, including newly added exact or same-language translations. Unlocalized
mirrors continue streaming.

With `rpcstream: "1.0"` on `/rpc/v2`, the same method returns the dump directly as its initiating
result and sends subsequent `Revision` events under that request ID. Closing a stream releases
its subscription; ordinary calls and other subscriptions retain the connection.

StartOS opens one `/rpc/v2` socket per registry, multiplexing `/index` and the selected OS source's
`/index/os` subscriptions. StartOS's account developer key authenticates its client identity during
signed-DH admission; initiating messages include the client's OS version inside that encrypted channel.
Responses permit 64 MiB logical payloads independently of request limits; wire allowances include
framing and ciphertext overhead.
Package queries and registry information use the backend cache; browser sessions observe projected
package and OS metadata through PatchDB. Subscriptions reconnect with jittered backoff,
resuming from a matching saved cursor when the registry retains that view and history;
otherwise they receive a fresh dump. Cached metadata remains available offline, with connection
availability reported separately from registry configuration. Malformed saved source URLs are skipped independently without
rewriting configured intent. Streaming requires signed-DH admission, `rpcstream` and a configured
hostname covering the client's selected URL host. A legacy HTTP 200 without upgrading, or upgrade HTTP 404/405/501, selects signed HTTP
polling every 15 minutes, using full/all-revision `package.get`, `info` and the selected `os.index`.
Each cycle rechecks upgrade support. Successful polling marks observed availability; failed polls
retain caches without granting trust. Redirects, authorization errors and failed encrypted admission
never select fallback. Older clients can still call `db.subscribe` without opting in.

Both transports read filtered in-memory replicas and use bounded, 32-revision JSON queues. Slow
subscribers close rather than skip patches. Replicas are created lazily for each effective reader
and wire-compatibility profile. Equivalent OS versions share a profile. Unversioned subscriptions
keep `sourceVersion` for older registry mirrors; ordinary unversioned listing RPCs use
`canMigrateFrom`. Public-only readers share the profile's public replica; admins and
requesters who see a private s9pk use their verified request key. Every source revision rechecks
enrollment, admin status and package permissions before applying the version-specific projection.
`device_info::WireCompatibility` owns these projections for ordinary RPC responses and replicas,
including legacy icons, notes, headlines and key/signature encodings. Canonical storage remains migrated to
the current schema; PatchDB derives patches from the projected values. A projection failure ends
its subscriptions and permits rebuilding the failed replica without closing unrelated streams.
A public-mirror subscriber must resubscribe after receiving a private-access grant. StartOS's
registry-management More menu offers refresh in every connection state, restarting that
registry's grouped watches without changing signing-key trust or discarding cached listings. Weak mirror entries share work across subscribers; dropping the last subscriber cancels that mirror's task.

StartOS derives security notifications from the selected source's OS metadata, filtering by source
version, platform, and installed build. Delivery history remains keyed by registry URL, version, and
build hash across reconnects and restarts.

## Mirroring (`registry/upstream.rs`)

With `mirror-of` set, `RegistryContext::init` spawns one task that admits an encrypted session to the
upstream under the registry's server identity and streams `db.subscribe` for `/index` without an
OS version. It shares `SubscriptionFollower` (dump/revision application, heartbeat and initial deadline)
with StartOS's registry caches. Each update copies missing stored icons from the upstream's `/icons/`,
verifying their blake3 names, then replaces the local `index`. Signed icon requests refuse redirects and
have a 30-second total deadline. An icon the upstream withholds is retried on the next update. Connection
failures reconnect with the shared jittered 30–300 second backoff.

Handlers that write the index carry the `WRITES_INDEX` metadata, inherited by subtrees. The
`MirrorGuard` RPC middleware rejects them while mirroring. `admins`, metrics and `serverIdentityKey` live
outside `index` and remain local.

## Data model

`RegistryDatabase` (in `registry/mod.rs`) is a PatchDB document:

- `migrations` — applied migration names (`registry/migrations`).
- `admins` — set of admin `Guid`s.
- `index: FullIndex` — `{ name, icon, description, package: PackageIndex, os: OsIndex, signers: BTreeMap<Guid, SignerInfo>, trustSigners: Set<Guid> }`.

The admin-only RPC `registry.info.set-trust-signers` accepts `{ signers: Guid[] }`,
selecting a subset of the existing signer records. `registry.info` returns the
selected IDs and complete records as `trustSigners: Record<Guid, SignerInfo>`.
Signer records retain their original GPG exports and per-key identities and
fingerprints. An empty selection proposes no keys. StartOS trusts newly offered
keys for packages when connecting; keys discovered by index synchronization start disabled,
with notifications for newly offered or dropped keys. StartOS trusts a registry's keys for OS updates automatically only when a user
chooses it for StartOS updates.

Package and OS indexes (`registry/package/index.rs`, `registry/os/index.rs`) hold versions, dependency `VersionRange`s, and `RegistryAsset`s. Package assets carry Merkle archive commitments; OS assets carry Blake3 commitments.

Package and OS asset ingestion accept a default-empty `signatures` map alongside the authenticated uploader's `signature`. Each submitted signature is verified against the asset commitment and signature context before merging with existing signatures. The fresh uploader signature takes precedence over a submitted signature for the same key; merging preserves existing signatures for a matching commitment. Authoritative registries retain package signatures from keys registered in `index.signers`; ingestion, signer/key removal, and each authoritative startup enforce that rule. A `mirror-of` registry preserves its upstream's signatures, including its cached index on restart. Promotion forwards every source mirror URL and the source signature map, and adds the promoter's signature. Endorsements do not register signers, change trust proposals, or grant publishing authorization; the authenticated uploader must retain permission to publish. Deploy the updated registry before the promoting CLI: older registries ignore the additional map.

Each package s9pk `RegistryAsset` carries an optional `private` keystream (`KeyStreamInfo`,
AES-256-CTR with a 128-bit counter) and `readers`, IDs from the admin-only `index.readers`
directory of labeled keys. A null keystream means plaintext hosting and public visibility.

Package access is one ordered `Tier` (`registry/package/index.rs`): Unprivileged, Reader,
Publisher, Admin. A requester is Admin on every package, Publisher on the versions in their
`PackageInfo.authorized` range, and Reader on the s9pks listing one of their reader keys. Each
operation requires a minimum tier: a public s9pk Unprivileged, a private one Reader; reader lists,
the export's reader directory, publishing, mirroring and removing a version Publisher; removing a
whole package Admin. Versions left without s9pks and packages left without versions are hidden.
Browsing endpoints, mirrors, and stored-icon references share these checks; the reader directory
in the full index is admin-only. `package.add` decrypts each URL
with the submitted keystream before verifying it; `add-mirror` uses the stored keystream.
`RegistryAsset` download helpers decrypt through `KeyStreamSource`. StartOS's UI-readable
`public.registryIndexes` retains the view authorized for the server identity, including private-asset
keystreams. `package.version.export` returns a version as the requester sees it. Promotion reads it,
forwards each keystream, and registers missing reader keys on the destination with their labels. Migration
`m_05_s9pk_access` removes the earlier package-level policy. Invalid resource proofs retain
anonymous access to public icons; inaccessible private-only icons return 404.
Signed public browsing retains the verified identity without adding admin audit records.

OS versions use the shared `LocaleString` for `releaseNotes`, as package metadata does:
a plain string or a locale-to-Markdown map. The compiler includes `en_US` in translated
maps. Current clients receive the complete map and select locally with `LocalizePipe`.
Existing English-only records deserialize unchanged without a migration.

`os.version.add` and an explicit `os.version.edit` release-notes value replace the entire `LocaleString`; promotion preserves it unchanged. `os.version.edit` requires an existing version and changes only supplied metadata fields, preserving assets and authorized signers. Its optional `expectedGitHash` check and metadata changes share one database mutation.
The second positional CLI argument accepts prose or a JSON locale map. Publishers
require the `<RELEASE_NOTES_OR_JSON>` help marker and reject CLIs requiring `<HEADLINE>`
before writes.
Registries must be upgraded before publishing maps.

`DeviceInfoMiddleware` projects English notes in responses for StartOS before 0.4.0.5
and string-only StartWRT clients. It uses the device version, or an explicit update
source version without a device header. Headerless queries without a source version
retain the full map. Projection covers OS version queries, the OS index and the full
index; stored notes remain unchanged.

`WireCompatibility` preserves update discovery for StartOS through 0.4.3
and StartWRT by synthesizing `headline: "v<version>"` in ordinary OS responses
and versioned subscription snapshots/revisions. The StartOS bound includes the
0.4.3 alpha builds published before the field's removal, which still require it.
Ordinary calls select compatibility from the device header or explicit update
source version; subscriptions use `osVersion`.
Canonical projections omit persisted headlines without rewriting the database.

## Persistence

`RegistryContext::init` resolves `datadir` (default `/var/lib/startos`) and:

- Opens `<datadir>/registry.db` as a `TypedPatchDb<RegistryDatabase>`; initializes it on first run and runs pending migrations.
- Stores package and dependency icons once each under `<datadir>/icons/blake3/`, named by the blake3 of their bytes, and deletes those the index no longer refers to.
- Opens a SQLite connection for metrics.
- Hosts asset files under the data directory.

## Frontend

The registry has no bundled UI of its own; the browsing/search/download UI is the shared Angular library **`@start9labs/marketplace`** at `shared-libs/ts-modules/marketplace/`. App projects (StartOS web, etc.) consume that library and point it at a registry's RPC endpoints. The library is source-consumed via tsconfig paths within the `shared-libs/ts-modules` workspace of shared TypeScript modules.

## Further reading

- [README.md](./README.md) — what the registry is and how to run it.
- [AGENTS.md](./AGENTS.md) — build, test, and contribution workflow.
