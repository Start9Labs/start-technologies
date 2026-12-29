# Actions

Actions are user-triggered operations that appear in the StartOS UI for your service. They can display information, accept user input, modify configuration, and more.

## Action Without Input

The simplest action type does its work and returns a result to display. The canonical "set admin password" action generates a random password, writes it to the store, and returns the new credential — the same action serves first-set (surfaced by a critical task on install) and later rotation:

```typescript
import { utils } from '@start9labs/start-sdk'
import { i18n } from '../i18n'
import { sdk } from '../sdk'
import { storeJson } from '../fileModels/store.json'

export const setAdminPassword = sdk.Action.withoutInput(
  // ID
  'set-admin-password',

  // Metadata
  async ({ effects }) => ({
    name: i18n('Set Admin Password'),
    description: i18n('Generate a new random password for the admin account. Replaces any existing password.'),
    // A no-input action runs on click unless `warning` is set; then the UI confirms first.
    warning: (await storeJson.read(s => s.adminPassword).const(effects)) ? i18n('Replaces the current admin password.') : null,
    allowedStatuses: 'any', // 'any', 'only-running', 'only-stopped'
    group: null,
    visibility: 'enabled', // 'enabled', 'disabled', 'hidden'
    access: 'user', // 'public' | 'dependent' | 'user' — who may invoke directly via effects.action.run (default 'user')
  }),

  // Handler
  async ({ effects }) => {
    const adminPassword = utils.getDefaultString({
      charset: 'a-z,A-Z,0-9',
      len: 32,
    })
    await storeJson.merge(effects, { adminPassword })

    return {
      version: '1',
      title: i18n('Login Credentials'),
      message: i18n('Use these credentials to sign in.'),
      result: {
        type: 'group',
        value: [
          {
            type: 'single',
            name: i18n('Username'),
            description: null,
            value: 'admin',
            masked: false,
            copyable: true,
            qr: false,
            launchable: false,
          },
          {
            type: 'single',
            name: i18n('Password'),
            description: null,
            value: adminPassword,
            masked: true,
            copyable: true,
            qr: false,
            launchable: false,
          },
        ],
      },
    }
  },
)
```

The action is paired with a `setupOnInit` watcher that surfaces a critical task when no password is stored — generation, storage, and display all live in this one handler, so first-set and rotation share a single code path. See [Prompt User to Create Admin Credentials](./recipe-admin-credentials.md).

### Controlling Access

