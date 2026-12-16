# AGENTS.md — shared-libs/ts-modules

Agent/dev instructions for `shared-libs/ts-modules` — the directory of shared TypeScript modules: the two Angular libs `@start9labs/shared`, `@start9labs/marketplace`, and the non-Angular `@start9labs/start-core` (`start-core/` — the SDK's core types/ABI/effects/OS bindings, consumed by web and bundled into the SDK; it has its own `Makefile`/`package.json` and builds outside the Angular workspace). The Angular workspace root config (`angular.json`, `package.json`, `tsconfig.json`) lives at the repo root. `CLAUDE.md` is a one-line `@AGENTS.md` import. See `ARCHITECTURE.md` for structure.

## Layout

- **The workspace root is the repo root.** `angular.json`, `package.json`, `tsconfig.json` all live at the repo root. The Angular libs `shared/` and `marketplace/` live here, alongside the non-Angular `start-core/` (`@start9labs/start-core`), which has its own `Makefile`/`package.json` and is built separately (not part of the Angular workspace).
- **Apps live elsewhere.** `ui` → `../../projects/start-os/web/ui`, `setup-wizard` → `../../projects/start-os/web/setup-wizard`, `start-tunnel` → `../../projects/start-tunnel/web`, `start-wrt` → `../../projects/start-wrt/web`, `brochure-marketplace` → `../../projects/brochure-marketplace`. Editing app code means editing those dirs even though `ng`/`tsc` are run from the repo root.
- i18n dictionaries: `shared/src/i18n/dictionaries/`.
- The catalog of what `shared`, `marketplace` and `start-core` offer apps is in the repo-root [`FRONTEND.md`](../../FRONTEND.md); update it when a library's exports change.

## Build & test (run from the repo root)

```sh
npm ci
npm run build:deps           # MUST run first after install — builds the file: deps (@start9labs/start-core, patch-db client)
npm run check                # type-check all projects; or check:shared / check:ui / etc. for one
make -C shared-libs/ts-modules/start-core test   # jest; start-core only, see Gotchas
make web-format              # prettier; make web-format-check for CI
npm run start:ui             # mock dev server (needs config.json — cp shared-libs/ts-modules/config-sample.json config.json)
npm run build:ui             # prod build of a single app
```

## Gotchas

- `@start9labs/start-core` and `patch-db-client` are `file:` deps built by `build:deps`; a fresh checkout won't type-check until you run it.
- `start-core` and the patch-db client build CommonJS and ESM. Preserve both module builds when updating either.
- `npm run check:rpc-clients` includes production OS/Tunnel PatchDB source lifecycle cases with real Angular authentication/signal scheduling, RxJS and the PatchDB consumer. Network and server-availability feeds are controlled test boundaries.
- `start-core` has a jest suite in `start-core/lib/test/`, run by `make -C shared-libs/ts-modules/start-core test` and reached by the root `make test` in CI. The Angular libs use focused `node:test` tests for state logic (`check:shared` runs the icon loading-state tests, `check:marketplace` the compatible-version selection, registry-picker and package-filter tests); `npm run check` (tsc, strict + strictTemplates) plus a successful `build:*` is the verification bar. `check:ui` also runs focused `node:test` OS-update sequencing tests against the service and caller methods with Angular DI and real PatchDB; it does not render templates.
- `shared-libs/crates/patch-db` is a first-party crate; `build:deps` runs `npm ci && npm run build` inside its `client/` directory.
- **`brochure-marketplace` (`../../projects/brochure-marketplace`) is a public website, not an embedded OS app.** It's the marketplace front at marketplace.start9.com and **auto-deploys on merge to `master`** (`.github/workflows/deploy-brochure.yml`) — `ui` and `setup-wizard` ship inside the OS image; `start-tunnel` ships inside `tunnelbox`, and `start-wrt` ships embedded in the `startwrt` binary. brochure consumes the same source `shared`/`marketplace` libs as the other apps.

## Configure `config.json`

```sh
cp shared-libs/ts-modules/config-sample.json config.json
```

- By default, "useMocks" is set to `true`.
- Use "maskAs" to mock the host from which the web UI is served. Valid values are `tor`, `local`, `localhost`, `ipv4`, `ipv6`, and `clearnet`.
- Use "maskAsHttps" to mock the protocol over which the web UI is served. `true` means https; `false` means http.

## Development Server

You can develop using mocks (recommended to start) or against a live server. Code changes will live reload the browser. With mocks, the StartOS UI, StartTunnel and StartWRT start logged in (`AUTH_KEY_ENROLL_ON_LOAD`); logging out reaches the login page, which accepts any password.

### Using mocks

```sh
npm run start:setup
npm run start:ui
```

### Mock servers under a sub-path

Each app has a `make` recipe that installs and builds its dependencies, then serves it on mocks with no `config.json` edits: `start-os-ui-mock`, `start-os-setup-wizard-mock`, `start-tunnel-ui-mock`, `start-wrt-ui-mock` and `brochure-marketplace-mock`. `HOST` sets the listen address (default `localhost`), `PORT` the port and `BASE_PATH` (leading and trailing slashes) the path the app is served under. The recipes need only Node 24, Make and git. The `mock` configuration of each app in `angular.json` swaps the generated config for its committed sample.

The root `helix.json` declares these recipes for Helix's PR-review Mock UI tab. Helix runs each `cmd` in a `node:24` container (or the entry's `image`) with the repo mounted as the working directory and a minimal environment, interpolating `{{ port }}` and `{{ base_path }}`. It publishes that port on the host's loopback, so the server listens on `HOST=0.0.0.0`, and proxies the app under the base path with `<base href>` rewritten to it. Add an app there when it gains a mock recipe.

