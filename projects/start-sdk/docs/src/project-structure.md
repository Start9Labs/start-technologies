# Project Structure

Every StartOS service package follows a standard directory layout. This page documents the purpose of each file and directory in the project.

## Root Directory Layout

A StartOS package follows this organizational pattern:

```
my-service-startos/
├── .forgejo/
│   └── workflows/          # Forgejo variants of the five workflows below
├── .github/
│   └── workflows/
│       ├── build.yml          # PR checks; .s9pk build on dispatch
│       ├── pr-retarget.yml    # Recheck when a PR's base changes
│       ├── tagAndRelease.yml  # Version check, tag, and release on merge
│       ├── release.yml        # Release on manual tag push
│       └── syncNext.yml       # Carry the base branch onto `next` on merge
├── assets/                 # Supplementary files (required, can be empty)
│   └── .gitkeep
├── startos/                # Primary development directory
│   ├── actions/            # User-facing action scripts
│   ├── fileModels/         # Type-safe config file representations
│   ├── i18n/               # Internationalization
│   │   ├── index.ts        # setupI18n() call (boilerplate)
│   │   └── dictionaries/
│   │       ├── default.ts  # English strings keyed by index
│   │       └── translations.ts  # Translations for other locales
│   ├── init/               # Container initialization logic
│   ├── manifest/           # Static service metadata
│   │   ├── index.ts        # setupManifest() call
│   │   └── i18n.ts         # Static translations: manifest descriptions
│   ├── backups.ts          # Backup volumes and exclusions
│   ├── dependencies.ts     # Service dependencies
│   ├── index.ts            # Exports (boilerplate)
│   ├── interfaces.ts       # Network interface definitions (optional)
│   ├── main.ts             # Daemon runtime and health checks
│   ├── sdk.ts              # SDK initialization (boilerplate)
│   ├── utils.ts            # Package-specific utilities
│   └── versions/           # Version management and migrations
├── .dockerignore           # Build-context filter (see below)
├── .gitignore
├── AGENTS.md               # Agent context: repo identity + how to work in this repo
├── CLAUDE.md               # One-line `@AGENTS.md` import for Claude Code
├── Dockerfile              # Optional - for custom images
├── icon.svg                # Service icon (max 40 KiB)
├── instructions.md         # User-facing instructions packed into the .s9pk (see Writing Instructions)
├── LICENSE                 # Package license (symlink to upstream)
├── Makefile                # Project config (includes the SDK's s9pk.mk from node_modules)
├── package.json
├── package-lock.json
├── .prettierrc             # One line pointing at the SDK's Prettier config
├── README.md               # Service documentation (see Writing READMEs)
├── SECURITY.md             # How to report a vulnerability in this package
├── tsconfig.json
├── UPDATING.md             # Per-package upstream-version tracking
└── upstream-project/       # Git submodule (optional)
```

## The Package Repo Is Not a Fork of the Application

A package repo holds **packaging** — `startos/`, the manifest, the docs, the CI. The
application itself comes from one of three sources, and `UPDATING.md` records which one:

- **A published upstream image**, pinned at `images.<id>.source.dockerTag`. The default, and
  what most packages use — see [Package a Prebuilt Docker Image](recipe-prebuilt-image.md).
- **A git submodule** at `upstream-project/`, built by the package's own `Dockerfile`, when
  upstream publishes no image, or none for an architecture StartOS needs.
- **A Start9-built image**, when the software needs a build only we produce.

**Copying the application's source into the package repo and merging upstream releases into it
is not a fourth option.** A fork turns every upstream release into a hand-merge, moves the
application's tests, lockfiles, CI and dependency churn into a repo whose reviewers are
packagers, and leaves the packaged version defined by a merge result instead of a pinned ref.
It also breaks the property the layout exists for: every package reads the same way, so a
reviewer or a tool that knows one knows all of them.

