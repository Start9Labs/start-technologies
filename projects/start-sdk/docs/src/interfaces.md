# Interfaces

`setupInterfaces()` defines the network interfaces your service exposes and how they are made available to the user. This function runs on service install, update, and config save.

## Network Reachability

Your package declares _what_ it exposes. The **user** decides _where_ it is reachable. An interface is bound to the server's [gateways](/start-os/gateways.html), and the user enables or disables each resulting address individually from the service's **Interfaces** tab. LAN addresses (the `.local` hostname, the LAN IP) are enabled by default; public IPv4 addresses are **off** by default. A LAN IP the user has not switched follows the `.local` hostname, and on an interface served without TLS `.local` is on while one of its LAN IPs is, so switching it off switches them off. A filled address lists every address the user has enabled, the `.local` hostname included while the server has no LAN IP for it to resolve to.

**A public domain belongs to the host, but is enabled per binding.** The user adds it naming one internal port, and its addresses — the plain one and, where the binding has `addSsl`, the TLS one — are enabled on **that** binding straight away. Every other binding on the same `MultiHost` also gains the domain, but **off by default**, to be switched on individually like any other address. So a host that binds two ports needs the domain enabled twice, and a package that starts binding a second port later does not inherit the user's earlier choice for it.

Two consequences worth internalizing before you write any interface code:

- **`type` is a label, not a control.** `'ui'`, `'api'`, and `'p2p'` tell the user what an interface is _for_. They do not select a transport, grant public access, or imply anything about how the interface is reached.
- **Tor is opt-in and per-interface.** Tor is not part of StartOS. The user installs the **Tor** service from the marketplace, and then explicitly adds an onion address to each interface they want on Tor — see [Tor](/start-os/tor.html). Nothing your package does provisions one.

> [!WARNING]
> Never state — in `README.md`, `instructions.md`, a comment, or a plan — that a service "is exposed on Tor" or "is published to the internet." Your package cannot know: no binding type, and no value of `type`, causes an onion or a clearnet address to exist. Describe what the interface serves and let the user decide how to reach it.