The optional **`access`** field on the metadata controls who may invoke the action **directly**, with `sdk.action.run` (see [Running Another Service's Action](#running-another-services-action)):

- `'user'` (default) — only the user; another service must request it through a task (`effects.action.createTask(...)`).
- `'dependent'` — only services that declare this package as a current dependency.
- `'public'` — any installed package.

`access` is independent of `visibility` (whether the action is shown/enabled) and `allowedStatuses` (which run states permit it); a direct cross-package run is rejected if `access` denies the caller.

### Knowing Who Is Calling

`access` decides _whether_ another service may run the action. **`caller`** tells the action _which_ service is running it, so it can decide what that service is allowed to touch. The `run` handler, the prefill function, and an input spec written as a function each receive it:

- a package id — the service that reached the action through `effects.action.run` or `effects.action.getInput`. A service that runs one of its own actions that way sees its own id.
- `null` — the user ran it, or StartOS is reading the form to evaluate a task.

StartOS supplies `caller`; the calling service cannot set or forge it. **Take identity from `caller`, never from the input.** An action that lets a service register something against "its own" host must not accept a package id as a field — any service allowed to call it could name another:

```typescript
export const registerEndpoint = sdk.Action.withInput(
  'register-endpoint',
  async () => ({
    name: i18n('Register Endpoint'),
    description: i18n('Register a host of the calling service'),
    warning: null,
    allowedStatuses: 'any',
    group: null,
    visibility: 'hidden',
    access: 'dependent',
  }),
  InputSpec.of({ hostId: Value.text({ name: 'Host', required: true, default: null }) }),
  async () => null,
  async ({ effects, input, caller }) => {
    if (caller === null) throw new Error('Only a service can register an endpoint')
    // `caller` is who asked; `input.hostId` is which of its hosts.
    await register(effects, { packageId: caller, hostId: input.hostId })
  },
)
```

### Running Another Service's Action

`sdk.action.run` runs one of this service's own actions, or another service's that its `access` admits. An action that takes input is run the way the user runs it: its form is opened first, and the input is checked against that form. So `input` is a function. It receives the opened form — its `spec`, and the `value` the action's prefill function supplied — and returns the input to submit. `prefill` seeds the form, including the values its dynamic fields are computed from.

```typescript
await sdk.action.run({
  effects,
  packageId: 'directory',
  actionId: 'register-endpoint',
  input: ({ value }) => ({ ...value, hostId: 'api' }),
})
```

An action without input takes no `input`, and runs without a form. The target pairs a form with its submission by event ID. `sdk.action.run` reuses the caller's event ID when present, so run one input action at a time from an action handler. Without a caller event ID, each call gets its own ID. Use `sdk.action.run` to pair an input action's form and submission from init or main.

## Registering Actions

All actions must be registered in `actions/index.ts`:

```typescript
import { sdk } from '../sdk'
import { setAdminPassword } from './setAdminPassword'

export const actions = sdk.Actions.of().addAction(setAdminPassword)
```

## Result Types

Actions return structured results that the StartOS UI renders for the user.

`message` is prose shown under the title. It is rendered as **Markdown** — headings, lists, tables, code blocks, emphasis and links all work — and a single newline is kept as a line break, so text written as plain lines arrives as plain lines. Guidance and next steps go here.

```typescript
return {
  version: '1',
  title: 'Diagnostics',
  message: `### Checks

- database: **ok**
- search index: **rebuilding**

Restart the service once the rebuild finishes.`,
  result: null,
}
```

`result` holds the values the user acts on — copies, scans, or saves. It takes one of four types:

| `type`      | Renders as                                                         | Takes                                             |
| ----------- | ------------------------------------------------------------------ | ------------------------------------------------- |
| `single`    | a one-line field                                                   | `value`, `copyable`, `qr`, `masked`, `launchable` |
| `multiline` | a read-only monospace box that keeps its line breaks               | `value`, `copyable`, `qr`, `masked`, `filename`   |
| `file`      | a download button for a file in a service volume                   | `value`, the prepared download ID; `delete`       |
| `group`     | an accordion of named members, each of which is any of these types | `value`, the array of members                     |

A newline in a `single` value is not rendered — the browser strips it from the field — so anything with its own line structure is a `multiline` value. `filename` is what separates "here is some text" from "here is a file": set it and the value is also offered as a download under that name; set it to `null` for no download button.

### Single Value

```typescript
result: {
  type: 'single',
  value: 'abc123',
  masked: true,
  copyable: true,
  qr: false,
  launchable: false,
}
```

Every field is required: set `copyable`, `qr`, `masked` and `launchable` to
`true` or `false`. `launchable` puts an open-in-new-tab button beside the value, so a
result that hands the user a link — an authorization URL, an admin panel — can
be clicked straight through:

```typescript
result: {
  type: 'single',
  value: 'https://btcpay.example.com/api-keys/authorize?permissions=btcpay.store.cancreateinvoice',
  copyable: true,
  qr: false,
  masked: false,
  launchable: true,
}
```

The value must be an `http(s)` URL for the button to go anywhere.

### Multi-line Value

```typescript
result: {
  type: 'multiline',
  value: report,
  copyable: true,
  qr: false,
  masked: false,
  filename: 'vikunja-doctor.txt',
}
```

### File Download

Use `prepareDownload` for a file already in a service volume. It streams the file without loading it into the action result or the browser's JavaScript memory:

```typescript
const id = await sdk.prepareDownload(effects, {
  volume: 'main',
  path: 'reports/diagnostics.zip',
  mime: 'application/zip',
  filename: 'diagnostics.zip',
})
return {
  version: '1',
  title: i18n('Diagnostics'),
  message: null,
  result: { type: 'file', value: id, delete: true },
}
```

`mime` defaults to `application/octet-stream`; `filename` defaults to the path's last component. A File result also works inside a group. `delete: true` removes the prepared file after delivery to the HTTP stack, a failed or cancelled transfer, or expiry without a download. It does not prove the browser saved the file. Use a unique export path and keep it stable until cleanup; conditional deletion is not atomic against concurrent renames. `delete: false` leaves the file in the service volume.

Deletion starts being owned by StartOS when the action returns the File result. If the action fails before returning it, the service still owns the file. Download IDs are one-shot bearer capabilities: keep them private. They expire after 30 minutes without a request, and an active transfer times out after one hour. Downloads do not support resuming or range requests; run the action again for another download.

Volume paths are relative, require an existing parent directory, and must not contain symlinks or parent traversal. Transfers accept regular files only.

### Group of Values

A member carries a `name` and a `description` (`null` for none) on top of whatever its own type takes:

```typescript
result: {
  type: 'group',
  value: [
    { type: 'single', name: 'Username', description: null, value: 'admin', masked: false, copyable: true, qr: false, launchable: false },
    { type: 'single', name: 'Password', description: null, value: 'secret', masked: true, copyable: true, qr: false, launchable: false },
    { type: 'multiline', name: 'Device Config', description: null, value: config, masked: true, copyable: true, qr: true, filename: 'start-tunnel.conf' },
  ],
}
```

## Tasks

Actions can be surfaced to users as tasks — notifications that prompt them to run a specific action at the right time. See [Tasks](./tasks.md) for details.

## Implementation Examples

### Auto-Generate Passwords

The standard shape for password actions: the handler generates the password with `utils.getDefaultString({ charset, len })`, writes it where the service reads it from, and returns it as a masked, copyable result. Server-side generation produces strong passwords and means the same action covers first-set and rotation. The primary example above (`setAdminPassword`) is the canonical shape — see also the [Reset a Password](./recipe-reset-password.md) recipe for variants that apply the new password through the upstream service's CLI or API.

### Registration-Gated Services

Some services require that "registrations" or "signups" be enabled for users to create accounts. This creates a security tension: the service must be open for the admin to register, but should be locked down after.

The recommended pattern:

1. **Start with registrations enabled** in the initial config.
2. **Create an important task** in `setupOnInit` advising the user to disable registrations after creating their admin account.
3. **Provide a toggle action** that reads the current registration state, flips it, and writes back.

```typescript
// In init/taskDisableRegistrations.ts
export const taskDisableRegistrations = sdk.setupOnInit(async (effects, kind) => {
  if (kind !== 'install') return
  await sdk.action.createOwnTask(effects, toggleRegistrations, 'important', {
    reason: 'After creating your admin account, disable registrations to prevent unauthorized signups.',
  })
})

// In actions/toggleRegistrations.ts
import { configToml } from '../fileModels/config.toml'

export const toggleRegistrations = sdk.Action.withoutInput(
  'toggle-registrations',
  async ({ effects }) => {
    const allowed = await configToml.read(c => c.allow_registration).const(effects)
    return {
      name: allowed ? i18n('Disable Registrations') : i18n('Enable Registrations'),
      description: allowed ? i18n('Registrations are currently enabled. Run this action to disable them.') : i18n('Registrations are currently disabled. Run this action to enable them.'),
      warning: allowed ? i18n('New accounts can no longer be created. Existing accounts are unaffected.') : i18n('Anyone with your URL will be able to create an account.'),
      allowedStatuses: 'any',
      group: null,
      visibility: 'enabled',
    }
  },
  async ({ effects }) => {
    const allowed = await configToml.read(c => c.allow_registration).const(effects)
    await configToml.merge(effects, { allow_registration: !allowed })
  },
)
```

## Action With Input

For actions that accept user input, use `sdk.Action.withInput()` with an `InputSpec` form, a prefill function, and a handler:

```typescript
import { sdk } from '../sdk'
import { configFile } from '../fileModels/config'
import { i18n } from '../i18n'
const { InputSpec, Value } = sdk

const inputSpec = InputSpec.of({
  timeout: Value.number({
    name: i18n('Session Timeout'),
    description: i18n('How long before idle sessions expire'),
    required: false,
    default: 30,
    min: 1,
    max: 1440,
    step: 1,
    integer: true,
    units: 'minutes',
  }),
})

export const configure = sdk.Action.withInput(
  'configure',
  {
    name: i18n('Configure'),
    description: i18n('Adjust service settings'),
    warning: null,
    allowedStatuses: 'any',
    group: null,
    visibility: 'enabled',
  },
  inputSpec,
  // Prefill form with current values
  async ({ effects }) => {
    const current = await configFile.read(c => c.timeout).once()
    return { timeout: current }
  },
  // Handler — write new values
  async ({ effects, input }) => {
    await configFile.merge(effects, { timeout: input.timeout })
  },
)
```

The five arguments to `withInput` are: action ID, metadata (static object or async function), input spec, prefill function, and handler.

### File Upload

Prepare the destination while building the form, then pass its ID to `Value.file`:

```typescript
import { types as T } from '@start9labs/start-sdk'

const inputSpec = async ({ effects }: { effects: T.Effects }) =>
  InputSpec.of({
    certificate: Value.file({
      name: i18n('Certificate'),
      uploadId: await sdk.prepareUpload(effects, {
        volume: 'main',
        path: 'certificates/import.pem',
        maxSize: 1024 * 1024,
        mode: 0o600,
        uid: 1000,
        gid: 1000,
      }),
      extensions: ['.pem', '.crt'],
      required: false,
    }),
  })
```

`required: false` gives the handler `null` when no file is selected; `required: true` requires a file. `Value.dynamicFile` accepts the same options. Each selected file needs its own prepared ID; a repeatable list cannot upload multiple files through one ID.

`maxSize` belongs to `prepareUpload` and is an inclusive byte limit, enforced against both a declared length and the actual received stream. Omit it for no byte limit; `0` permits only an empty file. The File field reads that prepared limit for its picker and validation.

`extensions` belongs to `Value.file`, not the upload effect. It filters the uploaded filename case-insensitively, including compound suffixes such as `.tar.gz`; `[]` permits any filename. It does not inspect the contents or establish a MIME type.

After submission, per-file upload progress replaces the form. Once all uploads finish, the dialog closes and the standard action spinner appears while the handler runs. The handler receives OS-authored metadata, not a browser `File`:

```typescript
input.certificate // null, or:
// {
//   name: 'uploaded-name.pem',
//   path: 'certificates/import.pem',
//   mime: 'application/x-pem-file',
//   commitment: { hash: '<base64 BLAKE3 digest>', size: 1234 },
// }
```

The file is already at the prepared volume path when the handler receives this value. For a file target, StartOS uses the exact name in `path`, regardless of the uploaded name. If `path` is an existing directory, StartOS places the file inside it using the uploaded basename: `path: 'certificates'` and name `uploaded-name.pem` produce metadata path `certificates/uploaded-name.pem`. Use `'.'` for the volume root. The uploaded name and MIME type are untrusted hints; StartOS computes the byte count and content commitment. File input validation resolves the prepared ID with the host, rejecting forged metadata, another form's ID, and unfinished or expired uploads.

Uploads atomically replace an existing destination only after the complete file is written and synced. A failed upload leaves the previous file intact. Parents must already exist; paths are volume-relative and cannot contain symlinks or parent traversal. Keep the selected directory or file parent stable during upload and coordinate service writers around the destination. Omitted permissions default to mode `0600`, UID `0`, GID `0`; ownership uses the IDs visible to the service. A successfully installed upload remains service-owned even if the action later fails or is cancelled.

Prepared IDs expire after 30 minutes, and an active upload times out after one hour. Completed upload receipts remain available for 90 minutes after installation, allowing sibling uploads to finish before action validation. On an upload error, the UI obtains a fresh form and preserves the selected files for another submission. Action failures show the standard error alert without reopening the form. Custom clients submit the prepared ID string (or `null`) as the field value after POSTing the bytes to `/rest/rpc/<id>`, with a percent-encoded `X-File-Name` header and optional `Content-Type`. IDs are one-shot bearer capabilities, not reusable upload URLs.

### Validating Input

`InputSpec` builds a Zod validator that the SDK runs before calling your handler. Rely on that validator for field types, required values, numeric bounds and integer constraints, and text patterns rather than repeating those checks in the handler.

A text field's `patterns` are checked before your handler runs, on **every** path into the action — the form, `start-cli package action run`, and a direct RPC call alike. A value that fails one is rejected with that pattern's `description`, so the caller sees the same message wherever they came from.

```typescript
sessionTimeout: Value.text({
  name: i18n('Session Timeout'),
  required: false,
  default: null,
  patterns: [
    {
      regex: '^([0-9]+(s|m|h))+$',
      description: i18n('Must be a number followed by s, m, or h'),
    },
  ],
}),
```

Four details worth knowing:

- **A pattern is anchored.** `[a-z]+` matches the whole value, not a substring — write it as though `^` and `$` were there, because they are added if you leave them off.
- **Text-like fields require a non-empty string.** `Value.text`, `Value.textarea`, `Value.color` and `Value.datetime` reject `''`, including their dynamic variants. With `required: false`, submit `null` for an empty field; with `required: true`, missing values and `null` are rejected too. Each item in `List.text` or `List.dynamicText` must be a non-empty string.
- **A select accepts only its own options, from any caller.** `Value.select` always requires a choice, so with no options to offer it rejects every submission. `Value.multiselect` with no options accepts only an empty list. At submission, the dynamic variants validate against the options generated when the action input was requested.
- **A disabled option is accepted only when it is already the field's current value.** The current value is what the prefill function returned, with any `prefill` a task or caller supplied laid over it, or the field's `default` where neither sets one. A field disabled as a whole keeps its current value. A caller can supply a disabled option as `prefill`, so treat `disabled` as guidance and check in the handler anything the action must never accept.

When the user has to accept a consequence before the action runs, add a `Value.acknowledgement`. It renders as a checkbox, starts unticked even when the action prefills its input, and the form does not submit until it is ticked; the validator accepts only `true`, so the rule holds on every other path too. It belongs at the top level of the action's `InputSpec`: building one nested in a `Value.object`, a union variant or a `List.obj` item throws. The form shows acknowledgements after every other field, whatever their position in the spec. A StartOS release older than the one this SDK version targets does not render the checkbox, and the validator rejects the submission.

```typescript
keysConfirmed: Value.acknowledgement({
  name: i18n('I hold the keys of this address'),
}),
```

Reserve handler guards for additional semantic requirements, such as a cross-field rule, a value that has to exist on disk, or a string that must be non-blank after trimming. A `throw` surfaces the error to the caller.

### Generating Values in a Form

When a form field holds a secret, don't generate it in package code. `Value.text` accepts a `RandomString` spec — `{ charset, len }` — in two places, and StartOS does the generating:

```typescript
password: Value.text({
  name: i18n('Password'),
  description: i18n('Leave as generated, or choose your own'),
  required: true,
  masked: true,
  // Pre-fill the field with a fresh random value each time the form opens
  default: { charset: 'a-z,A-Z,0-9', len: 32 },
  // …and/or render a "generate" button that refills it on demand
  generate: { charset: 'a-z,A-Z,0-9', len: 32 },
}),
```

`default` also takes a plain string when you want a fixed literal. The same `RandomString` shape is what [`utils.getDefaultString`](recipe-admin-credentials.md#never-roll-your-own-password-rng) resolves in a `withoutInput` handler — between the two, package code never needs its own random-string generator.

## Conventions

### Confirm Before a No-Input Action Changes State

A no-input action runs on click, so one that changes state sets `warning`, and the UI asks the user to confirm first. That holds for a reversible toggle too: the point is to prevent unexpected execution, not only damage. The warning names what changes — what is replaced, stops working, restarts or becomes exposed — never just "Are you sure?". An action with input needs no warning, since the form is the confirmation, and an action that only reports (credentials, node info) needs neither.

A create-or-update action, such as setting an admin password or token, warns only when it replaces an existing value and sets `warning: null` on first creation, as [Action Without Input](#action-without-input) shows.

### Wrap User-Facing Strings in `i18n()`

Every string that a user will see — action `name`, `description`, `warning`, `reason` on tasks, messages on health checks and action results — must be wrapped in `i18n()`. Raw strings bypass translation and leak English into non-English locales. The existing examples on this page illustrate the pattern: `name: i18n('Configure SMTP')`, not `name: 'Configure SMTP'`.

**That includes what a handler throws.** An error out of an action handler is not a log line the user never sees — StartOS catches it and renders the message as the alert that tells them the action failed, so it is the only feedback they get and it needs a dictionary entry like any other:

```typescript
if (!apiKey) {
  throw new Error(i18n('An API key is required. Create one under Settings → API Keys.'))
}
```

Wrapping it works because `setupI18n` resolves eagerly against the container's locale and hands back a finished string; StartOS renders an unrecognized string verbatim, so a translated message reaches the user in their language and an untranslated one leaks English into the alert.

Errors thrown outside an action are a different matter. A throw from `setupMain`, `setupInit`, or a migration reaches the user as a **Service Launch Error** — a crash report shown next to Rebuild and Uninstall buttons, not copy anyone composed. Those are diagnostics: leave them as plain strings, and keep them specific enough to debug from.

### Don't `as const` What the SDK Already Types

Action metadata and results are contextually typed by the SDK's own signatures — `version: '1'` is declared as the literal `'1'`, and `visibility`, `allowedStatuses`, `access`, and `type` are unions, not `string`. Write the literal and stop:

```typescript
// GOOD — the SDK narrows these for you
return { version: '1', title: i18n('Login Credentials'), ... }

// NOISE — asserts something the compiler already knows
return { version: '1' as const, ... }
```

`tsc` passes either way, which is why the assertions spread by copy-paste. They aren't load-bearing anywhere in an action file; drop them when you see them. (Distinct from an `as` **cast**, which claims the compiler is wrong — reach for that only when it actually is.)

### Mirror File-Model Keys in InputSpec When Appropriate

When an action's job is "set these fields on this file-model section," name the `InputSpec` keys to match the file-model keys exactly — same casing, same spelling. The prefill and handler collapse to one-liners:

```typescript
// fileModels/config.json uses uppercase snake_case keys under MEMPOOL
const spec = InputSpec.of({
  BLOCKS_SUMMARIES_INDEXING: Value.toggle({
    /* ... */
  }),
  GOGGLES_INDEXING: Value.toggle({
    /* ... */
  }),
  AUDIT: Value.toggle({
    /* ... */
  }),
  CPFP_INDEXING: Value.toggle({
    /* ... */
  }),
})

sdk.Action.withInput(
  'configure-indexing',
  {
    /* metadata */
  },
  spec,
  async ({ effects }) => configJson.read(c => c.MEMPOOL).once(),
  async ({ effects, input }) => configJson.merge(effects, { MEMPOOL: input }),
)
```

Benefits:

- Prefill and write collapse to direct pass-throughs — no manual object-literal mapping on either side.
- If the file model later adds or removes a field the action exposes, TypeScript flags the mismatch instead of silently dropping it.

**When not to mirror:** if the action transforms values, combines multiple inputs, writes to multiple sections, or writes to a section where the file-model keys aren't a good user-facing vocabulary. In those cases, use human-readable camelCase input names and do the mapping in the handler.

> [!NOTE]
> Action prefills use `.once()`, not `.const(effects)`. `.const()` sets up a reactive watcher meant for `setupMain` — it's wasted overhead in a prefill, which is a one-shot read at the moment the form opens.

## SMTP Configuration

The SDK provides a built-in SMTP input specification for managing email credentials. This supports three modes: disabled, system SMTP (from StartOS settings), or custom SMTP with provider presets (Amazon SES, Forward Email, Gmail, Mailgun, Proton Mail, SendGrid, or custom).

### 1. Add SMTP to store.json.ts

Use the SDK's `smtpShape` zod schema in your store's shape definition. See [File Models](./file-models.md) for more on file model patterns.

```typescript
import { FileHelper, smtpShape, z } from '@start9labs/start-sdk'
import { sdk } from '../sdk'

const shape = z.looseObject({
  adminPassword: z.string().optional(),
  secretKey: z.string().optional(),
  smtp: smtpShape,
})

export const storeJson = FileHelper.json({ base: sdk.volumes.startos, subpath: 'store.json' }, shape)
```

### 2. Create the manageSmtp Action

Use `smtpPrefill()` in the prefill function to bridge between the stored `SmtpSelection` type and the input spec's expected type. These types represent the same data but are structurally different in TypeScript (the store uses a flat union, the input spec uses a distributed discriminated union), so `smtpPrefill()` handles the conversion.

```typescript
import { smtpPrefill } from '@start9labs/start-sdk'
import { i18n } from '../i18n'
import { storeJson } from '../fileModels/store.json'
import { sdk } from '../sdk'

const { InputSpec } = sdk

export const inputSpec = InputSpec.of({
  smtp: sdk.inputSpecConstants.smtpInputSpec,
})

export const manageSmtp = sdk.Action.withInput(
  'manage-smtp',

  async ({ effects }) => ({
    name: i18n('Configure SMTP'),
    description: i18n('Add SMTP credentials for sending emails'),
    warning: null,
    allowedStatuses: 'any',
    group: null,
    visibility: 'enabled',
  }),

  inputSpec,

  // Pre-fill form with current values
  async ({ effects }) => ({
    smtp: smtpPrefill(await storeJson.read(s => s.smtp).const(effects)),
  }),

  // Save to store
  async ({ effects, input }) => storeJson.update(effects, s => s && { ...s, smtp: input.smtp }),
)
```

Save the selection with `update()`, not `merge()`. `merge()` deep-merges the new choice into the stored one, so switching from custom SMTP to Disabled or System would leave the custom password on disk.

### 3. Register the Action

```typescript
import { sdk } from '../sdk'
import { setAdminPassword } from './setAdminPassword'
import { manageSmtp } from './manageSmtp'

export const actions = sdk.Actions.of().addAction(setAdminPassword).addAction(manageSmtp)
```

### 4. Use SMTP Credentials at Runtime

In your `main.ts`, resolve the SMTP credentials based on the user's selection:

```typescript
import { T } from '@start9labs/start-sdk'

export const main = sdk.setupMain(async ({ effects }) => {
  const store = await storeJson.read().const(effects)

  // Resolve SMTP credentials based on selection
  const smtp = store?.smtp
  let smtpCredentials: T.SmtpValue | null = null

  if (smtp?.selection === 'system') {
    // Use system-wide SMTP from StartOS settings
    smtpCredentials = await sdk.getSystemSmtp(effects).const()
    if (smtpCredentials && smtp.value.customFrom) {
      smtpCredentials.from = smtp.value.customFrom
    }
  } else if (smtp?.selection === 'custom') {
    // Use custom SMTP credentials from the selected provider
    const { host, from, username, password, security } = smtp.value.provider.value
    smtpCredentials = {
      host,
      port: Number(security.value.port),
      from,
      username,
      password: password ?? null,
      security: security.selection,
    }
  }
  // If smtp.selection === 'disabled', smtpCredentials remains null

  // Pass to config generation
  const config = generateConfig({
    smtp: smtpCredentials,
    // ... other config
  })

  // ...
})
```

### 5. Initialize with SMTP Disabled

In `init/seedFiles.ts`, set the default SMTP state alongside any internal-only secrets the service needs. The admin password is set by the `setAdminPassword` action when the user runs its critical task (see [Prompt User to Create Admin Credentials](./recipe-admin-credentials.md)):

```typescript
await storeJson.merge(effects, {
  secretKey: utils.getDefaultString({ charset: 'a-z,A-Z,0-9', len: 64 }),
  smtp: { selection: 'disabled', value: {} },
})
```

### T.SmtpValue Type

The resolved SMTP credentials (returned by `sdk.getSystemSmtp()`) have this structure:

```typescript
interface SmtpValue {
  host: string
  port: number
  from: string
  username: string
  password: string | null | undefined
  security: 'starttls' | 'tls'
}
```

### SmtpSelection Type

The stored SMTP selection (from `smtpShape`) has this structure:

```typescript
type SmtpSelection =
  | { selection: 'disabled'; value: Record<string, never> }
  | { selection: 'system'; value: { customFrom?: string | null } }
  | {
      selection: 'custom'
      value: {
        provider: {
          selection: string // "gmail", "ses", "sendgrid", etc.
          value: {
            host: string
            from: string
            username: string
            password?: string | null
            security: {
              selection: 'tls' | 'starttls'
              value: { port: string }
            }
          }
        }
      }
    }
```
