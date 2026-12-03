# SMTP

StartOS keeps a list of SMTP servers, and the user assigns one of them to each service that sends email, or none. Your package reads the assigned server and hands it to the app; it never asks the user for SMTP credentials itself.

## Declare support

Use Start SDK 5.0.0 or later. Add this property to `setupManifest`:

```ts
smtp: true,
```

This adds an **Email** page to the service in StartOS; it assigns no server. Without it, StartOS refuses to assign the service a server and `sdk.getSmtp` is unavailable.

Requires StartOS 0.4.3 and an SMTP-capable Start CLI 3.0.0 or later. If the CLI drops the opt-in while packing, the build rejects the archive and removes it.

## Read the assigned server

```ts
const smtp = await sdk.getSmtp(effects).const()
```

`smtp` is a `T.SmtpValue`, or `null` when the user chose none:

```ts
interface SmtpValue {
  host: string
  port: number
  from: string // the address the user set for this service, e.g. 'Name <account@domain>'
  username: string
  password: string | null
  security: 'starttls' | 'tls'
}
```

The reader supports `.once()`, `.const()`, `.watch()` and the other [reactive reader methods](file-models.md). It is invalidated when the user assigns another server or none, edits the assigned server, or changes the service's from address.

Pass the values to the app the way it takes them: environment variables built in `main`, or a config file written from a reactive init handler.

```ts
export const main = sdk.setupMain(async ({ effects }) => {
  const smtp = await sdk.getSmtp(effects).const()
  const env = smtp
    ? {
        SMTP_HOST: smtp.host,
        SMTP_PORT: String(smtp.port),
        SMTP_USER: smtp.username,
        SMTP_PASSWORD: smtp.password ?? '',
        SMTP_FROM: smtp.from,
        SMTP_SECURE: String(smtp.security === 'tls'),
      }
    : { SMTP_ENABLED: 'false' }
  // ...
})
```

## StartOS owns the app's outgoing mail

The assigned server replaces any outgoing mail settings made inside the app; with none assigned, the package clears them. Where an app keeps SMTP settings of its own, in its config file, its database or its admin screens, write the assigned values over them, and blank them, password included, when `smtp` is `null`. Otherwise settings entered in the app keep sending mail the user turned off.

This covers the app's own system mail: sign-ups, resets and notifications. Mail settings that are user data, such as a helpdesk's per-mailbox accounts or a workflow tool's per-workflow credentials, are not StartOS's to change.

## Migrate stored credentials

A package that stored a selection from the deprecated `smtpInputSpec` moves it into the server's list once, from the `up` migration of the first version that declares `smtp: true`:

```ts
up: async ({ effects }) => {
  const smtp = await storeJson.read(s => s.smtp).once()
  await sdk.smtp.importLegacy(effects, smtp)
  await storeJson.update(effects, s => s && omit(s, 'smtp'))
},
down: IMPOSSIBLE,
```

`importLegacy` maps the three stored modes:

- **disabled** assigns nothing.
- **system** assigns the server the old server-wide setting became, sending as `customFrom`, else as the old setting's from address.
- **custom** adds the credentials as a new server, or reuses the server already set up for the same account, and assigns it with the stored from address.

StartOS accepts one import per service, after the update that first declares `smtp: true`. A retry after the window closes returns the current assignment and leaves it unchanged, including when the user chose a server or None. An app whose own settings hold the credentials, readable only once its daemon is up, passes `{ keepWindow: true }` so a disabled store selection leaves the import open. It then calls `effects.importSmtp` itself, from `main` or a oneshot, with `{ source: { kind: 'value', value }, from: null }`, or `{ source: { kind: 'none' }, from: null }` when the app has nothing to import.

Remove the package's SMTP action, its stored selection and any `getSystemSmtp` calls in the same version.