Carrying a fix upstream has not taken does not require a fork. Use the submodule with a
`patches/` directory: the `Dockerfile` applies each patch to the submodule's source before
building, and each patch states at its top the condition under which it retires. Use a command that
fails when a patch no longer applies cleanly (`git apply`, or `patch --fuzz=0`), so a submodule
bump that moves the code stops the build.

## Core Files

### Boilerplate Files

These files typically require minimal modification:

- `.gitignore`
- `.dockerignore` - Docker does not read `.gitignore`, so a package that builds from source needs this to keep `node_modules`, `.git`, built `.s9pk`s, and `.startos` (where CI stages the signing key) out of the build context that `s9pk pack` uploads on every arch
- `Makefile` - Includes the SDK's `s9pk.mk` from `node_modules` (see [Makefile](./makefile.md))
- `package.json` / `package-lock.json` - the SDK is the only dependency; it supplies TypeScript, Prettier, ESLint and ncc
- `.prettierrc` - one line naming the SDK's shared Prettier config, so editors format the way the build does
- `tsconfig.json`

### .github/workflows/

Every package should include five GitHub Actions workflows that delegate to the reusable CI workflows in this monorepo (`.github/workflows/`):

```
PR opened/updated/reopened ──> Source checks
PR base changed ──> Source checks against the new base
Manual build dispatch ──> Build ──> Downloadable .s9pk artifacts
PR merged to master ──> Version check ──> Tag ──> Build ──> Release ──> Publish
                    └─> Sync next
Manual tag push ──> Build ──> Release ──> Publish (bypasses version check)
```

Tags created by GitHub Actions (via `GITHUB_TOKEN`) do not trigger other workflows. The tag pushed by **tagAndRelease** will _not_ trigger the standalone **release.yml** — instead, tagAndRelease calls release directly as a reusable workflow. The standalone **release.yml** only runs when a tag is pushed manually.