**Services opened at the same shared hostname share browser cookies.** Every service is reachable at the server's shared addresses — its `.local` address and its IP addresses, each with the service's own port — and browsers keep cookies per host, not per port. At the same hostname, a service's cookies are sent to other services, and a page from one can read or set another's cookies unless they are HttpOnly. With the same scheme, these addresses also count as same-site, so `SameSite` cookies alone do not protect against CSRF from another service. Keep the application's own CSRF and `Origin` checks on, and keep its session cookies HttpOnly. Do not add another service's origin to trusted-origin or CSRF-exemption lists merely because it runs on the same server. What users can do about cookie sharing is in [Interfaces](/start-os/interfaces.html#shared-addresses-and-browser-cookies).

## Single Interface

For a service with one web interface:

```typescript
import { i18n } from './i18n'
import { sdk } from './sdk'

export const setInterfaces = sdk.setupInterfaces(async ({ effects }) => {
  const multi = sdk.MultiHost.of(effects, 'ui')
  const origin = await multi.bindPort(80, {
    protocol: 'http',
    preferredExternalPort: 80,
  })

  const ui = sdk.createInterface(effects, {
    name: i18n('Web Interface'),
    id: 'ui',
    description: i18n('The main web interface'),
    type: 'ui',
    masked: false,
    schemeOverride: null,
    username: null,
    path: '',
    query: {},
  })

  return [await origin.export([ui])]
})
```

## Multiple Interfaces

Expose multiple paths (e.g., web UI and admin panel) from the same port:

```typescript
export const setInterfaces = sdk.setupInterfaces(async ({ effects }) => {
  const multi = sdk.MultiHost.of(effects, 'web')
  const origin = await multi.bindPort(80, {
    protocol: 'http',
    preferredExternalPort: 80,
  })

  const ui = sdk.createInterface(effects, {
    name: i18n('Web UI'),
    id: 'ui',
    description: i18n('The web interface'),
    type: 'ui',
    masked: false,
    schemeOverride: null,
    username: null,
    path: '',
    query: {},
  })

  const admin = sdk.createInterface(effects, {
    name: i18n('Admin Panel'),
    id: 'admin',
    description: i18n('Admin interface'),
    type: 'ui',
    masked: false,
    schemeOverride: null,
    username: null,
    path: '/admin/',
    query: {},
  })

  return [await origin.export([ui, admin])]
})
```

Expose interfaces on separate ports:

```typescript
export const setInterfaces = sdk.setupInterfaces(async ({ effects }) => {
  const receipts = []

  // Web UI — HTTP
  const uiMulti = sdk.MultiHost.of(effects, 'ui')
  const uiOrigin = await uiMulti.bindPort(80, {
    protocol: 'http',
    preferredExternalPort: 80,
  })
  const ui = sdk.createInterface(effects, {
    name: i18n('Web Interface'),
    id: 'ui',
    description: i18n('The main browser interface'),
    type: 'ui',
    masked: false,
    schemeOverride: null,
    username: null,
    path: '',
    query: {},
  })
  receipts.push(await uiOrigin.export([ui]))

  // API — TLS rewrap to an HTTPS container
  const apiMulti = sdk.MultiHost.of(effects, 'api')
  const apiOrigin = await apiMulti.bindPort(8080, {
    protocol: 'https',
    preferredExternalPort: 8080,
    addSsl: {
      alpn: null,
      preferredExternalPort: 8080,
    },
    proxy: { addXForwardedHeaders: false },
  })
  const api = sdk.createInterface(effects, {
    name: i18n('REST API'),
    id: 'api',
    description: i18n('Programmatic access'),
    type: 'api',
    masked: true,
    schemeOverride: null,
    username: null,
    path: '',
    query: {},
  })
  receipts.push(await apiOrigin.export([api]))

  // Peer — raw TCP (not HTTP)
  const peerMulti = sdk.MultiHost.of(effects, 'peer')
  const peerOrigin = await peerMulti.bindPort(9735, {
    protocol: null,
    addSsl: null,
    preferredExternalPort: 9735,
    secure: { ssl: false },
  })
  const peer = sdk.createInterface(effects, {
    name: i18n('Peer Interface'),
    id: 'peer',
    description: i18n('Peer-to-peer network connections'),
    type: 'p2p',
    masked: true,
    schemeOverride: null,
    username: null,
    path: '',
    query: {},
  })
  receipts.push(await peerOrigin.export([peer]))

  return receipts
})
```

The key steps are:

1. Create a `MultiHost` and bind a port with protocol and options
2. Create one or more interfaces using `sdk.createInterface()`
3. Export the interfaces from the origin and return the receipt(s)

## Conditional exports

A `setupInterfaces` handler is not additive. It runs your body, then revokes everything the body did **not** export on that pass — `clearBindings({ except })` followed by `clearServiceInterfaces({ except })`. Re-exporting an interface with the same id is an in-place update with no gap, but an id you skip is removed.

That makes a conditional export a live piece of state, not a one-time decision, because the handler re-runs on every change to anything it `.const()`s:

```typescript
// the interface disappears whenever this file does
const rune = await FileHelper.string(runePath).read().const(effects)
if (rune) {
  receipts.push(
    await origin.export([
      sdk.createInterface(effects, {
        /* … */
      }),
    ]),
  )
}
```

If that file is deleted and rewritten — a credential rotation, an action that mints a replacement — the interface is revoked for as long as the gap lasts. Anything reactive downstream sees it vanish and then reappear: your own init handlers, and dependents in other packages, which read your interfaces across the package boundary.

Two rules follow.

**Gate on the narrowest thing.** An early return at the top of the handler (`if (!conf) return []`) revokes _every_ interface on the host, including ones that never read `conf`. Put the guard on the exports that actually need the value.

**Watch for a replacement, not for the gap.** Where the export depends on a file that is deleted before it is rewritten, pass an equality that treats an absent value as unchanged, so the deletion does not re-run the handler at all:

```typescript
const rune = await FileHelper.string(runePath)
  .read(
    v => v,
    (prev, next) => next === null || prev === next,
  )
  .const(effects)
```

The handler then re-runs when the new value lands, updating the interface in place, and never for the moment in between. A first run still sees `null` and correctly exports nothing.

> [!WARNING]
> Reading another package's interface has the same hazard from the other side. `sdk.host.get(…)` mapped through `host.bindings[…].interfaces[…]` with a `?? null` fallback cannot tell "not exported right now" from "gone", and a `.const()` on it in `main` restarts your service when the dependency rotates a credential. Take an address from `sdk.host.getBridgeAddress`, which resolves off the binding and works with no exported interface at all; only where you need something the interface alone publishes — a scheme or a path — read the interface, and pass the same null-tolerant equality.

## bindPort Options

| Option                          | Type                                                                       | Description                                                                                                                                                                                                                                                                                                  |
| ------------------------------- | -------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `protocol`                      | `'http'` \| `'https'` \| `'ws'` \| `'wss'` \| `'ssh'` \| `'dns'` \| `null` | Protocol defaults and URL scheme. Use `null` to configure the binding explicitly.                                                                                                                                                                                                                            |
| `transport`                     | `'tcp'` \| `'udp'` \| `('tcp' \| 'udp')[]`                                 | A non-empty protocol set. A string selects one protocol; arrays are sorted and deduplicated when stored. HTTP/HTTPS, WS/WSS, and SSH default to `['tcp']`; DNS and `protocol: null` default to `['tcp', 'udp']`. Explicit selections override defaults. HTTP proxy and TLS listeners require TCP in the set. |
| `preferredExternalPort`         | `number`                                                                   | The preferred external port for the original protocol.                                                                                                                                                                                                                                                       |
| `addSsl`                        | `object` \| `null`                                                         | TLS termination options, independent of HTTP proxying. HTTP-family protocols add TLS by default; `null` skips the wrapper.                                                                                                                                                                                   |
| `addSsl.alpn`                   | `string[]` \| `null`                                                       | The ALPN protocols StartOS answers a client with, from those it asked for. `null` answers with whatever it asked for. Defaults to `['http/1.1']` for `http`/`ws`, otherwise `null`.                                                                                                                          |
| `addSsl.preferredExternalPort`  | `number`                                                                   | External port for the TLS wrapper. Defaults to `443`.                                                                                                                                                                                                                                                        |
| `addSsl.upstreamCertValidation` | `'disable'` \| `{ certificate: string }` \| _omitted_                      | How the OS validates your container's TLS cert when it [rewraps SSL](#rewrapping-ssl-to-a-tls-container). Omit to validate against the StartOS root CA.                                                                                                                                                      |
| `proxy`                         | `object` \| `null`                                                         | Overrides HTTP proxy defaults. `null` disables proxying.                                                                                                                                                                                                                                                     |
| `proxy.type`                    | `'http'`                                                                   | Identifies HTTP traffic. Defaults to `'http'`.                                                                                                                                                                                                                                                               |
| `proxy.addXForwardedHeaders`    | `boolean`                                                                  | Generate trusted forwarded headers. Defaults to `true` in `bindPort`.                                                                                                                                                                                                                                        |
| `proxy.auth`                    | `ProxyAuth` \| `null`                                                      | Auth gate on both the original and TLS-wrapper legs. Defaults to `null`. See [Authenticating at the Proxy](#authenticating-at-the-proxy).                                                                                                                                                                    |
| `secure`                        | `{ ssl: boolean }` \| `null`                                               | For `protocol: null`, whether the original port is safe to expose on untrusted networks and whether it speaks TLS itself. See [Choosing `secure`](#choosing-secure).                                                                                                                                         |

Omitting `proxy` inherits the protocol's default: enabled for `http`, `https`, `ws`, and `wss`, otherwise `null`. Set `proxy: null` to forward traffic without HTTP handling. An explicit object enables HTTP proxying for any protocol and merges partial settings with the defaults. The service must speak HTTP on that binding; proxying does not translate other application protocols. Setting `proxy: { addXForwardedHeaders: false, auth: null }` retains HTTP parsing.

HTTP proxying and TLS termination are separate: `proxy` describes HTTP handling, while `addSsl` adds a TLS wrapper to any TCP protocol. For `http`/`ws`, setting `addSsl: null` retains plaintext HTTP proxying without adding a TLS leg. When the container speaks TLS (`https`, `wss`, or `secure: { ssl: true }`), HTTP proxying requires termination through `addSsl`; disable both `proxy` and `addSsl` for TLS passthrough.

Both HTTP-proxied legs connect to the container from StartOS, rather than preserving the client's TCP source address. With forwarded-header generation enabled, applications identify the client through `X-Forwarded-For`.

The HTTP proxy strips client-supplied `X-Forwarded-*`, `Forwarded`, `X-Real-IP`, `True-Client-IP` and `CF-Connecting-IP` values even when header generation is disabled. TLS legs generate `X-Forwarded-Proto: https`; plaintext legs strip that header and generate no replacement. Treat a missing header as plaintext rather than trusting a client-provided scheme.

An `addSsl` binding on any port can carry a Let's Encrypt certificate — issuance is per name, not per port. The user's side of that is one extra requirement: Let's Encrypt validates on port `443` whatever port you bind, so StartOS asks their gateway to route `443` for the domain as well. On a gateway that cannot do it automatically they forward `443` by hand. Worth a line in your instructions for an interface on a non-standard port that users will reach from software validating against public roots — an Electrum client, say.

## Interface Options

```typescript
sdk.createInterface(effects, {
  name: i18n('Display Name'), // Shown in UI (wrap with i18n)
  id: 'unique-id', // How you find this interface under its host
  description: i18n('Description'), // Shown in UI (wrap with i18n)
  type: 'ui', // 'ui', 'api', or 'p2p'
  masked: false,
  schemeOverride: null, // Override URL scheme (see below)
  username: null, // Auth username embedded in URL
  path: '/some/path/', // URL path
  query: {}, // URL query params
  preferredLauncherAddress: null, // Address Open UI should prefer (see below)
  subdomain: null, // Subdomain of a wildcard host's domains (see below)
})
```

| Option                     | Type                                                       | Description                                                                                                                                                                                                         |
| -------------------------- | ---------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `name`                     | `string`                                                   | Display name shown to the user. Wrap with `i18n()`.                                                                                                                                                                 |
| `id`                       | `string`                                                   | Unique identifier. How you find this interface at runtime, by walking the host from `sdk.host.getOwn()` (see [main.ts](./main.md)).                                                                                 |
| `description`              | `string`                                                   | Description shown to the user. Wrap with `i18n()`.                                                                                                                                                                  |
| `type`                     | `'ui'`, `'api'`, or `'p2p'`                                | `'ui'` for browser interfaces, `'api'` for programmatic endpoints, `'p2p'` for peer-to-peer connections.                                                                                                            |
| `masked`                   | `boolean`                                                  | If `true`, the interface URL is shown as a copyable secret. It hides the URL in the UI only: every installed service can read your exported interfaces, so never put a credential in `username`, `path` or `query`. |
| `schemeOverride`           | `{ ssl: string \| null; noSsl: string \| null }` \| `null` | Override the URL scheme for custom protocols. For example, `{ ssl: 'lndconnect', noSsl: 'lndconnect' }` produces `lndconnect://` URLs. Use `null` for standard `http`/`https`.                                      |
| `username`                 | `string` \| `null`                                         | Username embedded in the URL (e.g., `https://username@example.com/route/`).                                                                                                                                         |
| `path`                     | `string`                                                   | URL path appended to the base address (e.g., `'/admin/'`).                                                                                                                                                          |
| `query`                    | `object`                                                   | URL query parameters as key-value pairs (e.g., `{ network: 'mainnet' }`). Not for credentials — show a connection string that carries one from an action instead.                                                   |
| `preferredLauncherAddress` | `string` \| `null` \| _omitted_                            | The URL of the address StartOS's **Open UI** control should prefer for this interface. See [Nominating an Address to Open](#nominating-an-address-to-open).                                                         |
| `subdomain`                | `string` \| `null` \| _omitted_                            | A subdomain prefixed to the host's domain names, such as `app` for `app.example.com`. Requires a wildcard host. See [Wildcard Hosts and Subdomains](#wildcard-hosts-and-subdomains).                                |

> [!TIP]
> The `id` you assign to an interface is what you use in `main.ts` to retrieve hostnames for it. Interfaces are reached through their **host**: `sdk.host.getOwn(effects, hostId)` returns the host, and the interface lives at `host.bindings[internalPort].interfaces[id]`. See [Main](./main.md#getting-hostnames) for details.

## Wildcard Hosts and Subdomains

Some services answer at more than one name: a per-app subdomain, a separate origin for user content, or one site per user. Pass `wildcard: true` when creating the host, and every name one label below each of its domains routes to it:

```typescript
const multi = sdk.MultiHost.of(effects, 'main', { wildcard: true })
const origin = await multi.bindPort(8080, { protocol: 'http' })

const ui = sdk.createInterface(effects, {
  name: i18n('Web UI'),
  id: 'ui',
  description: i18n('The web interface'),
  type: 'ui',
  masked: false,
  schemeOverride: null,
  username: null,
  path: '',
  query: {},
})

const files = sdk.createInterface(effects, {
  name: i18n('File Sharing'),
  id: 'files',
  description: i18n('Where shared files are served'),
  type: 'ui',
  masked: false,
  schemeOverride: null,
  username: null,
  path: '',
  query: {},
  subdomain: 'files',
})

return [await origin.export([ui, files])]
```

With the domain `example.com` added to this host, `example.com`, `files.example.com` and any other `<name>.example.com` all reach port 8080. Your service tells them apart by the `Host` header, or by SNI if it serves its own TLS. A wildcard covers one label, matching what a `*.example.com` certificate covers: `a.b.example.com` does not route to the host.

- **Certificates are issued per name.** On a domain using a Let's Encrypt provider, StartOS obtains a certificate for each name the first time someone connects to it. The user needs a wildcard DNS record (`*.example.com`) pointing where the domain points.
- **No other host may hold a name under a wildcard host's domain.** StartOS refuses to add `files.example.com` to another host while this one holds `example.com`.
- **A subdomain exists only at domains.** IP addresses, the `.local` name and the container bridge name reach the host without the subdomain, so an interface with a `subdomain` omits them. Its URLs exist only once the user adds a public or private domain to the host.

`subdomain` is one DNS label: up to 63 lowercase letters, digits and hyphens, with no hyphen at either end. Exporting an interface with a `subdomain` on a host without `wildcard: true` fails.

## Nominating an Address to Open

StartOS's **Open UI** control picks the address that suits how the admin is reaching StartOS at that moment — a `.local` name for a `.local` session, an onion address for a Tor session — so it usually lands on a link that resolves in the browser they are already using.

A few services work at exactly one origin. CryptPad derives account keys from the origin it is loaded at, so opening it at a second, perfectly reachable address rejects the right password; Ghost, Gitea and Vaultwarden each build links or callbacks from one configured URL. Such a service already asks the user which URL to treat as primary — see [Set a Primary URL](./recipe-primary-url.md) — and `preferredLauncherAddress` passes that answer on, so **Open UI** opens the address the service was configured for.

Nominate on the interface the user opens, which is the one carrying the control: **Open UI** appears only for a `type: 'ui'` interface whose `scheme` is `http` or whose `sslScheme` is `https`, so a nomination on an `api` or `p2p` interface is stored and never acted on. Some services keep their canonical URL on an interface that is not the web UI — a federated server's name, say, belongs to its federation interface, while its admin UI is a separate one on another host. There the stored URL is not this interface's address and nominating it would match nothing, so nominate only where the URL the user picked is an address of the interface carrying the control.

Read the user's choice reactively, so re-running the action re-runs `setupInterfaces` and re-nominates:

```typescript
import { primaryUrl } from './primaryUrl'

export const setInterfaces = sdk.setupInterfaces(async ({ effects }) => {
  const url = await primaryUrl.bestUsable(effects).const()

  const uiMulti = sdk.MultiHost.of(effects, 'ui-multi')
  const uiOrigin = await uiMulti.bindPort(uiPort, { protocol: 'http' })

  const ui = sdk.createInterface(effects, {
    name: i18n('Web UI'),
    id: 'ui',
    description: i18n('The web interface'),
    type: 'ui',
    masked: false,
    schemeOverride: null,
    username: null,
    path: '',
    query: {},
    preferredLauncherAddress: url,
  })

  return [await uiOrigin.export([ui])]
})
```

Pass an absolute URL carrying a scheme and a host. Omitting `preferredLauncherAddress`, setting it to `null`, or passing a blank, whitespace-only, or malformed value leaves **Open UI** on its usual address-selection behavior.

StartOS compares the scheme, hostname and port of what you pass against the addresses this interface has right now, and opens the match. The nomination outranks the connection-based choice, because a service that works at one origin is better served by the address its user picked than by one derived from the admin's connection — so **Open UI** stays on it until the user disables that address, at which point the choice reverts.

Some addresses are left out of the comparison, in the cases where StartOS can tell the session asking could not resolve them. Everywhere else it takes your word for it:

- **An address a plugin publishes is honored only from a session on that plugin.** `accessType` recognizes Tor by the `.onion` the browser is on, and no other plugin's session, so an onion nomination is honored from a Tor session and every other plugin address reverts to the usual choice.
- **A Tor session honors only an onion address or a public one.** Tor Browser reaches neither a `.local` name nor a LAN IP.
- **Loopback, IPv6 link-local and the container bridge are never nominated.** The primary-URL select a user picks from can list them, and none is reachable from another machine.

> [!WARNING]
> Nominate an address the people who use the service can actually reach, because StartOS opens it rather than second-guessing them. A public domain nominated on a home network needs the router to loop LAN traffic back to it, and a `.local` name nominated for a service reached from outside resolves for nobody who is away.

> [!NOTE]
> Only the origin has to match. The path and query of the opened URL come from this interface's own `path` and `query`, so changing either leaves the nomination standing — what pins it is the scheme, hostname and port, which is the part an origin-sensitive app checks. That also means reassigning the interface's external port unseats the nomination, which is correct: the origin the app was configured for changed too. A nomination read from `primaryUrl.bestUsable` follows the chosen hostname to its new port; a service whose URL is permanent has nothing to follow it.

## Choosing a Primary URL

A service that builds links, invites, notifications or callbacks from one URL asks the user which of its addresses that is. `sdk.setupPrimaryUrl()` builds the "Set Primary URL" action over a reader and a writer for the choice, wherever the package keeps it — a field of `store.json`, or the service's own config file:

```typescript
// primaryUrl.ts
import { sdk } from './sdk'
import { i18n } from './i18n'
import { storeJson } from './fileModels/store.json'

export const primaryUrl = sdk.setupPrimaryUrl({
  id: 'set-primary-url',
  hostId: 'ui-multi',
  interfaceId: 'ui',
  metadata: {
    name: i18n('Set Primary URL'),
    description: i18n('Choose the URL Ghost puts in the links it generates. Ghost restarts to apply the change.'),
    warning: null,
    allowedStatuses: 'any',
    group: null,
    visibility: 'enabled',
  },
  field: { name: i18n('URL'), description: null },
  get: storeJson.read(s => s.primaryUrl),
  set: (effects, url) => storeJson.merge(effects, { primaryUrl: url }),
})

// init/primaryUrlTask.ts — list it after `actions` in setupInit
export const primaryUrlTask = primaryUrl.setupTask('important', {
  reason: i18n('The primary URL is no longer one of Ghost’s addresses. Choose a new one.'),
})
```

Register `primaryUrl.action` with `sdk.Actions.of()`. It offers the interface's addresses (the `nonLocal` view, so loopback, link-local and the container bridge are left out), pre-selects the preferred one — a public domain, HTTPS first; else the `.local` address; else the first — and pre-fills the stored URL. `get` takes a file model's reader as-is; any object with the same `once()` and `watch()` works. An empty string stored there counts as unset.

Three options shape the choice:

| Option     | Default | Effect                                                                                                                                                                                                       |
| ---------- | ------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `filter`   | `{}`    | A [`Filter`](main.md#getting-hostnames) applied on top of `nonLocal`, e.g. `{ exclude: { kind: 'mdns' } }` for a service that cannot use a `.local` address.                                                 |
| `ssl`      | `false` | `true` offers only addresses served over TLS, for a service that needs an `https://` URL.                                                                                                                    |
| `fallback` | `true`  | `false` for a service that must run only on an address the user chose: the form and the task start with nothing selected, and `bestUsable` is `null` while nothing is stored or the stored hostname is gone. |

`primaryUrl.bestUsable(effects)` reads the URL to give the service, with the usual `const()`, `once()`, `watch()`, `onChange()` and `waitFor()` — `await primaryUrl.bestUsable(effects).const()` in `setupMain` and for **Open UI** above. It resolves to the stored URL at its hostname's current port and scheme; the preferred address when that hostname is not one of the interface's addresses or nothing is stored. It leaves the store as the user set it, so a chosen address that comes back is used again. With `fallback: false` it is `null` instead of the preferred address; pair that with a `critical` task, and have `setupMain` refuse to start on `null`.

`primaryUrl.setupTask(severity, options)` is an init script that keeps a task on the action raised while the stored URL is unset or its hostname is not one of the interface's addresses, pre-filled with the preferred address (nothing, with `fallback: false`). It re-runs when the stored URL or the addresses change, and clears the task when the user picks an address or the stored one returns. An IP address leaves the interface's addresses while its network link is down, so an IP choice raises the task then too. `important` suits most services: a `critical` task stops the service while it is active, which is right only for a service that cannot run without a valid URL. Keep `id` equal to the id of an action the package already ships, so its tasks' replay key survives (see [Retiring a replay key](tasks.md#retiring-a-replay-key)).

## Port Ranges

Some services need a **contiguous block of ports** rather than a single one — coturn / RTP media relays, passive-FTP data ports. Use `bindPortRange` instead of one `bindPort` per port:

```typescript
export const setInterfaces = sdk.setupInterfaces(async ({ effects }) => {
  const turn = sdk.MultiHost.of(effects, 'turn')
  const range = await turn.bindPortRange({
    internalStartPort: 49152,
    externalStartPort: 49152, // may differ; the forward maps by offset
    numberOfPorts: 100, // 2–500 contiguous ports
    transport: ['udp'],
  })

  await range.export(
    sdk.createRangeInterface(effects, {
      id: 'turn-relay',
      name: i18n('TURN Relay'),
      description: i18n('WebRTC media relay ports'),
    }),
  )
  return []
})
```

A range binds **TCP + UDP** by default. Set `transport: ['tcp']` or `transport: ['udp']` to forward one protocol, or `transport: ['tcp', 'udp']` to select both. A bare `'tcp'` or `'udp'` is accepted as a singleton set. Empty sets are rejected; duplicate protocols are deduplicated. This declaration is independent of the interface's URL scheme. A range exposes **exactly one** `api` service interface spanning the whole range. The interface is deliberately restricted compared to `createInterface`: it is always `type: 'api'` and has **no** `masked`, `username`, `path`, `query`, or `schemeOverride`. The one extra option is an optional `scheme` — a transport prefix for protocols addressed as `scheme://host:port`, e.g. `tcp`:

```typescript
const feeds = sdk.MultiHost.of(effects, 'feeds')
const feedRange = await feeds.bindPortRange({
  internalStartPort: 9100,
  externalStartPort: 9100,
  numberOfPorts: 2,
})
await feedRange.export(
  sdk.createRangeInterface(effects, {
    id: 'feeds',
    name: i18n('Feeds'),
    description: i18n('Endpoints for clients on your network'),
    scheme: 'tcp', // omit for raw UDP/TCP ranges (coturn, RTP, FTP data)
  }),
)
```

Two distinct endpoints are two `bindPortRange` calls — a range is a homogeneous pool of ports, so it maps to one named interface. Range interfaces show up in the service's **Interfaces** page using the same per-gateway address cards as single-port interfaces (non-SSL, IPv4-only). The public/WAN address is disabled by default; enabling it surfaces the exact port range to forward on the router.

Each internal port a host currently binds belongs to one claim. A `bindPortRange` covering a port the same host also passes to `bindPort` — or to another range — is rejected, because the two claims describe the same container socket under different exposure rules. Only what your package declares in the current pass counts, so folding existing single ports into a range works as long as you drop their `bindPort` calls in the same release; the disabled leftovers do not conflict, and [Retiring a Host or Binding](#retiring-a-host-or-binding) is how you give their port numbers back.

| `createRangeInterface` option | Type               | Description                                                            |
| ----------------------------- | ------------------ | ---------------------------------------------------------------------- |
| `id`                          | `string`           | Unique identifier for the range interface.                             |
| `name`                        | `string`           | Display name shown to the user. Wrap with `i18n()`.                    |
| `description`                 | `string`           | Description shown to the user. Wrap with `i18n()`.                     |
| `scheme`                      | `string` \| `null` | Optional transport prefix (e.g. `'tcp'`). Omit for raw UDP/TCP ranges. |

## Retiring a Host or Binding

`setupInterfaces()` ends every pass by **disabling** each binding it did not just declare — it does not delete it. Disabling is the right default: it keeps the row, the external port number, and the user's per-address choices, so a binding your package declares conditionally comes back at the same address they already bookmarked.

The cost is that a binding you stop declaring **for good** stays behind. It keeps its external port claimed for as long as your service is installed, it keeps recomputing its addresses, and a dependency resolving it through `getBridgeAddress` still gets a `startos.internal:<port>` that nothing listens on. Retire it explicitly:

```typescript
await sdk.MultiHost.of(effects, 'ui-multi').retire() // the whole host
await sdk.MultiHost.of(effects, 'api').retirePort(9090) // one port, or one range
```

`retire()` removes the host and everything under it: its bindings and port ranges, their exported service interfaces, the user's public and private domains for that host, and their per-address enable/disable and WAN opt-in choices. `retirePort()` removes whichever of the single port and the port range is bound at that `internalPort` — and both, if both are — leaving the host and its domains in place. Both return the external ports to the server's pool. Both are irreversible: after `retire()`, binding the id again starts a fresh host with none of the user's setup.

Note what that last part means: `retire()` discards configuration the **user** created, not just your package's. A domain they attached to the host goes with it, and nothing tells them. Name the host in your release notes whenever a release retires one, so they know to reattach the domain to a current interface.

### The migration pattern

Retire in the `up()` of the version that stops binding, in the same release as the `interfaces.ts` change:

```typescript
export const v2_0_0 = VersionInfo.of({
  version: '2.0.0:0',
  releaseNotes: {
    en_US: 'Upstream 2.0. The web UI moved to a single host and the bundled metrics listener was removed.',
  },
  migrations: {
    up: async ({ effects }) => {
      await sdk.MultiHost.of(effects, 'ui-multi').retire()
      await sdk.MultiHost.of(effects, 'api').retirePort(9090)
    },
    down: IMPOSSIBLE,
  },
})
```

Both halves ship together. Retiring an id your `setupInterfaces` still binds simply recreates it on the next pass, minus the user's domains — so the retire has to land in the release that drops the binding, not before or after it. `down` is `IMPOSSIBLE` because a downgrade cannot give the user their domains back.

Retiring from **inside** the `sdk.setupInterfaces` callback throws. That pass ends with the disable sweep, so a retire in the middle of it would depend on statement order.

### Why this cannot be automatic

StartOS cannot infer it. A binding missing from one pass is indistinguishable from a binding the service will declare on the next one — under a different config, a backend the user has not selected yet, or a feature they toggled off. Deleting on absence would free the external port and drop their WAN opt-in every time they turned a feature off, and hand that port number to another package before they turned it back on. That is exactly what disabling exists to prevent.

The SDK cannot infer it either: it sees only the calls a pass actually made. Only the author knows a port is gone for good, and only knows it at a version boundary — which is what a migration is.

This is the same shape as [retiring a replay key](tasks.md#retiring-a-replay-key): state your package created, that outlives the release which stopped creating it, and that only your package can say is finished.

### Failure modes

- **Retiring an id you still bind.** Migrations run before `setupInterfaces`, so the port is normally reclaimed on the same pass and nothing looks wrong. The symptom is the user's setup silently reset — a custom domain and WAN toggle back to defaults after an update.
- **A port that moved rather than disappeared.** Retiring the old binding and adding the new one in the same release keeps the host's domains, but StartOS isolates a **public** domain from a binding added after it, so the user has to re-enable that domain on the new binding. Private domains carry over on their own. Say so in your release notes.
- **Treating `false` as failure.** Both calls resolve `false` when there was nothing to remove — the normal result on a re-run, and on a server that skipped the version. Not an error.
- **Retiring the last binding on a host.** That does not retire the host. Its domains stay, now addressing nothing. Use `retire()` when the host itself is going away.

### Cleaning up after the fact

A package that already shipped a version dropping a host or a port still has the row and the port claim sitting on every server that installed it. Retire is a no-op where the id was never present, so one maintenance release naming the stale ids in its `up()` covers the whole installed base at once. List the ids in your release notes: any domain the user attached to a host you retire is removed with it, and they will want to know where to reattach it.

## TLS Termination

For an `http` or `ws` binding with `addSsl`, StartOS terminates TLS at the platform edge and proxies plain HTTP to your container. This has two important consequences when your service generates URLs for clients using that TLS wrapper:

**1. Inside the container, requests arrive over HTTP.** A reverse proxy like nginx sees `$scheme == "http"`. With `proxy.addXForwardedHeaders` enabled, the TLS-wrapper leg supplies `X-Forwarded-Proto: https`; configure the application to trust it from StartOS. The plaintext leg supplies no such header. Do not configure in-container HTTPS for an `http`/`ws` binding.

**2. The browser loaded the page over `https://`.** Any URL your service emits for the browser to consume (login redirects, API endpoints in a `config.json`, OAuth callbacks, absolute links in HTML) must use `https://`. If you emit `http://` or derive the scheme from `$scheme`, the browser will block the request as [mixed active content](https://developer.mozilla.org/en-US/docs/Web/Security/Mixed_content).

**Use the configured public origin for browser-facing URLs.** For an HTTPS-only service, use `https://` rather than the container’s `$scheme`:

```nginx
# BAD — $scheme is always "http" inside the container
return 200 '{"api_url":"$scheme://$host/api"}';

# GOOD — match what the browser actually sees
return 200 '{"api_url":"https://$host/api"}';
```

This applies to any configuration file generated in `setupMain` or any runtime response that includes absolute URLs — not just nginx. For a service supporting both HTTP and HTTPS clients, use its trusted-proxy support instead of hardcoding a scheme.

### Application protocols

`addSsl.alpn` is the list of protocols StartOS will answer a client with, chosen from the ones that client asked for. Unset — the usual case — it answers with whatever the client asked for. A client left with nothing is refused; a client that asks for no protocol at all is served as it would be without ALPN.

For an `http`/`ws` container, StartOS answers from that list itself and forwards plain HTTP. Your container never sees the negotiation, so the list is the only thing holding a client to a protocol your container can serve — which is why `protocol: 'http'` and `'ws'` set it to `http/1.1`.

A container serving its own TLS does get a say; see [Rewrapping SSL to a TLS container](#rewrapping-ssl-to-a-tls-container).

## Rewrapping SSL to a TLS container

The guidance above ("do not configure in-container HTTPS") applies when StartOS terminates TLS and forwards plain HTTP — the `http`/`ws` protocols. The `https`/`wss` protocols are different: the container serves its **own** TLS, StartOS terminates the client's TLS at the edge, and then opens a **fresh TLS connection to your container** (a "rewrap"). This happens whenever `addSsl` is set and the protocol's `secure.ssl` is `true`.

On that inner OS→container leg, StartOS validates your container's certificate. By default it requires a certificate signed by the StartOS root CA. A container serving a **self-signed** certificate on the internal bridge will fail that check, so use `addSsl.upstreamCertValidation` to control it:

| Value                      | Behavior                                                                                                 |
| -------------------------- | -------------------------------------------------------------------------------------------------------- |
| _omitted_                  | Validate against the StartOS root CA (default).                                                          |
| `'disable'`                | Skip certificate validation entirely. Appropriate for a self-signed cert on the trusted internal bridge. |
| `{ certificate: '<pem>' }` | Validate against the supplied PEM certificate/chain instead of the root CA.                              |

```typescript
const origin = await multi.bindPort(443, {
  protocol: 'https',
  addSsl: {
    upstreamCertValidation: 'disable', // container serves its own self-signed cert
  },
})
```

> [!NOTE]
> For `{ certificate }`, StartOS connects to the container by IP, so the pinned certificate must be valid for that internal IP (present in its SANs). If it isn't, use `'disable'` instead.

Your container chooses the application protocol here, which is the one thing the rewrap adds to [Application protocols](#application-protocols) above. StartOS offers it whichever of `addSsl.alpn` the client also asked for and answers the client with its choice, so both ends of the connection carry one protocol — a container advertising `h2` is reached over `h2` by a client that asked for `h2`, and one that selects nothing leaves the client with no negotiated protocol, which an HTTP client treats as HTTP/1.1. Leave `alpn` unset unless you need to keep this binding off a protocol your container would otherwise select.

Advertise exactly the protocols your container can serve on its own listener. The client is only ever given one your container selects, so a list narrower than what your container speaks costs clients the better protocol — and a client sharing none of them is refused by your container, which reaches the client as a TLS alert naming the hostname rather than the protocol.

Advertising `h2` is the case to think about twice, and worth re-checking on a container that advertises it today: it has to answer extended CONNECT. It commits your container to serving every HTTP/2 client, including WebSockets. On an `https` or `wss` binding StartOS advertises HTTP/2 extended CONNECT ([RFC 8441](https://www.rfc-editor.org/rfc/rfc8441)) to the client whether or not your container implements it, so a browser opens its WebSocket that way and your container has to answer it. A container that advertises only `http/1.1` keeps those clients on HTTP/1.1, where a WebSocket is an ordinary `Upgrade`.

## Serving Your Own TLS (Passthrough)

There is a third arrangement, distinct from both plain termination and the rewrap: **passthrough**, where your container's certificate reaches the client unmodified. Set `secure: { ssl: true }` with **no** `addSsl`:

```typescript
const origin = await multi.bindPort(10009, {
  protocol: null,
  addSsl: null,
  preferredExternalPort: 10009,
  secure: { ssl: true },
})
```

StartOS still fronts the port with one of its TLS listeners, but that listener pipes the raw TLS stream through instead of terminating it, so nothing about the handshake is rewritten. The container sees the client's real source address when StartOS routes its replies. The listener routes on the client's TLS ClientHello, so the first bytes a client sends must be one: a protocol that opens in plaintext and upgrades in-band is dropped here, and its port is `ssl: false`.

The listener routes by the name the client asks for (its TLS SNI). It answers for the names enabled on the binding — its domains, the server's `.local` and `startos.internal` — and for a client that asks for no name or an IP address. It refuses every other name before the connection reaches your container. A daemon whose certificate carries a fixed name that its clients ask for binds the port `secure: { ssl: false }` instead: StartOS forwards the TCP stream untouched, whatever the name, and the daemon's TLS still runs end to end.

### When to use it

Reach for passthrough only when the rewrap genuinely cannot serve, which is one of two cases:

1. **The client must verify your container's own certificate.** A wallet that pins a certificate carried in a connection URI can only do so if the certificate it pins is the one actually served.
2. **The client must see a protocol your container never selects.** A rewrap hands the client whatever your container chose, so a client that requires one — gRPC-go rejects a connection with no selected ALPN (`missing selected ALPN property`) — is served as long as your container's listener advertises it. Reach for passthrough here only when your container's listener cannot be made to advertise it. LND binds its gRPC interface as a passthrough.

Otherwise prefer TLS termination. HTTP proxying is an independent choice, and applies on the original leg as well as the TLS wrapper:

| Capability                       | HTTP proxy with TLS termination                     | Raw TCP with TLS termination   | Raw TLS passthrough                                       |
| -------------------------------- | --------------------------------------------------- | ------------------------------ | --------------------------------------------------------- |
| Configuration                    | HTTP-family protocol with `addSsl`                  | `protocol: null` with `addSsl` | `protocol: null`, `secure: { ssl: true }`, `addSsl: null` |
| Certificate the client sees      | The device certificate                              | The device certificate         | Your container's                                          |
| Proxy auth (`proxy.auth`)        | Both original and TLS-wrapper legs                  | Not applicable                 | Not applicable                                            |
| `X-Forwarded-*` headers          | Both legs; TLS generates `X-Forwarded-Proto: https` | Not applicable                 | Not applicable                                            |
| ACME on a custom domain          | StartOS obtains and renews it                       | StartOS obtains and renews it  | Your container is the ACME client                         |
| UDP on the TLS port              | Not applicable                                      | Not applicable                 | Not applicable                                            |
| Certificate issuance and renewal | Handled by the platform                             | Handled by the platform        | Yours to handle                                           |

For unproxied service TLS, StartOS preserves the client source IP when it routes the container's replies, including termination and rewrapping. Server-local and bridge clients use the proxy address. StartOS refuses any other connection whose source IP it cannot preserve, so a service must listen on IPv6 as well as IPv4 to accept IPv6 clients on such a binding. Rejection during TLS does not trigger Happy Eyeballs' TCP fallback to IPv4.

### Minting the certificate

`sdk.getSslCertificate` returns a PEM fullchain — leaf, intermediate, StartOS root CA — for the hostnames you name, and `sdk.getSslKey` returns the matching key. Because the chain terminates at the StartOS root CA, a client that already trusts the box validates your certificate without pinning anything.

**The SANs are the whole contract.** Nothing rewrites the handshake, so the certificate must be valid for every address a client actually dials — there is no proxy to paper over a mismatch:

- `startos.internal` and `sdk.getOsIp` (`10.0.3.1`) — the bridge, where other services reach you
- `127.0.0.1` — your own subcontainers, which share the service's network namespace
- `sdk.getContainerIp` — the container itself
- **every address the interface is published at** — LAN IPs, the server's `.local` name, private and public domains, and any onion a plugin has exported

Those internal names are half the set, and naming only them is the mistake to avoid: an off-box client dialing the LAN address or the `.local` name gets a certificate matching none of them. Take the external half from the **binding**, so it follows the addresses the operator adds and removes:

```typescript
export const setupCerts = sdk.setupOnInit(async effects => {
  const served = await sdk.host
    .getOwn(effects, 'grpc', host =>
      host
        ? utils
            .filledAddress(host, { hostId: 'grpc', internalPort: 10009, username: null, scheme: null, sslScheme: null, suffix: '' })
            // everything except the WAN IPv4, which the box does not hold
            .matchesAny([{ visibility: 'private' }, { exclude: { kind: 'ipv4' } }])
            // nothing dials loopback or link-local; 127.0.0.1 is added below
            .filter({ exclude: { kind: ['localhost', 'link-local'] } })
            .hostnames.map(h => h.hostname)
        : [],
    )
    .const()

  const hostnames = ['startos.internal', await sdk.getContainerIp(effects).const(), '127.0.0.1', await sdk.getOsIp(effects), ...served]
  const cert = (await sdk.getSslCertificate(effects, hostnames).const()).join('')
  const key = await sdk.getSslKey(effects, { hostnames })
  await writeFile('/media/startos/volumes/main/tls.cert', cert)
  await writeFile('/media/startos/volumes/main/tls.key', key)
})
```

**Read the addresses off the binding, never off an exported interface.** They belong to the binding: `utils.filledAddress` looks the binding up by `internalPort` and derives the hostnames from it, and the `AddressInfo` you pass supplies nothing else unless you call `toUrl`/`format`. An interface is a _view_ of that list, and it disappears whenever a `setupInterfaces` pass does not export it — a handler that skips an export while a credential file is missing, or returns early when a config reads as null, revokes it (see [Conditional exports](#conditional-exports)). Walking `host.bindings[…].interfaces[…]` and falling back to `[]` therefore turns "I cannot see the interface right now" into "this host has no addresses", which silently narrows the certificate.

That distinction has teeth because reissuing the certificate restarts the service: a SAN set that collapses takes the daemon down with it.

`getSslCertificate` signs an IP the **box itself holds** — one in the container bridge subnet, or an address on one of the server's own gateways. A WAN IPv4 fails the whole call because that address belongs to the router, not to you; an IPv6 GUA is configured on the box and is signed. See [Narrowing the set](main.md#narrowing-the-set) for why that exclusion is a union rather than a two-field `exclude`.

Read the container IP with `.const()` rather than `.once()`: a container that comes back on a new IP must reissue the certificate, or every client dialing the old one fails verification.

Most daemons read their TLS pair once at startup, so reissuing the file is only half the job — something has to restart the service, or it keeps serving the old certificate against the new address set. Whatever you key that restart on must not blink: a value that momentarily reads empty will restart the daemon for nothing, and if the restart can feed back into the value, it will not converge.

> [!WARNING]
> Do **not** add a `<package-id>.startos` DNS name to the SANs. That overlay DNS is deprecated and slated for removal, and it resolves to the container IP rather than the bridge — so it bypasses the platform entirely. Dependents reach you through the bridge; see [Service-to-Service Networking](service-to-service.md).

A passthrough port carries its external port in `net.assignedSslPort`, the same as an `addSsl` port — which of the two fields is populated says whether the port speaks TLS, not who terminates it. Dependents should read neither field directly; `sdk.host.getBridgeAddress` resolves the binding's derived address and is correct under every arrangement on this page.

## Choosing `secure`

On a raw-TCP binding (`protocol: null`), `secure` says whether the protocol is safe to expose, as it is, on networks StartOS does not trust — the LAN and the internet — and `ssl` says whether it does that with TLS from its first byte:

| `secure`         | The protocol                                                                                                                                                                                            | Where StartOS publishes the port                                                                                                                                                                                                     |
| ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `null`           | Is not safe to expose on its own                                                                                                                                                                        | Only where StartOS trusts the path: the server itself — your subcontainers and other services — and a gateway marked secure, which none is by default. Never on the internet, so off-box clients reach the service through `addSsl`. |
| `{ ssl: false }` | Is secure without TLS from its first byte: it encrypts some other way (SSH, LND's peer protocol, or TLS negotiated after a plaintext opening, like Postgres), or it is safe to expose unencrypted (DNS) | As a plain port, on every address the user enables — LAN and public alike.                                                                                                                                                           |
| `{ ssl: true }`  | Speaks TLS from its first byte                                                                                                                                                                          | On every address the user enables, as a TLS port. With `addSsl: null`, StartOS passes the TLS through to your container — see [Serving Your Own TLS](#serving-your-own-tls-passthrough).                                             |

## Listening on IPv4 and IPv6

**A daemon behind a binding without `proxy` must listen on IPv6 as well as IPv4.** That is raw TCP — with or without `addSsl` — and TLS passthrough. On every port of such a binding, StartOS connects to your container in the client's own address family: an IPv6 client, LAN or public, reaches the container's IPv6 address on the internal port. A daemon bound to `0.0.0.0` refuses every IPv6 connection, so each IPv6 address the user sees for the interface is dead.

Bind the wildcard both families answer on: `::` (or `[::]:<port>`), which accepts IPv4 too unless the daemon sets `IPV6_V6ONLY`, or the daemon's own all-families form — lightningd's empty host, `bind-addr=:9735`. Spellings differ per daemon, and some accept only an IPv4 literal; check its documentation, and where it has a separate IPv6 option, set that as well.

A single dual-stack socket presents IPv4 clients to the daemon as IPv4-mapped addresses (`::ffff:192.0.2.1`). Where the daemon compares client addresses against stored or configured IPv4 data — bans, allowlists, account IP locks — bind IPv4 and IPv6 as separate sockets if it offers that, rather than one `::` socket.

When the daemon cannot listen on IPv6 at all, or only on a single dual-stack socket that would break those comparisons, leave it on IPv4 and say so in `README.md`: the interface listens on IPv4 only because of the upstream limitation, StartOS still lists its IPv6 addresses, and connections to them are refused. Don't add a relay in front of it — an IPv4 socket cannot receive an IPv6 client's address, so every IPv6 client would reach the daemon as the relay.

An HTTP-proxied binding, with or without `addSsl`, reaches your container over IPv4, so a `0.0.0.0` listener behind it loses nothing.

## Authenticating at the Proxy

Gate an HTTP-proxied binding with HTTP authentication by setting `proxy.auth`. The OS reverse proxy validates the `Authorization` header on every incoming request _before_ forwarding it to your container. Requests that fail get `401 Unauthorized` with a `WWW-Authenticate` challenge and are not forwarded. You do **not** need to build auth into the service or run a sidecar proxy to gate the addresses StartOS publishes.

> [!WARNING]
> The gate guards the proxy, not your container. Every service on the server shares one bridge, so another service can still dial your container's own IP and reach the port directly, ungated. Treat `proxy.auth` as protection from the network, not from other services: where the app holds something worth stealing (keys, funds, admin over another service), keep the app's own login on as well. Bind listeners used only by your own daemons to loopback; ports consumed by other services or off-server clients must listen on the container's bridge addresses, including raw TCP, UDP and TLS-passthrough ports without an HTTP proxy (see [Service-to-Service Networking](service-to-service.md)).

`auth` takes a `ProxyAuth`, which is one of two shapes:

```typescript
// Basic — one or more username/password pairs; any match passes
const uiOrigin = await uiMulti.bindPort(uiPort, {
  protocol: 'http',
  proxy: {
    auth: {
      type: 'basic',
      credentials: password ? [{ username: 'admin', password }] : [], // empty admits nobody
      realm: null, // advertised in the WWW-Authenticate challenge; defaults to "StartOS"
    },
  },
})

// Bearer — any of the listed tokens is accepted as `Authorization: Bearer <token>`
const apiOrigin = await apiMulti.bindPort(apiPort, {
  protocol: 'https',
  proxy: {
    auth: { type: 'bearer', tokens: [apiToken], realm: null },
  },
})
```

| `ProxyAuth` field     | Type                            | Description                                                                                                                                                          |
| --------------------- | ------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `type`                | `'basic'` \| `'bearer'`         | The auth scheme the proxy enforces.                                                                                                                                  |
| `credentials` (basic) | `Array<{ username, password }>` | Accepted pairs. Any match passes. The matched `username` is forwarded upstream as `X-Forwarded-User`.                                                                |
| `tokens` (bearer)     | `Array<string>`                 | Accepted bearer tokens. Any match passes.                                                                                                                            |
| `realm`               | `string` \| `null`              | Realm advertised in the 401 `WWW-Authenticate` challenge. Defaults to `"StartOS"`. Use a stable realm across bindings that share credentials so browsers reuse them. |

The gate applies to every HTTP request on both the original and TLS-wrapper legs, including bridge and other enabled plaintext addresses, whenever HTTP proxying is enabled. With Basic authentication, a WebSocket or other upgrade request, or one using any method other than `GET`, `HEAD`, `OPTIONS` or `TRACE`, gets `403 Forbidden` when its `Origin` differs from the connection's scheme, host or effective port, or its `Sec-Fetch-Site` is anything but `same-origin` or `none`, so a page on another site cannot reuse the browser's cached credentials. A request carrying neither header passes, as does `Origin: null` alongside `Sec-Fetch-Site: same-origin`. Bearer gates admit valid tokens regardless of `Origin` or `Sec-Fetch-Site`. Omitted ports mean `80` for plaintext connections and `443` for TLS connections, independently of forwarded-header generation.

**The gate covers every address the binding publishes, including its plaintext [bridge address](./service-to-service.md#the-host-bridge).** A service that depends on you is challenged like any other client, so if one must reach a gated binding, give it a credential — see [Admitting dependent services](#admitting-dependent-services).

> [!NOTE]
> The `username` field on `createInterface` is unrelated to this gate — it only embeds a username in the _displayed_ URL (e.g. `https://user@host/`). The enforced credential check is `proxy.auth`.

### Generating and rotating credentials

Don't hard-code the password. Generate it at install time and let the user rotate it through an action. Store the credential in a [file model](./file-models.md) such as `store.json` and read it reactively in `setupInterfaces` — when the action rewrites the stored value, `setupInterfaces` re-runs and the proxy picks up the new credential automatically:

```typescript
export const setInterfaces = sdk.setupInterfaces(async ({ effects }) => {
  const password = await storeJson.read(s => s.uiPassword).const(effects)

  const uiMulti = sdk.MultiHost.of(effects, 'ui-multi')
  const uiOrigin = await uiMulti.bindPort(uiPort, {
    protocol: 'http',
    proxy: {
      auth: { type: 'basic', credentials: password ? [{ username: 'admin', password }] : [], realm: null },
    },
  })

  const ui = sdk.createInterface(effects, {
    name: i18n('Web UI'),
    id: 'ui',
    description: i18n('The web interface'),
    type: 'ui',
    masked: false,
    schemeOverride: null,
    username: null,
    path: '',
    query: {},
  })

  return [await uiOrigin.export([ui])]
})
```

Seed `uiPassword` with a generated value during [install init](./init.md) so the gate is active from first start, and pair it with a `reset-password` action that rewrites the stored value and surfaces it to the user once. See [Reset Password](./recipe-reset-password.md).

### Admitting dependent services

A dependent can't run your action or read your `store.json`, so it needs a machine key it can fetch for itself. Generate one in [init](./init.md) whenever it is missing, and publish it on a `public` volume that dependents mount read-only. Declare the volume in the manifest (`volumes: [..., 'public']`) and add it to [backups](./recipe-backups.md), so a restore doesn't strand every dependent on a new key:

```typescript
// fileModels/credentials.json.ts
export const credentialsJson = FileHelper.json({ base: sdk.volumes.public, subpath: 'credentials.json' }, z.looseObject({ apiKey: z.string().optional().catch(undefined) }))

// init/initializeService.ts
const apiKey = await credentialsJson.read(c => c.apiKey).const(effects)
if (!apiKey) {
  await credentialsJson.merge(effects, { apiKey: utils.getDefaultString({ charset: 'a-z,A-Z,0-9', len: 32 }) }, { allowWriteAfterConst: true })
}
```

Then admit the key at the gate in the scheme the dependent's client can send.

**If the gate already takes that scheme, add the key to its list.** A Bearer gate whose users mint tokens through an action takes the published key alongside them:

```typescript
const apiKey = await credentialsJson.read(c => c.apiKey).const(effects)
const userTokens = (await storeJson.read(s => s.apiKeys).const(effects)) ?? []

await sdk.MultiHost.of(effects, apiHostId).bindPort(apiPort, {
  protocol: 'http',
  proxy: {
    auth: {
      type: 'bearer',
      tokens: [...(apiKey ? [apiKey] : []), ...userTokens.map(k => k.token)],
      realm: null,
    },
  },
})
```

**If it doesn't, bind a second host on the same internal port.** A binding takes exactly one `ProxyAuth`. When browsers need Basic and the dependents' clients only send Bearer — an OpenAI-compatible API is the usual case — the two can't share a host. Keep the browser interface on its host and bind a key-gated host beside it once the key exists. Leave it [bridge-only](service-to-service.md#exposing-a-bridge-only-port) when only dependents use it; export an `api` interface when off-server clients also need it:

```typescript
if (apiKey) {
  const apiOrigin = await sdk.MultiHost.of(effects, apiKeyHostId).bindPort(apiPort, {
    protocol: 'http',
    proxy: { auth: { type: 'bearer', tokens: [apiKey], realm: null } },
  })
  receipts.push(await apiOrigin.export([api])) // `type: 'api'`
}
```

Export the key-gated host id and internal port from `startos/utils.ts`, where dependents import them. Read the key with `.const()` in `setupInterfaces`, so an action that rotates it rebinds the gate without restarting the daemon.

Reading the key from the other side is in [Reaching a gated dependency](./service-to-service.md#reaching-a-gated-dependency).
