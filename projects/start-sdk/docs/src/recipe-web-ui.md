# Expose a Web UI

Every service with a browser interface needs at least one HTTP interface. This is the most basic networking pattern — bind a port, create an interface descriptor, and export it.

## Solution

In `setupInterfaces()`, create a `MultiHost` with `sdk.MultiHost.of(effects, 'ui')`, bind an HTTP port with `multi.bindPort(port, { protocol: 'http', preferredExternalPort: 80 })`, create a `'ui'` type interface with `sdk.createInterface()` setting `masked: false`, and export it. Return the receipt array.

**Reference:** [Interfaces](interfaces.md#single-interface)

## Authentication

**StartOS does not authenticate a bound port.** Binding an interface exposes it; nothing gates it unless you say so. There are exactly two ways to gate it, and they are not interchangeable.

**Prefer the app's own login.** When upstream ships one, feed it the credential it expects — an env var or its config file — and **persist only the hash**. Follow [Prompt User to Create Admin Credentials](recipe-admin-credentials.md): the action is the sole writer of the credential, it returns the value rather than storing it in cleartext, and the user rotates it by re-running the action.

**Fall back to the OS gate only when the app has no auth of its own.** [`proxy.auth`](interfaces.md#authenticating-at-the-proxy) makes the OS reverse proxy challenge every request to that binding's port, so REST endpoints, RSS feeds, and webhooks are gated along with the browser UI, and any client that can't send an `Authorization` header is locked out. Always set `auth`, and pass an empty `credentials` list while no password exists — that answers `401` to everyone. Dropping the gate when the password is missing is right only where the owner has chosen to make the service public.

> [!WARNING]
> **Do not model an app-native login on the OS gate.** The gate's password is stored in cleartext, because the reverse proxy needs the cleartext to configure basic auth. Copied into an app-native login, that puts a plaintext password at rest for no reason: the app only needs the hash.
