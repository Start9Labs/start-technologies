# Prompt User to Create Admin Credentials

Most services need admin credentials before the user can sign in. The standard pattern pairs a `setupOnInit` watcher with a `setAdminPassword` action: the watcher surfaces a critical task when no password is stored, and the action — when the user runs it — generates, stores, and returns the credential. The same action handles later rotation.

## Solution

In `setupOnInit`, read the file model where the admin password lives. When it is unset, call `sdk.action.createOwnTask()` with severity `'critical'` pointing to the `setAdminPassword` action. The action is `sdk.Action.withoutInput`, `visibility: 'enabled'` so users can reach it for rotation, and its handler generates the password, writes it to the store, and returns it as a group result (username unmasked + copyable, password masked + copyable).

## Decide whether the first login must be closed

The task tells the user to set a password; it doesn't stop anyone signing in before they do. Find out what upstream does with no credential configured, then judge it by two questions: what does whoever gets there first win, and does the real user find out?

**Always close** a default account (`admin`/`admin`, or any credential published in upstream's docs or the package's code) and auth that is off until configured. Neither blocks the user, so someone else's access goes unnoticed and lasts.

**A first-run page where the first visitor becomes admin** is a race between the install and the user's first visit. The user's server and the services on it can reach the page before the user does. **Leave it open**, and point the user at it in `instructions.md`, when all three hold:

- **Winning gets an empty instance.** No credentials, connections or other services' data are wired in before setup: not a Lightning node or wallet, not another package's volume or files mounted from first start, not the system SMTP credentials.
- **Losing is evident and blocking.** Once the first account exists, upstream closes the page, so the user cannot finish setup. They see that something is wrong, and reinstalling removes the intruder.
- **It happens only at install.** No action or migration reopens the page on an established install, for example by wiping the database.

When any of the three fails, close the page. If upstream requires interactive setup, provide a protected setup path that admits the user, such as an upstream setup secret delivered through a StartOS action. An empty `proxy.auth` list admits nobody, including the user; [proxy authentication](interfaces.md#authenticating-at-the-proxy) protects published addresses, not direct container access from other services. Flag the service as blocked if no protected setup path is available.

**To close it, do it in init, before the interface is exported:** write a locked hash or run upstream's own setup code, set the app's auth mode explicitly, or gate the binding with an empty [`proxy.auth`](interfaces.md#authenticating-at-the-proxy) list. Decide whether a password is set from the file the app actually reads, never from a flag of your own in `store.json`, so a config that loses its password locks the UI rather than opening it, and `merge` — never `write` — an upstream config that holds its auth settings, since a key the write drops can read as "no auth".

## Confirm before rotating

The UI runs a no-input action the moment it is clicked unless its metadata carries a `warning`; with one, it shows the text and asks for confirmation first. Once a password exists, running this action replaces it, so the metadata reads the store and sets a `warning` whenever a password is stored, and leaves it `null` on the first run:

```typescript
async ({ effects }) => ({
  name: i18n('Set Admin Password'),
  description: i18n('Generate a new random password for the admin account. Replaces any existing password.'),
  warning: (await storeJson.read((s) => s.adminPassword).const(effects))
    ? i18n('Replaces the current admin password.')
    : null,
  allowedStatuses: 'any',
  group: null,
  visibility: 'enabled',
}),
```

The text is a confirmation, not a prediction: it states what the package does — replace the stored password — and nothing about sessions or upstream behavior you have not verified.

## Never roll your own password RNG

The random string comes from the SDK, always. It is not a top-level export — it lives under the `utils` namespace, and it takes a spec:

```typescript
import { utils } from '@start9labs/start-sdk'

const adminPassword = utils.getDefaultString({ charset: 'a-z,A-Z,0-9', len: 32 })
```

`getDefaultString()` with no argument **throws** — it resolves a `DefaultString`, which is either a literal string or a `RandomString` spec (`{ charset, len }`). If you find yourself reaching for `crypto.randomInt` and a hand-written alphabet, you are looking at the wrong name: it is `utils.getDefaultString`, not `getRandomString`.

When the credential is a field on an action **form** rather than something the handler mints, don't generate it in package code at all — hand the spec to the OS. `Value.text` takes a `RandomString` on `default` (pre-filled) or on `generate` (adds a "generate" button); see [Actions](actions.md#generating-values-in-a-form).

The shape gives you:

- **One source of truth.** The action is the only place that generates and stores; the init watcher only decides whether to surface the task.
- **Rotation for free.** Re-running the action overwrites the stored password and returns the new one — the same action covers first-set and reset.
- **Idempotent inits.** Task creation is idempotent on its replay key, so `setupOnInit` can run on every container rebuild without spamming tasks.

When the upstream service requires the password to be applied via CLI or API (rather than read from the store at startup), wrap the work in `sdk.SubContainer.withTemp()` inside the action handler and run the upstream command before returning — see the [Reset a Password](recipe-reset-password.md) recipe for the temp-subcontainer shape.

> [!WARNING]
> Do not hand-write a credential into the app's config file in a format you have not confirmed. Many apps store web passwords as **salted PBKDF2 or bcrypt** values with app-specific framing, not as a bare hash you can compute and drop into a config key — and writing the wrong format does not error, it silently rejects every login. Prefer applying the password through the app's **own** CLI/API (the temp-subcontainer shape above). If you must write the config directly, first confirm the exact on-disk format by setting a password through the app once and reading back what it wrote. Either way, **verify a real login succeeds before shipping** — a credential flow that has never been logged into is not done.

**Reference:** [Initialization](init.md) · [Tasks](tasks.md) · [Actions](actions.md)

## Examples

See `startos/init/` and `startos/actions/` in: [canary](https://github.com/Start9-Community/canary-startos) (cleanest reference — `watchCredentials.ts` + `setAdminPassword.ts`), [openclaw](https://github.com/Start9-Community/openclaw-startos) (`setPassword.ts`), [vaultwarden](https://github.com/Start9Labs/vaultwarden-startos) (`admin-token.ts`), [bisq](https://github.com/Start9-Community/bisq-startos), [helipad](https://github.com/Start9Labs/helipad-startos), [btcpayserver](https://github.com/Start9Labs/btcpayserver-startos), [lnbits](https://github.com/Start9Labs/lnbits-startos), [actual-budget](https://github.com/Start9Labs/actual-budget-startos), [gitea](https://github.com/Start9Labs/gitea-startos) (uses `withInput` to also take username/email; generates the password server-side).
