# Main

`setupMain()` defines the runtime behavior of your service -- daemons, health checks, volume mounts, environment variables, and config file generation. It runs each time the service is started.

## Basic Structure

```typescript
import { i18n } from './i18n'
import { sdk } from './sdk'
import { uiPort } from './utils'

export const main = sdk.setupMain(async ({ effects }) => {
  /**
   * ======================== Setup (optional) ========================
   *
   * In this section, we fetch any resources or run any desired preliminary commands.
   */
  console.info(i18n('Starting Hello World!'))

  /**
   * ======================== Daemons ========================
   *
   * In this section, we create one or more daemons that define the service runtime.
   *
   * Each daemon defines its own health check, which can optionally be exposed to the user.
   */
  return sdk.Daemons.of(effects).addDaemon('primary', {
    subcontainer: sdk.SubContainer.of(
      effects,
      { imageId: 'hello-world' },
      sdk.Mounts.of().mountVolume({
        volume: sdk.volumes.main,
        subpath: null,
        mountpoint: '/data',
        readonly: false,
      }),
      'hello-world-sub',
    ),
    exec: { command: ['hello-world'] },
    ready: {
      display: i18n('Web Interface'),
      fn: () =>
        sdk.healthCheck.checkPortListening(effects, uiPort, {
          successMessage: i18n('The web interface is ready'),
          errorMessage: i18n('The web interface is not ready'),
        }),
    },
    requires: [],
  })
})
```

> [!NOTE]
> `main` is **always** `setupMain`. What you return from it is the daemon topology: the static `sdk.Daemons.of(effects)` chain above, or — for a daemon set that changes at runtime (one per tunnel, site, or account) — `return sdk.Daemons.dynamic(effects, async ({ effects }) => …)`. The reconciler diffs the running daemons against a freshly-built list on each config change instead of restarting them all, and reconciles **in place** rather than restarting the service. Both are a `DaemonBuildable`. See [Create Dynamic Daemons](./recipe-dynamic-daemons.md).

## SubContainers

SubContainers are isolated filesystem environments created from Docker images. They provide the rootfs for running daemons, oneshots, and one-off commands.

### Creating SubContainers

**`SubContainer.of()`** -- creates a long-lived subcontainer (for daemons and oneshots):

```typescript
const appSub = sdk.SubContainer.of(
  effects,
  { imageId: 'my-app' },
  sdk.Mounts.of().mountVolume({
    volume: sdk.volumes.main,
    subpath: null,
    mountpoint: '/data',
    readonly: false,
  }),
  'my-app-sub',
)
```

> [!NOTE]
> `SubContainer.of()` is **lazy** — it returns immediately and only materializes the filesystem on first use, so you pass it straight to `addDaemon()` with no `await`. If materialization fails, the next use retries it. If you need a synchronous `.rootfs`, `.guid`, or `.subpath()` before running anything, `await` the accessor or create it eagerly with `sdk.SubContainer.eager(...)`.

**`SubContainer.withTemp()`** -- creates a temporary subcontainer that is automatically destroyed after the callback completes. Use this for one-off commands in actions, init functions, or migrations:

```typescript
await sdk.SubContainer.withTemp(effects, { imageId: 'my-app' }, mounts, 'temp-task', async sub => {
  await sub.execFail(['my-command', '--flag'])
})
```

### Image Options

The second argument to `SubContainer.of()` and `SubContainer.withTemp()` accepts:

