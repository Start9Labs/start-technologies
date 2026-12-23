# AGENTS.md — start-sdk

The TypeScript SDK (`@start9labs/start-sdk`) for building StartOS service packages. Lives at `projects/start-sdk/` inside the start-technologies monorepo. One npm package plus the packaging build wrapper and the packaging mdbook. `CLAUDE.md` is a one-line `@AGENTS.md` import.

This file is **both** the contribution guide and the agent/dev operating rules for this scope — how to set up, build, test, and release the SDK, plus the gotchas. See [`ARCHITECTURE.md`](ARCHITECTURE.md) for how the SDK is structured — modules, data flow, the build pipeline, and the design patterns (builder chains, effects-as-capabilities, manifest type threading). If you are building a service package _using_ the SDK rather than developing the SDK itself, you want the [packaging docs](https://docs.start9.com/packaging).

## Prerequisites

Node.js v22+ (nvm recommended), npm, and GNU Make.

## Layout

- `lib/` — `@start9labs/start-sdk`: developer-facing facade (`StartSdk`), daemons, health checks, backups, file helpers, subcontainers, i18n, triggers. Imports core types, OS bindings, ABI, `Effects`, ExVer parser, actions/input builders, interfaces, dependencies, s9pk reader from `@start9labs/start-core` (`shared-libs/ts-modules/start-core/`).
- `dist/` — build output (generated; what publishes to npm). **`@start9labs/start-core` is the only `bundleDependencies` entry**, because it is a `file:` dependency that is never published and so nothing downstream could resolve it. Keep it that way: anything else added to that array reaches consuming packages as an `inBundle` entry that neither `overrides` nor `npm audit fix` can touch, which makes an SDK release the only way to clear an advisory against it. The package toolchain — `typescript`, `prettier`, `eslint`, `typescript-eslint`, `@vercel/ncc`, `@types/node` — ships as ordinary `dependencies` that hoist into each package's own `node_modules`, which is what lets a packager override one and what puts `tsc`/`tsserver` where an editor looks for them. **Container-runtime consumes the built `dist/`, not the source.**
- `Makefile` — build orchestration for the SDK itself.
- `check-consumers.sh` — type-checks service packages against the built `dist/` and the last published version, and fails on any error the build introduces.
- `unpublished-sdk.mjs` — supplies a built SDK tarball (`make start-sdk.tgz`) to npm before publication. Published versions use the upstream registry's metadata and tarball. The shared package CI's `install-package-deps` action builds from `master` when an SDK lock entry has no integrity hash and the registry reports that version missing; Helix's alpha workspaces also use this overlay.
- `install-package-deps.mjs` — installs a service package's dependencies for the shared package CI's `install-package-deps` action and for local builds: an SDK pin without an integrity hash with its dependencies resolved afresh, through `unpublished-sdk.mjs` while npm does not serve it, and on a `preview` or `preview/<base>` branch each git dependency requested at `next` or `next/<base>` at its own `preview` or `preview/<base>` branch. It restores `package.json` and `package-lock.json` afterwards.
- `relock-sdk.mjs` — rewrites a service package's SDK lock entries from npm once it serves a version the lock pins without an integrity hash. [`preview-sdk-relock.yml`](../../.github/workflows/preview-sdk-relock.yml) runs it on every package `preview` and `preview/<base>` branch.
- `sdk-pin.mjs` — the SDK pin, lock-entry and unpublished-build helpers `install-package-deps.mjs` and `relock-sdk.mjs` share.
- `s9pk.mk`, `check-cli.mjs`, `pack.mjs`, `tsconfig.base.json` — build plumbing shipped _inside_ the published package for service packages to `include`/`extends`. Marked DO NOT EDIT in the consuming-package contract; edits here change the contract for every package.
- `docs/` — the "Service Packaging" mdbook (`book.toml`), published at docs.start9.com/packaging. Also carries `package-template/` and the workspace agent context. See [Docs](#the-docs-mdbook).
- `changelog/` — pending release fragments; `CHANGELOG.md` — generated release history.

## Build & test (run from `projects/start-sdk/`)

| Command                       | What                                                                                                                                                |
| ----------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| `make node_modules`           | `npm ci`                                                                                                                                            |
| `make bundle`                 | build only: build `@start9labs/start-core` (prerequisite), compile SDK → `dist/`. Deliberately does **not** run `test` or `check-fmt` — see Gotchas |
| `make test`                   | build-tool script tests + jest                                                                                                                      |
| `make check`                  | `tsc --noEmit`                                                                                                                                      |
| `make fmt` / `make check-fmt` | Prettier write / check on all `.ts`                                                                                                                 |
| `make link`                   | build + `npm link` from `dist/` for local package testing                                                                                           |
| `make start-sdk.tgz`          | build + `npm pack` of `dist/`, the tarball `unpublished-sdk.mjs` serves                                                                             |
| `make clean`                  | remove `dist/`, `node_modules`, generated test output                                                                                               |
| `make publish`                | the raw npm step only — **not** how you cut a release (see Gotchas)                                                                                 |

SDK tests are jest + ts-jest, Node only (no browser). Test files use `.test.ts` and are excluded from compilation via `tsconfig.json`. `make test` also runs the build-tool script fixtures with Node's native test runner (`node --test tests/*.test.mjs`). Run one with `npx jest --testPathPatterns=host`. The bundled `@start9labs/start-core` has its own suite and build: `cd ../../shared-libs/ts-modules/start-core && make test` (or `make dist`). The ExVer parser is generated from that lib's `lib/exver/exver.pegjs` via Peggy (`make` runs this for you).

Root `make start-sdk-test` also builds the SDK and checks editor documentation through generated core types and bundled SDK declarations.

Both packages are strict TypeScript, ES2021 target, CommonJS output. [`ARCHITECTURE.md`](ARCHITECTURE.md#build-pipeline) covers what the build actually does.

## Testing SDK changes against a service package

No publish needed — build and link:

```bash
make link                        # from projects/start-sdk/
npm link @start9labs/start-sdk   # from your service package
```

This symlinks the built `dist/` into your global `node_modules`, so the package picks up local SDK changes.

To pin an unpublished SDK version in a package, follow [Pinning an SDK that npm does not serve yet](docs/src/maintaining-a-package.md#pinning-an-sdk-that-npm-does-not-serve-yet). Package CI builds of a `preview` or `preview/<base>` branch use the alpha `start-cli`. The release workflow uses the released CLI and plain `npm ci`.

## Cutting a release

The SDK is a first-class project of the monorepo-wide release tool, [`scripts/manage-release.sh`](../../scripts/manage-release.sh) (the `npm` kind). The version is read from `package.json`; the git tag / GitHub release is `start-sdk/v<version>`. Only `dist/` ships to npm (compiled JavaScript, declarations, bundled dependencies, package metadata).

1. Bump `package.json`, add the matching changelog fragment with its explicit `release-notes` selection, and run `make sync-template` to move the [package template](docs/package-template)'s `@start9labs/start-sdk` pin to the same version. Release-note files may be omitted; add one only for necessary notices under the root release-note rules. Highlights and Security compile from fragments, without a maintained release summary. Land release inputs together on `master`. `pre-check` enforces the match, so a stale pin fails the release before anything is tagged or published. Packaging workspaces track `live-docs`, so changing `master` does not update their template; the SDK tag advances it.
2. Type-check every package you have checked out against the build:

   ```bash
   make bundle
   ./check-consumers.sh ~/path/to/workspace/*-startos   # each a checkout with node_modules installed
   ```

   Every error it reports is package code the release breaks. Fix the SDK, unless the stricter type is a decision: then the release notes' `## Important` says what packages must change, and the packaging guide documents the new shape. The SDK's own `tsc` and tests cannot catch this, because nothing inside the SDK calls its public API.

3. Cut the release from the repo root (needs `gh` and an npm login with publish rights):

   ```bash
   ./scripts/manage-release.sh release start-sdk
   ```

   This runs pre-check → draft the GitHub release with the picked, edited, and translated notes → tag → publish the GitHub release → `npm publish`. It prompts for your npm 2FA one-time password at publish time; `OTP=…` skips the prompt.

The step order is deliberate: everything idempotent runs _before_ the one irreversible step. See the Gotcha below for why that matters, and never publish with `make publish`.

### Backfilling a release

If a version reached npm without a tag and release, cut them after the fact with the individual subcommands. The commit to tag is the one the published tarball was built from, which npm records:

```bash
npm view @start9labs/start-sdk@<version> gitHead

VERSION=<version> COMMIT=<sha> ./scripts/manage-release.sh create-gh-release start-sdk
VERSION=<version> COMMIT=<sha> ./scripts/manage-release.sh tag start-sdk
VERSION=<version> ./scripts/manage-release.sh publish-gh-release start-sdk
```

If that commit never landed on `master` (e.g. the publish was cut from an unmerged branch), merge it first and tag the resulting `master` commit instead — verify its shipped subtree matches the published tarball rather than assuming it does.

## Gotchas

- **Releasing is `./scripts/manage-release.sh release start-sdk`, not `make publish`.** The pipeline is pre-check → draft GitHub release → tag → publish GitHub release → `npm publish`, in that order because npm publish is the one step that can never be redone. `make publish` is _only_ that last step: run it on its own and the version lands on npm with no git tag and no GitHub release, and the normal flow can't recover (pre-check then refuses the version, and npm won't republish it). 2.0.4 and 2.0.5 shipped this way and had to be backfilled. See [Cutting a release](#cutting-a-release) above, which also documents the backfill.
- **Version bumps pair with fragments.** Follow the root changelog rules; `package.json` owns the SDK version. Release-note files are optional notices; Highlights and Security come from the fragments picked at release under the root release-note rules.
- **`make bundle` verifies nothing.** It builds `dist/` and stops — `test` and `check-fmt` are deliberately not prerequisites (consumers like the OS build would otherwise re-run jest every build). Run `make test` and `make check-fmt` explicitly. And `check-fmt` is `npx prettier "**/*.ts" --check` — TypeScript only. The CI gate is repo-root `prettier --check .` across every file type, so a CHANGELOG or docs edit that passes here still breaks master.
- **Whether package code spells out every field is decided per type, never by regeneration.** Where packages fill a type in — an action handler's return, a manifest field, a builder or effect argument, a `T.*` name they annotate values with — `FooInput` accepts omitted defaults and `Foo` requires every field. Action results take `Foo`, as `docs/src/actions.md` documents; manifests and notifications take `FooInput`, and `lib/types.ts` in start-core maps `T.DeviceFilter` to its input form. A Rust field that gains a default changes `Foo` without any SDK file changing, so run `check-consumers.sh` after every binding regeneration, not only before a release.
- **Consumers read the built output.** After editing the SDK or `@start9labs/start-core`, run `make bundle` before checking container-runtime.
- **SDK vs start-core:** types/ABI/OS-bindings/low-level → `@start9labs/start-core` (`shared-libs/ts-modules/start-core/`); developer-facing wrappers/runtime helpers → the SDK's `lib/`. A new start-core export must be re-exported from `lib/index.ts` or exposed via `StartSdk.build()`.
- **OS bindings** (`shared-libs/ts-modules/start-core/lib/osBindings/`) mirror Rust types in `shared-libs/crates/start-core`; regenerate/update them when the Rust side changes.
- **Volume packaging checks the resulting archive.** `pack.mjs` verifies the packed `manifest.json` preserves the compiled capability and deletes failed outputs. Version checks alone cannot identify support in OS-bundled builds of an unreleased CLI version.
- **Editing `s9pk.mk` / `tsconfig.base.json` changes every package's build** — they ship in the published package. Treat as a public contract.
- **The package template pins the SDK and ships no lockfile.** [`docs/package-template/`](docs/package-template)'s `package.json` declares the `@start9labs/start-sdk` version scaffolded packages build against; `make sync-template` moves that pin to the current version and `pre-check` holds it at the release being cut. It deliberately commits **no** `package-lock.json` — `s9pk init-package` runs `npm install`, so each scaffold generates its own lock (which the packager then commits); a committed template lock is a generated artifact that only rots out of sync with the pin. `pre-check` rejects a re-committed template lockfile.
- Formatting uses the root `.prettierrc.json` and `.prettierignore`; run the repo-wide check from the root.

## Docs

`README.md` (overview + quickstart), `ARCHITECTURE.md` (modules + data flow), `CHANGELOG.md`, and this file (contribute + operate). The packaging mdbook in `docs/` is the developer-facing reference.

### The `docs/` mdbook

Authoring conventions shared by every book in the monorepo — mdBook/mdbook-tabs versions, admonitions, tabs, `SUMMARY.md`, the shared `theme/` symlink, cross-book links — live in [`projects/start-docs/AGENTS.md`](../start-docs/AGENTS.md). Read it before editing pages. What is specific to _this_ book:

- **`docs/src/agent-context.md` ships to every packager.** `start-cli s9pk init-workspace` symlinks it in as each workspace's `AGENTS.md` (the `AGENTS_SYMLINK_TARGET` const in [`shared-libs/crates/start-core/src/s9pk/init.rs`](../../shared-libs/crates/start-core/src/s9pk/init.rs)). A workspace tracks `live-docs`, so an edit reaches packagers on their next sync once it is on that branch — immediately for a fix PR'd to `live-docs`, at the next SDK release for one that lands on master. It is an always-on context file first and a book page second: keep it a lean map that points at pages, never a place to inline detail. **Moving or renaming it breaks every existing workspace symlink** — update the const in the same change. The same holds for `docs/skills/`, which `init-workspace` links at the workspace's `.claude/skills` and `.agents/skills` (`SKILLS_SUBPATH` in the same file).
- **`docs/skills/` is the packaging skills — guide content, not a book.** mdBook builds `src/` alone, but a skill change routes like a page: a fix to what is published goes to `live-docs` by PR and reaches every workspace and helix on their next sync; one that accompanies code rides that code's release. Its readers point here — `init-workspace`'s workspace links and helix's guide checkout — so no product tag is involved in publishing a skill, and nothing at the repo root refers to it. A skill is reached through a packaging workspace, never installed on its own: it cannot build, pack, or scaffold outside one.
- **`docs/package-template/` is live code, not an illustration.** `s9pk init-package` copies it verbatim, interpolating `{{id}}` and `{{name}}` (escaped for TypeScript string literals in `.ts` files) and skipping `node_modules/`, `.git/`, and `javascript/`. Keep it buildable; a broken template breaks every new package. Its `.github/workflows/` are a hand-maintained mirror; `.forgejo/workflows/` is generated from them alongside the shared Forgejo CI. The sibling `docs/gitea-workflows/` contains generated self-contained jobs that packagers opt into by copying them from `master` into their repo's `.gitea/workflows/`; it stays outside the scaffold. See the repo-root `AGENTS.md` § Coupled changes.
- **Recipes name constructs; reference pages teach them.** Code examples belong on reference pages. A new `recipe-*.md` needs an entry in the intent table in `docs/src/recipes.md`, not just in `SUMMARY.md`.
- **Teach with generic examples; don't point at packages.** No link to a package repo, no path or symbol inside one, no claim about how a named package does something: packages change on their own schedule, and nothing checks this guide when they do. Name a package only where the guidance is impossible without it, and then only one Start9 maintains, never a community package.
- **Verify SDK claims against `lib/`, not against the prose.** This guide has shipped confidently-worded semantics that were wrong. Before documenting what a call does, read it.