Apps must work under any base path: reference assets relative to the base (`assets/…`), never root-absolute (`/assets/…`). Every app's `externalDependencies` includes `assets/*`, leaving stylesheet `url(assets/…)` for the browser to resolve against `<base href>`.

### Proxying to a live server

1. In `config.json`, set "useMocks" to `false`, and set `ui.api.signAs` to the server's hostname or IP (e.g. `"demo.local"`). Requests are signed for the server they address, and the server rejects a signature for `localhost` from another machine.

2. Copy the proxy config to the repo root:

```sh
cp shared-libs/ts-modules/proxy.conf-sample.json proxy.conf.json
```

3. Replace every instance of `<CHANGE_ME>` with the same hostname or IP. Keep `ws: true` and the trusted upstream `Origin` header for RPC and continuation upgrades; startup WebSockets require the Origin to match the upstream Host and scheme.

4. Start the proxy dev server:

```sh
npm run start:ui:proxy
```

### Inspecting RPC traffic

Browser RPC is encrypted inside a WebSocket session, so the network tab shows only ciphertext. In the browser console, run `rpcLog.enable()` to print each decrypted request, reply and stream frame. The setting persists in local storage across reloads for 30 minutes (`rpcLog.enable(minutes)` sets another duration) or until `rpcLog.disable()`. Logged parameters include secrets such as passwords.

## Translations

The shared dictionaries live in `shared/src/i18n/dictionaries/`. `en.ts` maps
English keys to numeric IDs; each other dictionary maps those IDs to translated
strings. Add a key at the next available ID and supply a real translation in
every dictionary. Run `npm run check:i18n`.

An app that loads its own dictionaries through `I18N_LOADER` also provides its
English-to-ID map as `I18N_IDS`, or shared components look up shared IDs in its
dictionaries. Its dictionaries then carry every shared string it renders.

For a new language, add its dictionary, extend `loadDictionary` and the Taiga
language loader in `shared/src/i18n/i18n.providers.ts`, and update `languages`
and `LANGUAGE_TO_TUI` in `shared/src/i18n/i18n.service.ts`. Add its language-name
key and translations across the dictionaries. Coordinate matching backend
locale support and the product-local StartTunnel/StartWRT dictionaries.