**To trigger a release by hand** when a push to the release branch never started tagAndRelease, use the package version at the intended commit. First [confirm that the reference registry does not already serve that version](./versions.md#a-version-is-released-once-the-reference-registry-serves-it). A manual release can replace existing release assets without that check.

[Name the tag for that version](./versions.md#git-tag-conventions) and check that the tagged commit's `release.yml` accepts it under `on.push.tags`. The template's `v*.*` filter requires a dot, so a tag such as `v9982_0` needs a matching filter on the release branch before tagging. For version `26.0.0:0`, set `RELEASE_COMMIT` to the intended commit's SHA and push only that tag:

```bash
git tag v26.0.0_0 "$RELEASE_COMMIT" && git push origin refs/tags/v26.0.0_0
```

Pushing an unchanged tag starts no run. If a Release run for that tag and commit failed, rerun it instead.

**build.yml** -- on a PR, typechecks, lints, runs tests configured in the package's Makefile, checks formatting and bundles `startos/`. Dispatched by hand, it builds the `.s9pk`s with the package's normal Makefile targets:

```yaml
name: Build

on:
  workflow_dispatch:
  pull_request:
    types: [opened, synchronize, reopened]
    branches: ['master']
    paths-ignore: ['*.md']

permissions: {}

concurrency:
  group: package-build-${{ github.event.pull_request.number || github.ref }}
  cancel-in-progress: true

jobs:
  build:
    permissions:
      contents: read
    uses: Start9Labs/start-technologies/.github/workflows/build.yml@master
    # No DEV_KEY — a PR build doesn't publish, so it doesn't need the signing key.
```

For a testable `.s9pk` before merging, dispatch **build.yml** on the PR's branch
(`gh workflow run build.yml --ref <branch>`, or **Run workflow** on the Actions tab)
and download the run's artifacts. For a fork PR, check out its head and
[build the package locally](./makefile.md). After merge, **tagAndRelease.yml**
builds the package when it releases a version.

**pr-retarget.yml** -- re-runs the checks against a PR's new base:

```yaml
name: Retarget Build

on:
  pull_request:
    types: [edited]

permissions: {}

concurrency:
  group: package-build-${{ github.event.changes.base && github.event.pull_request.number || format('metadata-{0}', github.event.pull_request.number) }}
  cancel-in-progress: true

jobs:
  build:
    if: github.event.changes.base
    permissions:
      contents: read
    uses: Start9Labs/start-technologies/.github/workflows/build.yml@master
```

A base change is an `edited` event. The unfiltered listener receives it even when the new
base or changed paths fall outside `build.yml`'s trigger filters. Base changes share the
ordinary run's `package-build-<PR>` concurrency group, so the newest run replaces work
against an obsolete base. Title and body edits use a separate metadata group and leave an
active run alone.

**build.yml** never publishes. The reusable workflow falls back to
`start-cli init-key` when no signing key is present, so passing `DEV_KEY` here would put the
real key on a runner executing branch-authored code for no benefit. **release.yml** and
**tagAndRelease.yml** do publish, and still need it.

**tagAndRelease.yml** -- on merge to master, checks the version against the registry named by `REFERENCE_REGISTRY`. That is whichever registry the track treats as already-shipped — it is configured per repo/org and is not necessarily production. If that registry already serves the version, the workflow exits gracefully without building. Otherwise it force-moves the release tag onto the new commit, then builds and publishes to the test registry, replacing the release's same-named assets. If a new commit arrives while a previous run is still in progress, the old run is cancelled:

```yaml
name: Tag and Release

on:
  push:
    branches: ['master']
    paths-ignore: ['*.md']

concurrency:
  group: ${{ github.workflow }}-${{ github.ref }}
  cancel-in-progress: true

jobs:
  tag:
    uses: Start9Labs/start-technologies/.github/workflows/tagAndRelease.yml@master
    secrets:
      DEV_KEY: ${{ secrets.DEV_KEY }}
      S3_ACCESS_KEY: ${{ secrets.S3_ACCESS_KEY }}
      S3_SECRET_KEY: ${{ secrets.S3_SECRET_KEY }}
      PACKAGES_TOKEN: ${{ secrets.PACKAGES_TOKEN }}
    permissions:
      contents: write
```

The reusable workflows read `REFERENCE_REGISTRY`, `RELEASE_REGISTRY`, `S3_S9PKS_BASE_URL`, `REGISTRY_PROXY` and `PACKAGE_READER_KEYS` from the calling repository's variables, including organization variables. Set them there; pass an input of the same name under `with:` only to override one for a single repo's workflow. Secrets are not read this way and must still be passed.

**release.yml** -- publishes on manual tag push, for re-releases or testing. This workflow only triggers on manually pushed tags — tags created by tagAndRelease (via `GITHUB_TOKEN`) do not trigger it:

```yaml
name: Release

on:
  push:
    tags:
      - 'v*.*'

jobs:
  release:
    uses: Start9Labs/start-technologies/.github/workflows/release.yml@master
    secrets:
      DEV_KEY: ${{ secrets.DEV_KEY }}
      S3_ACCESS_KEY: ${{ secrets.S3_ACCESS_KEY }}
      S3_SECRET_KEY: ${{ secrets.S3_SECRET_KEY }}
      PACKAGES_TOKEN: ${{ secrets.PACKAGES_TOKEN }}
    permissions:
      contents: write
```

A package built from a private repository is published as private: its s9pks are encrypted, and only registry admins, its publishers, and the reader keys listed in `PACKAGE_READER_KEYS` (one per line, DER Base64 or PEM, each registered with `start-cli registry admin reader add`) can see and install it. On GitHub this requires `S3_S9PKS_BASE_URL`; on Forgejo, without S3, the encrypted s9pks stream into the owner's generic package registry, which requires a `PACKAGES_TOKEN` secret able to write the owner's packages (a personal access token with package write scope for a user with write access to the organization). The private repository's own release keeps plaintext assets, which the registry never indexes. `PACKAGE_READER_KEYS` on a public repository is an error. Tag-and-release requires `DEV_KEY` to have read access on `REFERENCE_REGISTRY`.

To publish to registries served over Tor, run a Tor SOCKS proxy the runners can reach and set `REGISTRY_PROXY` to its URL, such as `socks5h://tor-proxy.example:9050`. The `socks5h` scheme resolves names through the proxy, which `.onion` addresses require. Both workflows then route every `start-cli` registry request through it. The workflows do not start a proxy themselves.

**syncNext.yml** -- carries every change that lands on the base branch onto the paired `next` iteration branch, so `next` never falls behind what has already shipped:

```yaml
name: Sync next

on:
  push:
    branches: ['master']
  workflow_dispatch:

jobs:
  sync:
    uses: Start9Labs/start-technologies/.github/workflows/syncNext.yml@master
    permissions:
      contents: write
      pull-requests: write
```

The paired branch is derived rather than configured: a repo with any `next/<line>` branch pairs every base with its own `next/<base>` — that is how the multi-branch packages keep one iteration branch per major line or flavor, including a new line that just became the default branch — and otherwise the repo's default branch pairs with a plain `next`. **A repo with no `next` gets one created at the base tip on the first run**, so a package never has to be seeded by hand.

Neither `next` nor the base branch is force-pushed or rewritten. `next` is fast-forwarded when it is merely behind, given a merge commit when it carries unmerged work, and left untouched with a pull request opened for a human only when that merge conflicts. That pull request is headed by a throwaway `sync-next/<base>` branch rather than the base itself, so resolving its conflicts in GitHub's web editor — which commits to the head branch — cannot land on the base. **Merge it with a merge commit rather than a squash**, so `next` comes out with the base as an ancestor; a squash leaves equivalent content under a fresh commit and the following sync conflicts all over again. `workflow_dispatch` is there so a package can be brought into line without waiting for its next merge.

List every base branch the package maintains under `branches:`, and note this is one of the two workflows whose branch list must match the branch the repo actually uses — a package on `main` that still says `master` here silently never syncs.

### .forgejo/workflows/

The template also includes Forgejo variants of the five workflows above. Forgejo
prefers `.forgejo/workflows/` over `.github/workflows/`; GitHub reads `.github/workflows/`.
The Forgejo callers import the shared `.forgejo/workflows/` from this monorepo using
full `https://github.com/...@master` URLs. Their action dependencies also use full
URLs, independent of the instance's `DEFAULT_ACTIONS_URL` setting.

Enable Actions on the Forgejo repository and provide the same registry variables
and signing/S3 secrets described above. The workflows target Forgejo 16 with
Forgejo Runner 13 or newer. Use isolated x86-64 Ubuntu runner environments labeled
`ubuntu-latest`, with Node.js 24 for the imported JavaScript actions, Git, npm,
jq, curl, and passwordless sudo. Build jobs install their Rust, Docker/Buildx,
QEMU, and squashfs tooling. Container-backed runners need privileged Docker
access and a dedicated Docker volume mounted at the job user's
`$HOME/setup-docker-action` (for example, `/root/setup-docker-action` for root).
The nested daemon's snapshotter data must be outside the job's overlay filesystem.
Keep `FREE_DISK_SPACE` disabled on shared hosts: that optional action
removes host tools and prunes Docker images.

Cross-host reusable calls execute within the selected runner rather than expanding
into separately scheduled jobs on the Forgejo server. The Forgejo variants use
QEMU for non-x86 targets instead of selecting GitHub's native ARM runners.
Runners must reach GitHub,
`data.forgejo.org`, npm, container registries, and the configured package registry.

Forgejo uses its repository-scoped automatic token for checkout, tag pushes,
releases, and sync pull requests. Configure its repository write access accordingly;
Forgejo does not enforce GitHub's `permissions:` declarations. PR builds receive no
signing key. As on GitHub, pushes made with the automatic token do not trigger a
second workflow, so tag-and-release calls the release workflow directly.

Forgejo artifacts group the `.s9pk` files by build target rather than creating an
artifact for each file. Release assets remain individual `.s9pk` downloads, and
re-running a release updates its notes and replaces same-named assets in place.
Release assets keep a 2 GiB per-file ceiling. Without S3, a larger public `.s9pk`
goes to the owner's generic package registry, which requires the `PACKAGES_TOKEN`
secret; the release notes link it under **Downloads** and the registry indexes it
from there. Ensure the Forgejo instance's upload limit permits the remaining assets.

### Gitea Actions

Gitea users can opt into self-contained versions of the five package workflows.
They live in this monorepo's `projects/start-sdk/docs/gitea-workflows/`, outside
the package template, so scaffolding does not enable Gitea CI. The supported
baseline is Gitea 28.1.0 with Gitea Runner 5.1.1 (formerly act_runner).

Gitea restricts reusable-workflow imports to its own instance, so these files
embed the shared jobs, including the nested tag-and-release pipeline. Their steps
still call Start9's actions at `@master`, as the GitHub and Forgejo workflows do,
and those actions change without regard to older copies. Copy the files from
`master`: the workspace's guide checkout tracks `live-docs`, whose copies trail
`master` until the next SDK release. From a package directly inside a packaging
workspace, before enabling
[Actions on the Gitea repository](https://docs.gitea.com/usage/actions/overview):

```bash
git -C ../start-technologies fetch https://github.com/Start9Labs/start-technologies.git master
mkdir -p .gitea/workflows
git -C ../start-technologies archive FETCH_HEAD:projects/start-sdk/docs/gitea-workflows \
  | tar -x -f - -C .gitea/workflows
```

Commit these files and adjust the base-branch lists for the package, just as for
the GitHub workflows. Gitea prefers `.gitea/workflows/` over `.github/workflows/`
and ignores `.forgejo/workflows/` by default; the other workflow directories can
remain in the repo. Keep the copies up to date with `master`: refresh them the
same way whenever the shared package CI changes or a Gitea run fails in a Start9
action, then reapply the branch lists.

Use the isolated `ubuntu-latest` runner environment described in the Forgejo
section above. The embedded jobs read the registry variables and the `DEV_KEY`,
S3 and `PACKAGES_TOKEN` secrets described above directly from the repository or
its owner. Gitea enforces job `permissions:` within the repository/owner token
policy; allow the requested repository write and pull-request access for release
and sync jobs. Neither `build.yml` nor `pr-retarget.yml` receives the signing
key. The automatic token handles checkout, tag pushes, releases, and sync pull
requests. Artifact upload/download, in-place release asset replacement, and
`PACKAGES_TOKEN` uploads to the owner's generic package registry work as on
Forgejo, as do private repositories' encrypted packages and the 2 GiB per-file
release-asset ceiling. The Gitea instance's upload limits must also permit the
release assets and packages.

### AGENTS.md and CLAUDE.md

`AGENTS.md` is the package's agent-context file. Generic packaging knowledge — SDK patterns, the disciplines on the [Development Workflow](./workflow.md) page, the rules throughout this guide — lives in one canonical place: the packaging guide, **not** copied into each package repo where duplicates would drift out of sync. `AGENTS.md` carries only what's specific to _this_ repo.

Keep it short and repo-specific: state that this is a StartOS service package and capture any package-specific gotchas — in short, how to work in _this_ repo. Do **not** restate generic guide content or turn it into a web-fetch driver (don't instruct the agent to pull guide pages over the web up front).

It is also the one package document with a single reader, so it must not restate `README.md` or `instructions.md` either — anyone changing the package has both. That leaves it carrying only what has no home in them:

- **Repo mechanics** — parallel version branches, a worktree layout, a vendored tree.
- **Prohibitions** — a change that looks right and is not, with the one clause that says why. Inline these rather than linking: an imperative behind a pointer is a suggestion.
- **Extension points** — where the next backend, interface, or migration gets added.
- **Naming traps** — a package id that differs from the repo directory, for instance.
- **Build or test invocations** specific to this package.

Most packages need one to four bullets here; a simple one needs none. Explaining _how the package works_ is `README.md`'s job — see [Writing READMEs — Who reads this file](./writing-readmes.md#who-reads-this-file) for who reads which file. Developers work with the guide checked out locally alongside the package (see [Environment Setup](./environment-setup.md)); the local-first navigation — read `start-technologies/projects/start-sdk/docs/src/` directly, fall back to <https://docs.start9.com/packaging> only when no local copy exists — is set up once by the workspace-level `CLAUDE.md`, not repeated per repo.

`CLAUDE.md` is a one-line import of that same file:

```
@AGENTS.md
```

Claude Code auto-loads `CLAUDE.md` when it opens the repo, and the `@AGENTS.md` import pulls in the pointer so the same entry point covers both Claude and any other agent that reads `AGENTS.md` by convention. Don't duplicate anything into `CLAUDE.md`; keep the content in `AGENTS.md` and let the import do the work.

### Dockerfile (optional)

It is recommended to pull an existing Docker image as shown in the [Quick Start](./quick-start.md). If necessary, you can define a custom image using a Dockerfile in the project root.

**Pin everything the `Dockerfile` fetches to its content, not its name.** A tag, a branch or a release URL builds whatever the server returns that day. Check a download against a pinned hash (`ARG APP_SHA256` and `sha256sum -c`), and check a clone out at a pinned full commit, failing unless the tag resolves to it — verifying the tag's signature too where upstream signs:

```dockerfile
RUN git clone --depth 1 --branch "${APP_TAG}" https://github.com/org/app /src \
 && git -C /src checkout -q "${APP_COMMIT}" \
 && test "$(git -C /src rev-parse HEAD)" = "${APP_COMMIT}"
```

The hash or commit moves with the version in the same bump; say so in `UPDATING.md`.

### icon.svg

The service's visual identifier. Maximum size is 40 KiB. Accepts `.svg`, `.png`, `.jpg`, and `.webp` formats.

### instructions.md

User-facing instructions packed into the `.s9pk` and rendered on the **Instructions** tab in StartOS after install. Required at the package root — the build fails if missing. See [Writing Instructions](./writing-instructions.md) for what belongs in this file (and what does not).

### LICENSE

The package's software license, which should always match the upstream service's license. It carries upstream's license text alone, with no separate notice for the packaging code. If your package contains multiple upstream services with different licenses, select the more restrictive license.

If you have a git submodule, symlink to its license:

```bash
ln -sf upstream-project/LICENSE LICENSE
```

If you are pulling a pre-built Docker image (no submodule), copy the license text directly from the upstream repository.

### README.md

Service documentation following the structure described in [Writing READMEs](./writing-readmes.md). Every README should document how the StartOS package differs from the upstream service.

It is **packed into the `.s9pk`** alongside `instructions.md`, so an AI assistant administering the server reads the README for the version actually installed, offline, rather than fetching whatever a repository's default branch has since moved to. Unlike `instructions.md` it is optional — a package without one still builds — but nothing on the server can fall back to a copy that isn't there, so ship one.

### UPDATING.md

Per-package upstream-version tracking. Each package wraps one or more upstream sources (a Docker image, a git submodule, a Start9-built image), and the exact registry, tag format, and pinned field differs. `UPDATING.md` captures that detail so a bump can be applied without rediscovering it each time.

It has two sections:

- **Determining the upstream version** — for each upstream this package pulls, the canonical place to find the latest version (e.g. `gh release view -R <org>/<repo> --json tagName -q .tagName`, a Docker Hub tags listing, etc.) and the manifest field where the current pin lives (typically `images.<name>.source.dockerTag` in `startos/manifest/index.ts`).
- **Applying the bump** — the exact file and field to edit, including any tag-format quirks (e.g. drop the leading `v`, append `-alpine`, keep the major version aligned with a sibling image).

Packages with multiple upstream sources (e.g. a service plus its database sidecar) get one subsection per source under each heading. Bumping the package version itself — editing `current.ts` or spinning off a version file, migrations, release notes — lives in [Versions](./versions.md) and is not restated here.

**Every package has one.** When the upstream is frozen, or the package builds only its own code, it says so and still covers every image it pins.

**It holds the recipe and nothing else.** A fact the bump depends on stays: a carried patch that must keep applying, a cadence rule that decides whether to bump at all, a constraint between two pins. Everything else goes: this guide's rules, which it never restates; how to test a bump, which belongs to the reviewer and to the PR that needed it; how the package works, which is `README.md`; why it was built that way, which is the commit history; and repo mechanics a bump doesn't touch, which are `AGENTS.md`.

### SECURITY.md

How to report a vulnerability in this package privately, through at least one clear, reliable channel you read: an email address (with an OpenPGP key if you have one), GitHub's private vulnerability reporting form (`https://github.com/<owner>/<repo>/security/advisories/new`) on a repository where you have enabled it, or another private channel. Without one, a researcher who finds a flaw in your package has no channel but a public issue.

GitHub shows a private report only to that repository's admins and security managers, so link a form whose reports reach you: for a community package, your own repository, not Start9's fork of it.

It covers the package: the code in the repository, any patches it carries, and how it configures and runs the service. A flaw in the service itself goes to upstream's own policy, which the file points to.

## assets/

Stores supplementary files and scripts needed by the service, such as configuration generators or entrypoint scripts. **Required** -- the `assets/` directory must exist and contain at least one file for git to track it and for the build to succeed, so it carries a `.gitkeep` even when the package has no assets of its own. Keep the `.gitkeep` when you add real assets; it costs nothing and keeps every package's layout identical.

## startos/

The `startos/` directory is where you take advantage of the StartOS SDK and APIs. This is the primary development directory containing all SDK integration files and package logic.

### Core TypeScript Modules

| File              | Purpose                                                    |
| ----------------- | ---------------------------------------------------------- |
| `main.ts`         | Daemon runtime configuration and health checks             |
| `interfaces.ts`   | Network interface definitions and port bindings (optional) |
| `backups.ts`      | Backup volumes and exclusion patterns                      |
| `dependencies.ts` | Service dependencies and version requirements              |
| `sdk.ts`          | SDK initialization (boilerplate)                           |
| `utils.ts`        | Package-specific constants and helper functions            |
| `index.ts`        | Module exports (boilerplate)                               |

#### backups.ts

`setupBackups()` is where you define what volumes to back up as well as what directories or files to _exclude_ from backups.

#### dependencies.ts

Define each dependency with `sdk.Dependency.required()` or `.optional()` and add it to `sdk.Dependencies.of()`. The builder supplies both the published manifest requirements and reactive runtime requirements. See [Dependencies](dependencies.md).

#### index.ts

This file is plumbing, used for exporting package functions to StartOS.

#### interfaces.ts (optional)

`setupInterfaces()` is where you define the service interfaces and determine how they are exposed. This function executes on service install, update, and config save. It takes the user's config input as an argument, which will be `null` for install and update.

#### main.ts

`setupMain()` is where you define the daemons that compose your service's runtime. It runs each time the service is started. Daemon comes with built-in health checks that can optionally be displayed to the user. You can also use `setupMain()` to define additional health checks, such as tracking and displaying a sync percentage.

#### manifest/

The manifest directory defines static metadata about the service, such as ID, name, description, release notes, helpful links, volumes, images, hardware requirements, and dependencies. See [Manifest](./manifest.md) for details.

#### sdk.ts

This file is plumbing, used to imbue the generic Start SDK with package-specific type information defined in `manifest.ts` and `store.ts`. The exported SDK is what should be used throughout the `startos/` directory. It is a custom SDK just for this package.

#### utils.ts

This file holds the package's own constants and helper functions. **A constant or function that doesn't belong in one of the files above goes here, not in a new file of its own.** A new top-level file under `startos/` is warranted only for a large, self-contained unit — a subsystem of several cooperating functions, or a long generated table — never for a single function or constant. Many packages will not make use of this file.

### Subdirectories

| Directory     | Purpose                                                               |
| ------------- | --------------------------------------------------------------------- |
| `actions/`    | Custom user-facing scripts displayed as buttons in the UI             |
| `fileModels/` | Type-safe representations of config files (.json, .yaml, .toml, etc.) |
| `i18n/`       | Internationalization: default dictionary and translated strings       |
| `init/`       | Container initialization logic (install, update, restart)             |
| `manifest/`   | Service metadata (ID, name, description, images) with i18n            |
| `versions/`   | Version management and migration logic                                |

### actions/

```
actions/
├── index.ts
├── action1.ts
└── action2.ts
```

In the `actions/` directory, you define custom actions for your package.

Actions are predefined scripts that display as buttons to the user. They accept arbitrary input and return structured data that can be optionally displayed masked or as QR codes. For example, a `config.ts` action might present a validated form that represents an underlying config file of the service, allowing users to configure the service without needing SSH or the command line. A `resetPassword` action could use the upstream service's CLI to generate a new password for the primary admin, then display it to the user.

Each action receives its own file and is also passed into `Actions.of()` in `actions/index.ts`.

### fileModels/ (optional)

```
fileModels/
├── .gitkeep
├── store.json.ts
└── config.json.ts
```

Like `assets/`, this directory carries a `.gitkeep` so it survives in git when a package declares no file models.

In the `fileModels/` directory, you can create separate `.ts` files from which you export a file model for each file from the file system you want to represent. Supported file formats are `.yaml`, `.toml`, `.json`, `.env`, `.ini`, `.txt`. For alternative file formats, you can use the `raw` method and provide custom serialization and parser functions.

These `.ts` files afford a convenient and type-safe way for your package to read, write, monitor, and react to files on the file system.

It is common for packages to have a `store.json.ts` file model as a convenient place to persist arbitrary data that are needed by the package but _not_ persisted by the upstream service. For example, you might use `store.json` to persist startup flags or login credentials.

### init/

```
init/
├── index.ts
├── taskCreateAdmin.ts
└── seedDatabase.ts
```

In the `init/` directory, you define the container initialization sequence for your package as well as optional custom init functions. Name each init file specifically for what it does (e.g., `taskCreateAdmin.ts`, `seedDatabase.ts`) rather than using a generic name like `initializeService.ts`.

Container initialization takes place under the following circumstances:

1. Package install (including fresh install, update, downgrade, and restore)
2. _Server_ (not service) restart
3. "Container Rebuild" (a built-in Action that must be manually triggered by the user)

> [!NOTE]
> Starting or restarting a service _does not_ trigger container initialization. Even if a service is stopped, the container still exists with event listeners still active.

#### init/index.ts

`setupInit()` is where you define the specific order in which functions will be executed when your container initializes.

- `restoreInit` and `versionGraph` must remain first and second. Do not move them.
- Put `actions` before `dependencies` so dependency init handlers can create tasks for registered actions; `setInterfaces` precedes both.
- Any custom init functions can be appended to the list of built-in functions, or even inserted between them. Most custom init functions are simply appended to the list.

It is possible to limit the execution of custom init functions to specific _kinds_ of initialization. For example, if you only wanted to run a particular init function on fresh install and ignore it for updates and restores, `setupOnInit()` provides a `kind` variable (one of `install`, `update`, `restore`) that you can use for conditional logic. `kind` can also be null, which means the container is being initialized due to a server restart or manual container rebuild, rather than installation.

### versions/

```
versions/
├── index.ts
├── current.ts        # The latest version — always this filename
└── v1.0.2_0.ts       # A historical version kept for its migration
```

In the `versions/` directory, you manage package versions and define migration logic. The latest version always lives in `current.ts`; historical versions kept for migrations sit beside it under version-named files. The `index.ts` file uses `VersionGraph.of()` to index the current version and any previous versions of your package. Each version file uses `VersionInfo.of()` to provide the version number, release notes, and any migrations that should run.

Migration `up` and `down` functions run once, before anything else, _upon updating or downgrading to that version only_.

See [Versions](./versions.md) for full details.

> [!WARNING]
> Migrations are only for migrating data that is _not_ migrated by the upstream service itself.