| Option      | Type                            | Default | Description                                                             |
| ----------- | ------------------------------- | ------- | ----------------------------------------------------------------------- |
| `imageId`   | string                          | —       | Required. The Docker image ID from the manifest `images` field          |
| `sharedRun` | boolean                         | `false` | Bind-mount the host's `/run` directory into the subcontainer            |
| `layers`    | `VolumePath[]`                  | `[]`    | Read-only [volume layers](#volume-layers) over the image, topmost first |
| `persist`   | <code>VolumePath \| null</code> | `null`  | Writable top layer kept in a volume after the subcontainer is destroyed |

By default, subcontainers share `/dev` and `/sys` with the host. Setting `sharedRun: true` additionally shares `/run`, giving access to host runtime sockets (D-Bus, systemd, PID files). Most services do not need this -- only use it when the container must communicate with host system services.

### Volume Layers

Volume layers require StartOS 0.4.3 or later. Keep the SDK's default OS version or declare at least `0.4.3` in the manifest.

A `VolumePath` names a path in one of the package's volumes: `{ volume: sdk.volumes.main, subpath: 'drivers' }`. Use `subpath: null` for the whole volume.

A subcontainer's root is an overlay of its image. Writes normally land in a temporary layer that is discarded when the subcontainer is destroyed. `persist` keeps that writable layer in a directory of one of your volumes instead, and `layers` stacks such directories, read-only, over the image of later subcontainers. Together they let a package extend an image at runtime — installing libraries or drivers with the image's own package manager — and reuse the result:

```typescript
const driversLayer = { volume: sdk.volumes.layers, subpath: 'drivers' }

// Build the layer: everything this subcontainer writes stays in layers/drivers.
await sdk.SubContainer.withTemp(effects, { imageId: 'my-app', persist: driversLayer }, null, 'build-drivers', async sub => {
  const asRoot = { user: 'root', timeout: null }
  await sub.execFail(['apt-get', 'update'], asRoot)
  await sub.execFail(['apt-get', 'install', '-y', 'my-driver'], asRoot)
})

// Use it: the daemon sees the image with the installed packages on top.
const appSub = sdk.SubContainer.of(effects, { imageId: 'my-app', layers: [driversLayer] }, mounts, 'my-app-sub')
```

- **The package owns the layer.** StartOS never rebuilds or invalidates it. A layer built against one image can break on top of another (stale libraries or package databases), so record what it was built against — the package version, say — and delete and rebuild the directory when that changes. The retained directory is accessible at `/media/startos/volumes/<volume>/<subpath>`.
- **One writer per directory tree.** StartOS refuses overlapping layer directories when either is writable, even within a single request. Read-only layers may overlap. The check covers StartOS-managed overlays, including backup containers. Edit, replace, or delete backing directories only after every subcontainer using them is destroyed and any independent mounts or handles are closed.
- **`persist` creates its directory**; a `layers` entry must already exist. Paths must stay on the volume mount without traversing symlinks. A persisted path must be a subdirectory. StartOS reserves `.startos-overlay-work` at the volume root for overlay bookkeeping.
- **Rebuild layers after restore.** Keep rebuildable layers in a dedicated volume outside `sdk.setupBackups`. A raw overlay layer can store deletions as whiteouts and use privileged overlay xattrs; ordinary package backups do not preserve that format.
- `layers` and `persist` are part of a daemon's `configHash`, so changing them restarts the daemon.

### Convention: Inline SubContainer.of()

When a subcontainer is only used by one daemon, inline the `SubContainer.of()` call directly inside `addDaemon()` rather than extracting it into a separate variable. Only extract to a variable when the same subcontainer is reused across multiple daemons, oneshots, or exec calls. See the basic example at the top of this page.

## Reactive vs One-time Reads

When reading configuration in `main.ts`, you choose how the system responds to changes:

| Method            | Returns             | Behavior on Change                                  |
| ----------------- | ------------------- | --------------------------------------------------- |
| `.once()`         | Parsed content only | Nothing -- value is stale                           |
| `.const(effects)` | Parsed content      | Re-runs the `setupMain` context, restarting daemons |

```typescript
// Reactive: re-runs setupMain when value changes (restarts daemons)
const store = await storeJson.read().const(effects)

// One-time: read once, no re-run on change
const store = await storeJson.read().once()
```

### Subset Reading

Use a mapper function to read only specific fields. This is more efficient and limits reactivity to only the fields you care about:

```typescript
// Read only secretKey - re-runs only if secretKey changes
const secretKey = await storeJson.read(s => s.secretKey).const(effects)
```

### Other Reading Methods

| Method                         | Purpose                             |
| ------------------------------ | ----------------------------------- |
| `.onChange(effects, callback)` | Register callback for value changes |
| `.watch(effects)`              | Create async iterator of new values |

## Getting Hostnames

Interfaces are reached through their **host**. `sdk.host.getOwn(effects, hostId)` returns the host (`hostId` is the id you passed to `sdk.MultiHost.of`); the interface you exported lives under one of the host's bindings, and its `addressInfo` comes back **pre-filled** — call `.format(...)` on it for resolvable hostnames/URLs (also `.filter(...)`, `.matchesAny(...)`, `.nonLocal`, `.public`, `.bridge`, `.toUrl`):

```typescript
const host = await sdk.host.getOwn(effects, 'ui').const()
const ui = Object.values(host?.bindings ?? {})
  .flatMap(b => Object.values(b.interfaces))
  .find(i => i.id === 'ui')

const allowedHosts = ui?.addressInfo.format('hostname-info').map(h => h.hostname.value) ?? []
```

`.const()` sets up a reactive watcher — `setupMain` re-runs whenever the host's bindings, addresses, or exported interfaces change.

### Narrowing the set

Three shorthands cover most needs:

| shorthand   | keeps                                                                                 |
| ----------- | ------------------------------------------------------------------------------------- |
| `.nonLocal` | what a client off the box can reach — drops loopback, IPv6 link-local, and the bridge |
| `.public`   | only addresses flagged `public` — WAN IPs, public domains, onions                     |
| `.bridge`   | only the `lxcbr0` addresses other containers reach you on                             |

Beyond those, `.filter({ kind, visibility, pluginId })` composes as an intersection and `.matchesAny([...])` unions:

```typescript
addresses.nonLocal.filter({ kind: 'domain' }) // domains, off-box only
addresses.matchesAny([{ kind: 'mdns' }, { kind: 'domain' }]) // either one
```

`predicate` is the escape hatch for what those cannot express; it hides its condition in a function body, where the declared forms state theirs inline.

**`exclude` drops anything matching _any_ field of the nested filter**, so `exclude: { kind: 'ipv4', visibility: 'public' }` removes every IPv4 _and_ every public address, not just the public IPv4s. Union the complements instead:

```typescript
addresses.matchesAny([{ visibility: 'private' }, { exclude: { kind: 'ipv4' } }]) // everything but a public IPv4
```

To react to only a slice of the host, pass a `map` selector (and optional `eq`, default deep-equal) to `getOwn`/`get`. `.const()` then re-runs only when the mapped value changes rather than on any change to the whole host:

```typescript
// re-run only when THIS interface's address info changes
const ui = await sdk.host.getOwn(effects, 'ui', host => host?.bindings[80]?.interfaces['ui']).const()
```

## Oneshots (Runtime)

Oneshots are commands that run to completion on every startup, before daemons. Use them for work whose answer can differ on the next start — file ownership, filesystem attributes, an app-level schema upgrade driven by the app's own state:

```typescript
// change ownership of a directory
.addOneshot('chown', {
  subcontainer,
  exec: {
    command: ['chown', '-R', 'user:user', '/data',],
    user: 'root',
  },
  requires: [],
})
.addOneshot('collectstatic', {
  subcontainer: appSub,
  exec: { command: ['python', 'manage.py', 'collectstatic', '--noinput'] },
  requires: ['migrate'],
})
```

> [!WARNING]
> Do NOT put one-time setup work (like `createsuperuser`) in `main.ts` oneshots -- they run on every startup and will fail on subsequent runs. Use a custom init file (e.g. `init/seedFiles.ts`) instead. See [Initialization Patterns](./init.md) for details.

### Choosing Between a Oneshot, an Init, and a Migration

All three can express work that happens once, so "it only needs to happen once" does not pick one. What picks one is **what determines when the work runs**.

| Mechanism                                         | Runs                                                                        | Keyed to                    |
| ------------------------------------------------- | --------------------------------------------------------------------------- | --------------------------- |
| [`migrations.up`](./recipe-version-migrations.md) | once per install, crossing a version edge                                   | the stored **data version** |
| [`setupOnInit`](./init.md)                        | every container init, then again on every change to anything it `.const()`s | **why** it came up (`kind`) |
| `.addOneshot`                                     | every `main()` start, before its daemons                                    | nothing — it always runs    |

Ask what the work is a function of:

- **The package version that wrote the data → `migrations.up`.** Only the version graph knows which version produced what is on disk. Relocating files an older release left in the wrong place, rewriting a config whose shape changed, repairing permissions an older release set — all of these. It also covers restoring a backup taken below the current version, because it dispatches off the restored data version, and it never runs on a fresh install.
- **Why the container came up → `setupOnInit`.** Fresh install vs. restore vs. update vs. rebuild. Generating an internal secret must happen on install and never on restore. `kind` is the whole point, and no other mechanism has it. An init handler is also a reactive context in its own right — a `.const()` inside one re-invokes that handler for the life of the container — so ongoing work that keeps a file, a task, or a registration correct belongs there too, and does not need `main` ([Init Handlers Are Reactive](./init.md#init-handlers-are-reactive)).
- **The app's or the volume's own state, re-asked every start → a oneshot.** `chown`, because StartOS mounts volumes root-owned every time. An app's schema upgrade, because which schema the data is in is the app's state and not the package's version.

Two traps worth naming:

- **"Migration" means two unrelated things.** An _application_ schema migration (`occ upgrade`, `alembic upgrade`, `manage.py migrate`) is driven by app state, re-asked every start, and belongs in a oneshot. A _package data_ migration is driven by the package version and belongs in `migrations.up`. Do not let the shared word decide the mechanism.
- **Idempotence does not make a oneshot the right home for one-time work.** A guard that makes version-keyed work safe to repeat is a _proxy_ for the version rather than the version itself, and it silently stops being faithful as the code around it changes. Where more than one mechanism would work, prefer the one whose scope closes soonest: work on a version edge is read once and never reasoned about again, while work in a oneshot stays live for every future reader of `main.ts`.

If the work needs a running daemon it cannot be a migration — migrations execute during init, before `main`. Use a oneshot, or an init that spins up its own subcontainer.

## Exec Command

### Using Upstream Entrypoint

If the upstream Docker image has a compatible `ENTRYPOINT`/`CMD`, use `sdk.useEntrypoint()` instead of specifying a custom command. This is the simplest approach and ensures compatibility with the upstream image:

```typescript
.addDaemon('primary', {
  subcontainer: appSub,
  exec: {
    command: sdk.useEntrypoint(),
  },
  // ...
})
```

You can pass an array of arguments to override the image's `CMD` while keeping the `ENTRYPOINT`:

```typescript
.addDaemon('postgres', {
  subcontainer: postgresSub,
  exec: {
    command: sdk.useEntrypoint(['-c', 'listen_addresses=127.0.0.1']),
  },
  // ...
})
```

**When to use `sdk.useEntrypoint()`:**

- Upstream image has a working entrypoint that starts the service correctly
- You want to use the entrypoint but optionally override CMD arguments
- Examples: Ollama, Jellyfin, Vaultwarden, Postgres

### Custom Command

Use a custom command array when you need to bypass the entrypoint entirely:

```typescript
.addDaemon('primary', {
  subcontainer: appSub,
  exec: {
    command: ['/opt/app/bin/start.sh', '--port=' + uiPort],
  },
  // ...
})
```

### Running the Entrypoint as PID 1 (`runAsInit`)

Some images bundle their own init system or process supervisor — `s6-overlay` (used by **every** `linuxserver/*` image), `tini`, `dumb-init`, or `supervisord` — and that supervisor expects to run as **PID 1**. In a StartOS subcontainer the daemon command is not PID 1 by default, so such a supervisor aborts on startup (s6 logs `s6-overlay-suexec: fatal: can only run as pid 1`). Set `runAsInit: true` on the `exec` to make the command the container's init process:

```typescript
.addDaemon('primary', {
  subcontainer: appSub,
  exec: {
    command: sdk.useEntrypoint(),
    runAsInit: true, // image bundles s6-overlay / tini / supervisord, which must be PID 1
    env: { PUID: '1000', PGID: '1000', TZ: 'Etc/UTC' },
  },
  // ...
})
```

**When to use `runAsInit: true`:**

- The image uses `s6-overlay` (any `linuxserver/*` image), `tini`, `dumb-init`, or `supervisord` as its entrypoint
- The daemon starts but its supervisor immediately crashes complaining it is not PID 1

Leave it off (the default) for images whose entrypoint is the application binary itself — StartOS's own init is PID 1 there and collects the processes your daemon orphans. With `runAsInit: true` that collecting is the entrypoint's job, which is why it belongs to images that supply a real init. (`runAsInit` is declared on the `exec` options in `Daemons.d.ts` — like many SDK options, it's easier to find by grepping the types than by searching the docs; see [Search the SDK before deciding something is impossible](workflow.md#search-the-sdk-before-deciding-something-is-impossible).) See [Package a Prebuilt Docker Image](recipe-prebuilt-image.md) for the full prebuilt-image workflow.

## Environment Variables

Pass environment variables to a daemon or oneshot via the `env` option on `exec`:

```typescript
.addDaemon('main', {
  subcontainer: appSub,
  exec: {
    command: sdk.useEntrypoint(),
    env: {
      DATABASE_URL: 'sqlite:///data/db.sqlite3',
      SECRET_KEY: store?.secretKey ?? '',
    },
  },
  // ...
})
```

The process also receives the image's environment variables and, unless the image sets one, the server's language as `LANG` when the image includes that locale; these `env` values override both. Set a variable to `undefined` to remove it, e.g. `env: { LANG: undefined }`.

Environment values travel through numbered `JSON_ENV_0`, `JSON_ENV_1`, … variables rather than command-line arguments. The SDK splits large JSON payloads into UTF-8 chunks of at most 64 KiB; Linux's total exec size and individual service-variable limits still apply. Per-command values support embedded newlines; multiline image defaults require packing with start-cli 2.6.0 or later, which stores them in the image's JSON metadata. The SDK also reads legacy image environment files.

## Health Checks

There are two kinds of health checks:

### Daemon Readiness (`ready`)

Every daemon has a `ready` property that tells StartOS when the daemon has started. This is defined inline on the daemon and determines when dependent daemons (via `requires`) can start:

```typescript
.addDaemon('app', {
  subcontainer: appSub,
  exec: { command: sdk.useEntrypoint() },
  ready: {
    display: i18n('Web Interface'),
    fn: () =>
      sdk.healthCheck.checkPortListening(effects, 8080, {
        successMessage: i18n('Ready'),
        errorMessage: i18n('Starting...'),
      }),
    gracePeriod: 30_000,  // optional: treat failures as "starting" for this long (ms)
  },
  requires: [],
})
```

Use `display: null` for internal daemons (databases, caches) whose readiness check should not be shown to the user.

### Standalone Health Checks (`addHealthCheck`)

For ongoing conditions beyond daemon readiness — sync progress, network reachability, secondary interface availability — use `.addHealthCheck()` in the daemon chain. These run continuously and are displayed to the user. Their IDs are what dependency packages reference in their `healthChecks` array.

```typescript
.addHealthCheck('sync-progress', {
  ready: {
    display: i18n('Sync Progress'),
    fn: async () => {
      const res = await appSub.exec(['myapp', 'sync-status'])
      const synced = res.exitCode === 0
      return {
        result: synced ? 'success' : 'loading',
        message: synced ? 'Fully synced' : 'Syncing...',
      }
    },
  },
  requires: ['app'],  // only runs after 'app' daemon is ready
})
```

A health check can also return `result: 'disabled'` with an informational message when the check does not apply (e.g., reachability check when no public address is configured).

Standalone health checks can be conditional — return `null` instead of the config object to skip the check entirely:

```typescript
.addHealthCheck('optional-feature', () =>
  featureEnabled
    ? { ready: { display: i18n('Feature'), fn: checkFn }, requires: ['app'] }
    : null,
)
```

### Health Check Result States

The `fn` returns an object with `result` and `message`:

| Result     | Meaning                       | When to use                                                      |
| ---------- | ----------------------------- | ---------------------------------------------------------------- |
| `success`  | Healthy and fully operational | Service is ready and serving                                     |
| `loading`  | Operational but catching up   | Syncing blocks, indexing data                                    |
| `disabled` | Intentionally inactive        | Feature excluded by config (e.g. onlynet)                        |
| `starting` | Not yet ready                 | Still initializing (also set automatically during `gracePeriod`) |
| `failure`  | Unhealthy                     | Process crashed, port not listening, dependency unreachable      |

`loading` and `failure` require a `message` string. Other states accept an optional message.

`fn` receives an `AbortSignal` that aborts when the check stops. Stopping never waits for a check in flight, so pass the signal to anything the check could block on, such as `subcontainer.exec(command, { abort: signal })`.

### Built-in Health Check Helpers

Available on `sdk.healthCheck`:

- **`checkPortListening(effects, port, { successMessage, errorMessage })`** — checks if a TCP port has a listening socket, or a UDP port is bound, by reading `/proc/net`. A TCP connection left in `TIME_WAIT` after its process exits does not count. Lightweight, no network I/O. Preferred for daemon readiness checks.
- **`checkWebUrl(effects, url, { accept, signal, successMessage, errorMessage })`** — fetches a URL, succeeds on any HTTP response. Pass `accept: r => r.ok` to fail on a non-2xx status, and the check's `signal` to abort the request when the check stops.
- **`runHealthScript(command, subcontainer, { errorMessage })`** — runs a command in a subcontainer, succeeds on exit code 0.

### Gateway Consistency

Replies to a connection leave through the gateway it arrived on, but connections a service starts leave through its outbound gateway, which the user chooses. A service that advertises a public address and then starts flows itself — a TURN relay, a mail server sending from an address its DNS records authorize — sends them from another address when the two gateways differ.

`sdk.host.getAddressGateways(effects, hostId, addresses)` returns the service's outbound gateway and, for each address passed in, the gateway publishing it (`null` when none does). It reads both once per call, so a health check can call it on every poll without restarting the service. Pass the addresses the service actually advertises, read back from its rendered configuration, not the inputs it was rendered from:

```typescript
.addHealthCheck('gateway-match', {
  ready: {
    display: i18n('Outbound Gateway'),
    fn: async () => {
      const ips = await turnserverConf.read(c => c.externalIps).once()
      if (!ips?.length) return { result: 'disabled' as const }
      const { outbound, addresses } = await sdk.host.getAddressGateways(
        effects,
        turnHostId,
        ips,
      )
      return addresses.every(a => a.gateway === outbound)
        ? { result: 'success' as const }
        : {
            result: 'failure' as const,
            message: i18n(
              'Relayed traffic leaves through ${outbound}, not the gateway these addresses are published on. Set the outbound gateway to match.',
              { outbound },
            ),
          }
    },
  },
  requires: ['coturn'],
})
```

Which rule applies — every address on the outbound gateway, or the outbound gateway among them — and what the message says belong to the package. A failing check reports a mismatch; it does not stop traffic already flowing. A passing one establishes that both directions use one gateway, not that outbound traffic carries an advertised source address: a gateway with several public addresses, or IPv6 source selection, can still pick another.

### Polling Triggers

Every health status accepts a `message` string that the UI displays verbatim. Empty or absent messages use the localized status label. A `starting` or `loading` result can also set `waiting: true` to show a clock instead of a spinner while waiting for an external condition; omitting it defaults to `false`. Readiness still follows `result`, not the waiting flag.

By default, health checks poll every 1 s while `starting` or `failure`, and every 30 s while `success`, `loading`, `disabled`, or `starting` with `waiting: true`. A check reporting `loading` or `waiting: true` before its first `success` is the exception: it backs off from 1 s, doubling to 30 s, so a daemon that `requires` it starts soon after it becomes ready. Override this with the `trigger` option on `ready`:

```typescript
ready: {
  display: i18n('Sync Progress'),
  trigger: sdk.trigger.cooldownTrigger(30_000),  // fixed 30s interval
  fn: async () => { /* ... */ },
}
```

Available triggers on `sdk.trigger`:

- **`cooldownTrigger(ms)`** — fixed interval between checks, regardless of status. The first check also waits `ms`.
- **`statusTrigger(defaultMs, { success?, loading?, disabled?, starting?, failure? })`** — per-status polling intervals in milliseconds. The first argument is the default interval for any status not explicitly listed. An interval of `Infinity` stops polling once that status is reported.
- **`onceTrigger`** — one check, as soon as the health check starts. Use it for a result that cannot change until `main` restarts, such as one computed from configuration read with `.const()`: re-polling it only repeats the same result, and a failure writes a line to the service log on every poll. Pair it with `gracePeriod: 0`, or the single result is reported as `starting`.

Use a slower trigger for expensive checks (RPC calls during heavy processing) to reduce load on the service:

```typescript
trigger: sdk.trigger.statusTrigger(30_000, {
  starting: 5_000,
  failure: 5_000,
}),
```

## Volume Mounts

User-managed local folders, attached drives and CIFS shares use a separate [Shared Volumes API](shared-volumes.md), with explicit user grants and optional mount outcomes. The declarations below concern package-owned storage and assets.

Every `Mounts` method, and `SubContainer.tryMountSharedVolume`, takes the same options besides the resource it names: `mountpoint`, `subpath`, `readonly`, `type` and `idmap`. Asset mounts take no `readonly`; they are always read-only. Mounts declared `readonly: true` and all asset mounts reject writes with `EROFS`. Copy assets that need modification into a writable volume and mount that copy. `type: 'infer'` detects existing regular files; use `type: 'file'` when the file may need to be created. A file mount follows its source when the file is replaced, including atomic replacements by another service or by the user.

```typescript
sdk.Mounts.of()
  // Mount entire volume (directory)
  .mountVolume({
    volume: sdk.volumes.main,
    subpath: null,
    mountpoint: '/data',
    readonly: false,
  })
  // Mount a specific file from the volume
  .mountVolume({
    volume: sdk.volumes.main,
    subpath: 'config.py',
    mountpoint: '/app/config.py',
    readonly: true,
    type: 'file',
  })
```

> [!WARNING]
> `sdk.Mounts` is an immutable builder. Every `mountVolume` / `mountAssets` / `mountDependency` / `mountSharedVolume` call returns a **new** `Mounts` instance — the original is unchanged. Discarded return values silently drop the mount.
>
> ```typescript
> // BROKEN — conditional mount is lost
> const mounts = sdk.Mounts.of().mountVolume({
>   /* ... */
> })
> if (needsCookie) {
>   mounts.mountDependency({
>     /* ... */
>   }) // ← return value discarded
> }
>
> // CORRECT — reassign each time
> let mounts = sdk.Mounts.of().mountVolume({
>   /* ... */
> })
> if (needsCookie) {
>   mounts = mounts.mountDependency({
>     /* ... */
>   })
> }
> ```
>
> Chained calls (`.mountVolume(...).mountDependency(...)`) are fine — the returned instance flows into the next call. The trap is conditional mutation with the return thrown away. Symptom: the file you expected at the mountpoint isn't there, so a `FileHelper.string(...).read()` returns `null` or a subcontainer read fails.

### Remapping Ownership (`idmap`)

Every `Mounts` builder method, and `tryMountSharedVolume`, takes an optional **`idmap`** — a list of `{ fromId, toId, range? }` entries that remap ownership at the mount boundary, so files stored under one uid/gid appear under the uid/gid your service expects. `fromId` is the id seen on the filesystem, `toId` is the id processes in the container see, and `range` (default `1`) covers that many consecutive ids. The container's own LXC id-mapping is applied automatically — don't include it here. A mapped id takes precedence: with `{ fromId: 0, toId: 1000 }`, files stored as 1000 appear owned by `nobody`. Network (CIFS) shared volumes ignore `idmap`; see [File ownership](shared-volumes.md#file-ownership).

```typescript
sdk.Mounts.of().mountDependency({
  dependencyId: 'lnd',
  volumeId: 'public',
  subpath: 'admin',
  mountpoint: '/mnt/lnd',
  readonly: true,
  idmap: [{ fromId: 0, toId: 1000 }], // credentials LND wrote as uid 0 appear as uid 1000 in the container
})
```

## Writing to Subcontainer Rootfs

For config files that are _generated from code_ on every startup (e.g., a Python settings file built from hostnames and secrets), write directly to the subcontainer's rootfs:

```typescript
import { writeFile } from 'node:fs/promises'

// Write a generated config to subcontainer rootfs
await writeFile(`${await appSub.rootfs}/app/config.py`, generateConfig({ secretKey, allowedHosts }))
```

> [!WARNING]
> A file built as a string is only as safe as its escaping. Never interpolate a user's value between bare quotes (`name = "${v}"`): a quote and a newline in it close the string and add keys of their own. Encode each value for the format — `JSON.stringify(v)` is a valid YAML double-quoted scalar and, with DEL escaped, a valid TOML basic string — and for line-based formats (torrc, nginx) refuse control characters and a trailing `\` in the field's `patterns`. A [file model](file-models.md) serializes for you; prefer one wherever the format has a `FileHelper`.

> [!WARNING]
> If the config file is managed by a FileModel, do NOT read it and write it back to rootfs. Mount it from the volume instead — the file already exists there.

**When to use rootfs vs volume mounts:**

- **Rootfs**: Config files _generated from code_ that don't exist on a volume (e.g., built from hostnames, env vars, or templates)
- **Volume mount (directory)**: Mount a directory that contains the config file alongside other persistent data. The config file is just one of many files in the mounted directory.
- **Volume mount (file)**: Mount a single config file with `type: 'file'` when the config lives on a volume that is otherwise unrelated to the container's filesystem.

## Executing Commands in SubContainers

Use `exec` or `execFail` to run commands in a subcontainer:

| Method       | Behavior on Non-zero Exit                                            |
| ------------ | -------------------------------------------------------------------- |
| `exec()`     | Returns result with `exitCode`, `stdout`, `stderr` -- does NOT throw |
| `execFail()` | Throws an error on non-zero exit code                                |

```typescript
// exec() - manual error handling (good for optional/warning cases)
const result = await appSub.exec(['update-ca-certificates'], { user: 'root' })
if (result.exitCode !== 0) {
  console.warn('Failed to update CA certificates:', result.stderr)
}

// execFail() - throws on error (good for required commands)
// Uses the default user from the Dockerfile (no need to specify { user: '...' })
await appSub.execFail(['myapp', 'check-config'])

// Override user when needed (e.g., run as root)
await appSub.exec(['update-ca-certificates'], { user: 'root' })
```

The `user` option is optional. If omitted, commands run as the default user defined in the Dockerfile (`USER` directive). Only specify `{ user: 'root' }` when you need elevated privileges.

**Use `execFail()` when:**

- The command must succeed for the service to work correctly
- You are in a custom init file (e.g. `seedFiles.ts`) and want installation to fail if setup fails
- You want automatic error propagation

**Use `exec()` when:**

- The command failure is not critical (warnings, optional setup)
- You need to inspect the exit code or output regardless of success/failure
- You want custom error handling logic

### Commands That Run Longer Than 30 Seconds

`exec` and `execFail` take a `timeout` option: how long the SDK waits before it gives up and fails the call. It defaults to **30 s**, so a command that legitimately takes longer — cloning a large repository, importing a database, copying a multi-gigabyte file — fails partway through unless you say otherwise. Pass `null` to wait as long as it takes:

```typescript
// Gives up after 30 s — fine for a command that either answers quickly or is stuck
await appSub.execFail(['update-ca-certificates'], { user: 'root' })

// No limit — takes as long as the database takes
await appSub.execFail(['pg_restore', '-U', user, '-d', database, dumpFile], {
  user: 'postgres',
  timeout: null,
})
```

Opt out whenever the runtime is set by something you cannot bound: the size of the data, the speed of a disk or backup target, or another process you are waiting on. Keep the default for commands that should answer promptly, where the timeout is what stops a wedged container from hanging the service.

> [!NOTE]
> On timeout the SDK sends `SIGKILL` to the process it spawned and reports `timed out after <n>ms and was killed with SIGKILL`; `exec()`'s result carries `timedOutAfter`, set to the limit that elapsed.

## PostgreSQL Sidecar

Many services require a PostgreSQL database. Run it as a sidecar daemon within the same service package.

### Security Model

Use password authentication with localhost-only binding. Auto-generate the password on install and store it in your `store.json` FileModel.

**Password generation** (in `utils.ts`):

```typescript
import { utils } from '@start9labs/start-sdk'

export function getDefaultPgPassword(): string {
  return utils.getDefaultString({ charset: 'a-z,A-Z,0-9', len: 22 })
}
```

**Store schema** (in `fileModels/store.json.ts`):

```typescript
const shape = z.looseObject({
  pgPassword: z.string().catch(''),
  // ...other fields
})
```

**Seed on install** (in `init/seedFiles.ts`):

```typescript
export const seedFiles = sdk.setupOnInit(async (effects, kind) => {
  if (kind !== 'install') return
  await storeJson.merge(effects, {
    pgPassword: getDefaultPgPassword(),
  })
})
```

**Seed on upgrade** (in version migration):

```typescript
// Generate pgPassword for users upgrading from a version that didn't have one
const existing = await storeJson.read(s => s.pgPassword).once()
await storeJson.merge(effects, {
  pgPassword: existing || getDefaultPgPassword(),
})
```

### Daemon Configuration

```typescript
import { sdk } from "./sdk";
import { i18n } from "./i18n";

// Read password from store
const pgPassword = store.pgPassword;

// Define mounts for PostgreSQL data
const pgMounts = sdk.Mounts.of().mountVolume({
  volume: sdk.volumes.main,
  subpath: "postgresql",
  mountpoint: "/var/lib/postgresql",
  readonly: false,
});

// Create subcontainer
const postgresSub = sdk.SubContainer.of(
  effects,
  { imageId: "postgres" },
  pgMounts,
  "postgres",
);

// Add as daemon
.addDaemon('postgres', {
  subcontainer: postgresSub,
  exec: {
    command: sdk.useEntrypoint(['-c', 'listen_addresses=127.0.0.1']),
    env: {
      POSTGRES_PASSWORD: pgPassword,
    },
  },
  ready: {
    display: null, // Internal service, not shown in UI
    fn: async () => {
      const result = await postgresSub.exec([
        'pg_isready', '-q', '-h', '127.0.0.1',
        '-d', 'postgres', '-U', 'postgres',
      ])
      if (result.exitCode !== 0) {
        return {
          result: 'starting',
          message: i18n('Waiting for PostgreSQL to be ready'),
        }
      }
      return {
        result: 'success',
        message: i18n('PostgreSQL is ready'),
      }
    },
  },
  requires: [],
})
```

Key points:

- **`listen_addresses=127.0.0.1`**: Restricts connections to localhost only — no external access
- **`POSTGRES_PASSWORD`**: Auto-generated password, stored in `store.json`
- **`display: null`**: Internal sidecar health checks are typically not shown to the user

### Connection Strings

When the upstream service needs a PostgreSQL connection string, include the password:

```typescript
.addDaemon('app', {
  subcontainer: appSub,
  exec: {
    command: sdk.useEntrypoint(),
    env: {
      // Standard PostgreSQL URI
      DATABASE_URL: `postgresql://postgres:${pgPassword}@127.0.0.1:5432/mydb`,
      // Or .NET-style: `User ID=postgres;Password=${pgPassword};Host=127.0.0.1;Port=5432;Database=mydb`
    },
  },
  requires: ['postgres'],
})
```

> [!NOTE]
> The Docker entrypoint for the official `postgres` image handles initial database creation automatically. You do not need to run `createdb` or `initdb` manually on fresh installs.

### Querying PostgreSQL from Actions

Some actions need to query PostgreSQL directly (e.g., resetting a user password). Read the password from the store:

```typescript
import { Client } from 'pg'

const pgPassword = (await storeJson.read(s => s.pgPassword).once()) || ''

const client = new Client({
  user: 'postgres',
  password: pgPassword,
  host: '127.0.0.1',
  database: 'mydb',
  port: 5432,
})

try {
  await client.connect()
  await client.query(`UPDATE "Users" SET "PasswordHash"=$1 WHERE "Id"=$2`, [hash, userId])
} finally {
  await client.end()
}
```

> [!WARNING]
> When interpolating values into raw SQL strings (e.g., for `psql -c`), always escape single quotes to prevent SQL injection:
>
> ```typescript
> function sqlLiteral(value: string): string {
>   return `'${value.replace(/'/g, "''")}'`
> }
>
> // Use in psql commands
> await sub.execFail(['psql', '-c', `ALTER USER myuser PASSWORD ${sqlLiteral(password)}`], { user: 'postgres' })
> ```
>
> Prefer parameterized queries (the `$1` syntax above) whenever possible — they handle escaping automatically.

## Config File Generation

A common pattern is to define a helper function that generates a config file string from your service's configuration values:

```typescript
function generateConfig(config: { secretKey: string; allowedHosts: string[] }): string {
  const hostsList = config.allowedHosts.map(h => `'${h}'`).join(', ')

  return `
SECRET_KEY = '${config.secretKey}'
ALLOWED_HOSTS = [${hostsList}]
DATABASE = '/data/db.sqlite3'
`
}
```
