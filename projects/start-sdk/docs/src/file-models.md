# File Models

File Models represent configuration files as TypeScript definitions using [zod](https://zod.dev/) schemas. They provide type safety, runtime validation, and automatic enforcement of defaults and hardcoded values throughout your codebase.

## Supported Formats

File Models support automatic parsing and serialization for:

- `.json`
- `.yaml` / `.yml`
- `.toml`
- `.xml`
- `.ini`
- `.env`

Custom parser/serializer support is available for non-standard formats via `FileHelper.raw()`.

> [!WARNING]
> `FileHelper.ini` writes through the npm `ini` package, which JSON-quotes any value containing `=` or starting with `[`, and backslash-escapes `;` and `#`. If the daemon reads values without unquoting them, use `FileHelper.raw()` with a writer that emits them verbatim, as [monerod](https://github.com/Start9-Community/monerod-startos) does in `startos/fileModels/monero.conf.ts`, and migrate the file a released version already wrote ([Parser / Separator Transitions Can Wipe Data](#parser--separator-transitions-can-wipe-data)).

## Core Principle: Lean on File Models

File models are not just type definitions — they are your **primary tool for enforcing runtime correctness**. The zod schema is both the shape definition _and_ the source of truth for default values. Every key should have a `.catch()` so that:

- Missing keys are filled with defaults automatically
- Invalid values are corrected on the next `merge()`
- Files can be seeded with `merge(effects, {})` on first install — no separate default object needed
- Hardcoded values (ports, paths, auth modes) are enforced on every read

When done correctly, the shape itself eliminates the need for separate default constants, defensive checks, and manual file initialization.

## Creating a File Model

### store.json.ts (Common Pattern)

`store.json` holds StartOS-side state that the upstream service's own configuration has no place for — a generated database password, a secret key, a backend the user selected, a flag an action toggles. Where the service does read a config file of its own, model that file directly instead: see [Prefer Direct FileModel Over store.json](#prefer-direct-filemodel-over-storejson--environment-variables).

**It belongs on a volume of its own, named `startos`, that no subcontainer mounts.** Nothing inside the container reads it, and keeping it off the data volume keeps package-generated credentials out of a directory the application can read.

```typescript
import { FileHelper, z } from '@start9labs/start-sdk'
import { sdk } from '../sdk'

const shape = z.looseObject({
  adminPassword: z.string().optional().catch(undefined),
  secretKey: z.string().optional().catch(undefined),
  someNumber: z.number().catch(0),
  someFlag: z.boolean().catch(false),
})

export const storeJson = FileHelper.json({ base: sdk.volumes.startos, subpath: 'store.json' }, shape)
```

- **Declare the volume** in the manifest — `volumes: ['main', 'startos']` — and give it no mountpoint.
- **Back it up.** `sdk.Backups.ofVolumes('main', 'startos')`. Restoring the data volume alone brings back an install whose generated secrets are gone; where one of them is an encryption key, the restored data is unreadable.

### YAML Configuration

```typescript
import { FileHelper, z } from '@start9labs/start-sdk'
import { sdk } from '../sdk'

const serverSchema = z.looseObject({
  host: z.string().catch('localhost'),
  port: z.number().catch(8080),
})

const shape = z.looseObject({
  server: serverSchema.catch(() => serverSchema.parse({})),
  features: z.array(z.string()).catch([]),
})

export const configYaml = FileHelper.yaml({ base: sdk.volumes.main, subpath: 'config.yaml' }, shape)
```

### TOML Configuration

```typescript
import { FileHelper, z } from '@start9labs/start-sdk'
import { sdk } from '../sdk'

const shape = z.looseObject({
  api_bind: z.literal('::').catch('::'),
  api_port: z.literal(9814).catch(9814),
  debug: z.literal(false).catch(false),
  subscription_slots: z.literal(10_000).catch(10_000),
})

export const configToml = FileHelper.toml({ base: sdk.volumes.main, subpath: 'config.toml' }, shape)
```

An integer beyond `Number.MAX_SAFE_INTEGER` parses as a `bigint` and is written back exactly. `z.number()` rejects it, so its `.catch()` default replaces the value; model such a key with `z.bigint()`, or `z.union([z.number(), z.bigint()])` when it can hold either.

### XML Configuration

XML support includes options for controlling array detection during parsing:

```typescript
import { FileHelper, z } from '@start9labs/start-sdk'
import { sdk } from '../sdk'

const knownProxiesSchema = z.looseObject({
  // 10.0.3.1 is the OS bridge gateway — the reverse proxy this container should
  // trust. It is the OS's own fixed address (see Service-to-Service Networking),
  // not a dependency dial, so the literal is correct here.
  string: z.literal('10.0.3.1').array().catch(['10.0.3.1']),
})

const networkConfigSchema = z.looseObject({
  KnownProxies: knownProxiesSchema.catch(() => knownProxiesSchema.parse({})),
})

const shape = z.looseObject({
  NetworkConfiguration: networkConfigSchema.catch(() => networkConfigSchema.parse({})),
})

export const networkXml = FileHelper.xml({ base: sdk.volumes.config, subpath: 'network.xml' }, shape, {
  parser: {
    // Tell the XML parser which element names should always be treated as arrays
    isArray: name => name === 'string',
  },
})
```

## Reading File Models

### Reading Methods

| Method                                  | Purpose                                                |
| --------------------------------------- | ------------------------------------------------------ |
| `.once()`                               | Read once, no reactivity                               |
| `.const(effects)`                       | Read and re-run the enclosing context if value changes |
| `.onChange(effects, callback)`          | Register a callback for value changes                  |
| `.watch(effects, signal?)`              | Create an async iterator of new values                 |
| `.waitFor(effects, predicate, signal?)` | Block until the value satisfies a predicate            |

> [!NOTE]
> All read methods return `null` if the file doesn't exist. Do NOT use try-catch for missing files.

The enclosing context is whichever handler made the read — `setupMain`, where a re-run rebuilds the daemon spec and restarts the daemons whose spec changed, or a `setupOnInit` handler, where it re-invokes that handler alone ([Init Handlers Are Reactive](./init.md#init-handlers-are-reactive)). The examples below say "daemon restarts" because they are written from `setupMain`; the mechanism is the same in both.

### Use the Map Function

When reading file models, **always use the map function** to extract only the fields you need. This is critical for two reasons:

1. **Avoids unnecessary restarts**: With `.const(effects)`, the daemon only restarts when the _mapped_ value changes, not when _any_ field in the file changes.
2. **Avoids unnecessary callbacks**: With `.onChange(effects)` or `.watch(effects)`, your callback only fires when the specific field you care about changes.

```typescript
// BAD: daemon restarts when ANY field changes, even unrelated ones
const store = await storeJson.read().const(effects)
const secretKey = store?.secretKey

// GOOD: daemon only restarts when secretKey changes
const secretKey = await storeJson.read(s => s.secretKey).const(effects)
```

> [!WARNING]
> Never use an identity mapper like `.read((s) => s)`. Either omit the mapper to get the full object (`.read()`) or use it to extract a specific field (`.read((s) => s.someField)`).

### Examples

```typescript
// One-time read (no restart on change) - returns null if file doesn't exist
const store = await storeJson.read().once()

// Handle missing file with nullish coalescing
const keys = (await authorizedKeysFile.read().once()) ?? []

// Reactive read of a specific field - daemon only restarts if secretKey changes
const secretKey = await storeJson.read(s => s.secretKey).const(effects)

// Read nested values
const serverHost = await configYaml.read(c => c.server.host).once()

// Wait until a condition is met (blocks until predicate returns true)
const syncedStore = await storeJson.read(s => s.fullySynced).waitFor(effects, synced => synced === true)

// Give up after a minute; the signal stops the wait (it rejects with AbortedError)
const syncedInTime = await storeJson.read(s => s.fullySynced).waitFor(effects, synced => synced === true, AbortSignal.timeout(60_000))
```

The signal also cancels waits for a file or its parent directory to be created.

## Writing File Models

### Prefer `merge()` Over `write()`

Use `merge()` for almost all writes. It has two major advantages:

1. **Preserves unknown keys**: `merge()` only updates the fields you specify, leaving everything else intact — including keys that the upstream service uses but your file model doesn't define. `write()` replaces the entire file with exactly the data you pass: a key you leave out is gone, and a key you pass survives whether or not your schema names it — so reading a file with `read()` and writing the result back strips nothing. See [Unknown Key Preservation](#unknown-key-preservation) for details, and for how to delete a stale key.
2. **Defaults come from the schema**: When every key in your zod schema has a `.catch()`, the schema _is_ the default. You can seed a file on first install with `merge(effects, {})` — the `.catch()` values fill in every missing field. No need to define a separate defaults object and pass it to `write()`.

```typescript
// Seed a file on first install — .catch() defaults fill everything in
await configToml.merge(effects, {})

// Update specific fields, preserve everything else
await storeJson.merge(effects, { someFlag: false })

// Update nested fields
await configYaml.merge(effects, { server: { port: 9090 } })
```

`merge()` preserves object keys omitted from a patch. To replace a whole sub-object or delete an entry from a typed record, use [`update()`](#changing-the-current-value).

Only use `write()` when you intentionally want to replace the entire file — for example, when generating a file from scratch during a migration:

```typescript
// write() replaces the entire file — use only when that's the intent
await storeJson.write(effects, {
  adminPassword: generatedPassword,
  secretKey: generatedKey,
  smtp: { selection: 'disabled', value: {} },
})
```

### Changing the Current Value

Use `update()` when the next value is built from the current one, and whenever `merge()` would deep-merge into something you mean to replace or remove: switching between object shapes (such as the SMTP selection's disabled, system and custom variants), replacing a whole sub-object, toggling a value, or deleting an entry from a typed record. `merge()` preserves object fields omitted from its patch, so switching variants with it leaves the old variant's fields, such as a custom SMTP password, on disk.

```typescript
// Toggle a value
await configToml.update(effects, current => (current === null ? null : { ...current, allow_registration: !current.allow_registration }))

// Replace a sub-object whole, keeping the rest of the file
await storeJson.update(effects, current => current && { ...current, smtp: input.smtp })
```

The callback receives the same validated value as `read().once()`. Return a complete replacement or `null` to skip writing. An unchanged serialized value also skips writing. The callback may be asynchronous. Reads inside it remain reentrant; calling `write()`, `merge()`, or `update()` on the same file, including through a symlink alias, throws immediately.

The callback has five seconds to return, and file access it starts on other files counts against the same deadline. On timeout, `update()` rejects and releases the lock; the callback cannot commit its return value or start further SDK file operations. Keep callbacks short: an in-process timer cannot interrupt synchronous code that blocks Node's event loop or undo side effects performed directly by the callback.

`write()`, `merge()`, and `update()` hold a cross-process advisory lock on each target, so other SDK runtimes writing the same file through a mounted directory wait their turn. A writer waits up to ten seconds for the lock, then rejects; a service that holds its own `flock` on the file for longer blocks every SDK write to it. `merge()` and `update()` hold it through the entire read-modify-write. The lock is taken on the file itself; creating a missing file locks a hidden `.<name>.tmp` temp file that is renamed into place. A write interrupted by a crash or power loss can leave a hidden `.<name>.<random>.tmp` file beside the target; the first write to that file after the service restarts removes it. An interrupted create leaves `.<name>.tmp`, which the next create reuses.

Writes replace the file atomically, preserving its owner, access ACL, permissions, and extended attributes. New files inherit their directory's default ACL. Own-volume file mounts follow replacement while their subcontainer is alive, and commands synchronize these mounts before launching. Reads, writes, and commands reject when their mount cannot be refreshed. A write may have replaced the source before refresh fails; rejection does not imply that the file is unchanged. A deleted source leaves the mount on its last file. A target that is itself a bind mount is written in place. Existing open descriptors retain the previous inode; applications must reopen the pathname to read the replacement.

### What an Empty `merge()` Does

Every `merge()` — including `merge(effects, {})` — reads the file, parses it through your schema, deep-merges the patch over the parsed value, re-serializes, and writes only if the result differs from what was on disk. With an empty patch, against a file that already exists:

| Existing content        | Result                                                                                                                                   |
| ----------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| Key present and valid   | Untouched                                                                                                                                |
| Key missing             | Filled from its `.catch()` default                                                                                                       |
| Key present but invalid | **Replaced** by its `.catch()` default — this is the self-healing                                                                        |
| Key outside the schema  | Preserved (see [Unknown Key Preservation](#unknown-key-preservation))                                                                    |
| Comments, formatting    | **Not preserved** — the file is re-serialized from the parsed value                                                                      |
| File that doesn't parse | **Rebuilt** from the `.catch()` defaults after a copy is saved beside it as `<file>.unparseable-<timestamp>`, with a warning in the logs |

So `merge(effects, {})` is safe to call on every init: it seeds a fresh file, repairs a corrupted one, and does nothing to a file that already round-trips cleanly. The parse is why [every key needs `.catch()`](#every-key-should-have-catch) — a value the schema can't repair makes `merge()` throw rather than heal.

> [!WARNING]
> An empty merge is **not** a way to clean, strip, or regenerate a config. It never removes a key you didn't name — pass the key explicitly as `undefined` for that. And because it re-serializes, the first empty merge against a hand-written or upstream-generated `.toml`/`.yaml` **discards its comments**.

### Exporting Defaults from File Models

When a default value from the file model is also needed elsewhere (e.g., as a placeholder or default in an action's input spec), define the value as a constant in the file model, use it in the schema, and export it:

```typescript
// fileModels/config.toml.ts
import { FileHelper, z } from '@start9labs/start-sdk'
import { sdk } from '../sdk'

export const defaultMaxUpload = '50M'

const shape = z.looseObject({
  max_upload_size: z.string().catch(defaultMaxUpload),
  allow_registration: z.boolean().catch(false),
})

export const configToml = FileHelper.toml({ base: sdk.volumes.main, subpath: 'config.toml' }, shape)
```

```typescript
// actions/config.ts
import { defaultMaxUpload } from '../fileModels/config.toml'

const inputSpec = InputSpec.of({
  max_upload_size: Value.text({
    name: i18n('Max Upload Size'),
    default: defaultMaxUpload,
    // ...
  }),
})
```

This keeps the default defined in exactly one place.

## Schema Design

### Every Key Should Have `.catch()`

Give every key a `.catch()` default. This makes your file model self-healing — invalid or missing values are automatically corrected, and `merge(effects, {})` works for initialization.

```typescript
const shape = z.looseObject({
  host: z.string().catch('localhost'),
  port: z.number().catch(8080),
  debug: z.boolean().catch(false),
  tags: z.array(z.string()).catch([]),
  apiKey: z.string().optional().catch(undefined),
})
```

### Nested Objects Must Also Have `.catch()`

`.catch()` does **not** cascade to child objects. When a parent key is missing entirely (e.g., parsing `{}`), validation fails at the parent level _before_ any inner defaults can apply.

**The problem:**

```typescript
// BROKEN: inner .catch() values never fire when "server" is missing
const shape = z.looseObject({
  server: z.looseObject({
    host: z.string().catch('localhost'),
    port: z.number().catch(8080),
  }),
})

shape.parse({})
// => ZodError: "server" expected object, received undefined
```

**The fix:** Extract child schemas into variables and use `.catch(() => childSchema.parse({}))`:

```typescript
const serverSchema = z.looseObject({
  host: z.string().catch('localhost'),
  port: z.number().catch(8080),
})

const shape = z.looseObject({
  server: serverSchema.catch(() => serverSchema.parse({})),
})

shape.parse({})
// => { server: { host: 'localhost', port: 8080 } }
```

The `.catch()` callback delegates back to the child schema, so defaults are defined in exactly one place. Extracting child schemas into variables keeps the code DRY — the shape and its defaults are the same thing.

> [!NOTE]
> This pattern only works when **all** inner fields have `.catch()` defaults. If a nested object has required fields without defaults (e.g., a password that must be generated at init time), seed the file with complete data using `write()` instead of relying on `merge(effects, {})`.

### Deep Nesting

When a schema has multiple levels of nesting, extract each level into its own variable. This keeps the top-level shape readable and ensures `.catch()` works at every depth:

```typescript
import { FileHelper, z } from '@start9labs/start-sdk'
import { sdk } from '../sdk'

// Level 2: nested object
const dbDefault = { path: '/data/app.db', journal_mode: 'wal' }
const dbShape = z
  .looseObject({
    path: z.literal('/data/app.db').catch(dbDefault.path),
    journal_mode: z.string().catch(dbDefault.journal_mode),
  })
  .catch(dbDefault)

// Level 2: array item
const endpointDefault = { port: 8080, tls: false }
const endpointShape = z
  .looseObject({
    port: z.number().catch(endpointDefault.port),
    tls: z.boolean().catch(endpointDefault.tls),
  })
  .catch(endpointDefault)

// Top level
const shape = z.looseObject({
  database: dbShape,
  endpoints: z.array(endpointShape).catch([endpointDefault]),
  log_level: z.string().catch('info'),
  max_upload_size: z.string().catch('50M'),
})

export const configYaml = FileHelper.yaml({ base: sdk.volumes.main, subpath: 'config.yaml' }, shape)
```

The key technique: define each nested level's default and shape separately, then compose them. Every level has its own `.catch()` so missing or malformed data at any depth resolves to sane defaults.

### Hardcoded Literal Values

For values that should always be a specific literal and never change (e.g., internal ports, paths, auth modes), use `z.literal().catch()`. If the file ends up with a different value (e.g., user edits it manually), it is corrected on the next `merge()`:

```typescript
const shape = z.looseObject({
  // Enforced — always corrected back to these values
  api_bind: z.literal('::').catch('::'),
  api_port: z.literal(9814).catch(9814),
  btc_network: z.literal('mainnet').catch('mainnet'),
  debug: z.literal(false).catch(false),

  // Mutable — can be changed by actions
  subscription_slots: z.number().catch(10_000),
})
```

This pattern is especially useful for upstream config files where you need to lock down certain values while still letting the user configure others through actions.

### Reparse `raw` Through Shape in `formToFile`

When a `FileHelper.ini` uses an `InputSpec`'s `partialValidator` as its validator and exposes the raw file as `raw: Value.hidden(shape)`, `formToFile` must reparse `rawInput` through `shape` before spreading it. Otherwise, the first install seed writes an empty file — the enforced `.catch()` defaults in `shape` never fire, and the daemon starts with upstream defaults instead of the locked-down values.

```typescript
export const shape = z.looseObject({
  'bind-ip': z.literal('::').catch('::'),
  'bind-port': z.literal(8080).catch(8080),
  // ...more enforced + configurable keys
})

export const fullConfigSpec = InputSpec.of({
  raw: Value.hidden(shape),
  // ...user-facing form fields
})

function formToFile(input: T.DeepPartial<typeof fullConfigSpec._TYPE>): Conf {
  const { raw: rawInput, ...rest } = input

  // Reparse through shape so .catch() defaults fire when rawInput is undefined.
  const raw = shape.parse(rawInput ?? {})

  return {
    ...raw,
    // ...form-derived fields
  }
}

export const confFile = FileHelper.ini(
  { base: sdk.volumes.main, subpath: 'my.conf' },
  fullConfigSpec.partialValidator,
  { bracketedArray: false },
  {
    onRead: a => fileToForm(shape.parse(a)),
    onWrite: a => formToFile(a),
  },
)
```

**Why it matters:** `partialValidator` makes every field of `fullConfigSpec` optional — including `raw`. On first install (`confFile.merge(effects, {})` from `seedFiles`), `rawInput` arrives `undefined`, so `...raw` spreads nothing. zod's `.catch()` defaults only fire under `shape.parse()`. Calling `shape.parse(rawInput ?? {})` is what forces them. On subsequent writes, `onRead` has already produced a fully populated conf, so the reparse is idempotent.

**Alternative:** Some packages (`bitcoin-core`, `cln`) hardcode the enforced values in both `shape` (`z.literal(X).catch(X)`) _and_ again inside `formToFile`. That works but duplicates the source of truth — two places to update if a value changes. The reparse keeps `shape` as the single source.

### Unknown Key Preservation

A file model must **preserve** unknown keys, not strip them: upstream config files carry keys your schema doesn't model (auto-generated secrets, internal state, plugin settings), and dropping them breaks the service.

> [!IMPORTANT]
> **Never use `z.object` in a file model. Use `z.looseObject`, at every nesting level.** A `z.object` shape deletes every key it doesn't declare the next time the file is written — by `merge()`, `write()`, or `update()` — with no error and no warning.
>
> The one exception is a file you have **fully** modeled — every key it can ever hold — and will **always** keep fully modeled, so that a key added later by an upstream release, a plugin, or a user's edit lands in your shape before it lands in the file. That is the only case in which deleting unknown keys is what you want. If you are not certain, it is `z.looseObject`.
>
> A `FileHelper.env` model is written differently, because its validator must output `Record<string, string>` and `z.looseObject` types undeclared keys as `unknown`. Use `z.object({ … }).catchall(z.string())`, which keeps every undeclared line just as `z.looseObject` would.

Preserving unknown keys has two consequences:

1. **`merge()` never removes keys you don't mention.** Only keys explicitly passed to `merge()` are updated. Everything else — including keys outside your schema, as long as every level is a `z.looseObject` — passes through untouched.
2. **Stale keys from previous versions persist.** If an earlier version of your package wrote keys that the current version no longer uses, those keys survive across updates. They are not automatically cleaned up by `merge()` or by the zod schema.

To **delete a stale key**, pass it as `undefined` in a `merge()` call:

```typescript
// Remove keys that no longer exist in the current version
await configToml.merge(effects, {
  old_deprecated_key: undefined,
  removed_plugin_setting: undefined,
})
```

A key outside your schema needs no cast:

```typescript
await configToml.merge(effects, { legacy_key: undefined })
```

> [!WARNING]
> This removes a stale key your schema doesn't model. It cannot surgically delete one entry of a _typed_ collection that has a `.catch()` default. `merge({ users: { bob: undefined } })` against `users: z.record(...).catch({})` makes the whole `users` value fail validation, so the `.catch({})` replaces the **entire** record with `{}` — every entry is wiped, not just `bob`. To drop one entry while keeping the rest, rebuild the complete value inside `update()`.

### Arrays Are Replaced, Not Merged

`merge()` recurses into plain **objects** key by key, but it treats **arrays and primitives as atomic values** — whatever you pass replaces what was there. For an array this means no element-wise union, append, or de-duplication: the array in your patch becomes the new value in its entirety.

```typescript
// stored: { friends: ["alice", "bob"] }
await storeJson.merge(effects, { friends: ['alice'] })
// result: { friends: ["alice"] }  — "bob" is dropped, not preserved
```

This produces an asymmetry that is easy to get wrong, because object keys and array elements behave oppositely under the same `merge()` call:

| What you merge                | What happens to what you left out                                                                                                 |
| ----------------------------- | --------------------------------------------------------------------------------------------------------------------------------- |
| An **object** without a key   | The key is **kept** — `merge()` never deletes a key you don't mention (see [Unknown Key Preservation](#unknown-key-preservation)) |
| An **array** without an entry | The entry is **gone** — the whole array is overwritten                                                                            |

So to change one entry of an array, read the current array, edit it in code, and merge the **complete** new array — you cannot add or drop a single element by passing a one-element patch. When you instead need to replace a sub-object or delete an entry from a typed record, use [`update()`](#changing-the-current-value) to keep the rest of the file.

### Using SDK-Provided Schemas

For complex types like SMTP, use the SDK's built-in zod schemas. See [Actions](./actions.md) for the full SMTP configuration walkthrough.

```typescript
import { smtpShape, z } from '@start9labs/start-sdk'

const shape = z.looseObject({
  adminPassword: z.string().optional().catch(undefined),
  smtp: smtpShape,
})
```

### Don't Call `.strip()` on Your Shape

`.strip()` undoes `z.looseObject` (see [Unknown Key Preservation](#unknown-key-preservation)) and will silently destroy user data on the next `merge()` — keys outside your schema get discarded. Use `.strict()` only if you have a specific reason to reject unknowns.

## Migration Gotchas

### Parser / Separator Transitions Can Wipe Data

If you change a FileHelper's parser or separator on an already-released package — e.g. switching from `FileHelper.ini` (npm `ini`, `=` separator) to `FileHelper.raw` with a custom parser that uses `: ` — existing on-disk files may silently decay under the new code. The old format isn't recognized, every section parses as `{}`, zod `.catch()` defaults fill in, and the defaulted object is stringified back in the new format. Real user data (passwords, custom settings) gets quietly replaced with defaults.

`.catch()` defaults are great for new installs but mask exactly this class of error — there is no parse failure to observe.

Before shipping a parser change:

- Verify the new parser actually reads what the **old** code and the upstream service wrote. If not, plan a one-shot migration that rewrites the file in the new format as part of the version upgrade.
- When diagnosing a "field silently became empty / default" bug after an update, check git history for parser, separator, or FileHelper implementation changes on the affected file model.

## Design Guidelines

### Prefer Direct FileModel Over store.json + Environment Variables

When an upstream service reads a config file (TOML, YAML, JSON, XML, etc.), model that file directly with `FileHelper` rather than storing values in `store.json` and passing them as environment variables. A direct FileModel provides:

- **Two-way binding**: Actions can read and write the upstream config file directly.
- **Simpler main.ts**: Mount the config file from the volume into the subcontainer. No need to read and regenerate it.
- **Easy user configuration**: Exposing config options via Actions is as simple as `configToml.merge(effects, { key: newValue })`.

Use `store.json` only for internal package state that has no upstream config file equivalent (e.g., a generated PostgreSQL password that the upstream service doesn't read from its own config file) — on [its own `startos` volume](#storejsonts-common-pattern), not the data volume.

```typescript
// GOOD: Model the upstream config directly
export const configToml = FileHelper.toml({ base: sdk.volumes['my-data'], subpath: 'config.toml' }, shape)

// In main.ts, mount the volume so the config file is accessible in the subcontainer.
const appSub = sdk.SubContainer.of(
  effects,
  { imageId: 'my-app' },
  sdk.Mounts.of().mountVolume({
    volume: sdk.volumes['my-data'],
    subpath: 'config.toml',
    mountpoint: '/etc/my-app/config.toml',
    readonly: false,
    type: 'file',
  }),
  'my-app-sub',
)

// Reactive read triggers daemon restart when config changes (e.g. via actions)
await configToml.read(c => c.some_mutable_setting).const(effects)

// In an action, toggle a setting directly
await configToml.update(effects, current => (current === null ? null : { ...current, allow_registration: !current.allow_registration }))
```

> [!WARNING]
> Do NOT read a FileModel in main.ts and then write it back to the subcontainer rootfs. The file already lives on the volume — just mount it.
