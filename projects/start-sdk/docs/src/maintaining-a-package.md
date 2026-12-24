# Maintaining a Package

The rest of this guide is about making _a_ change: which construct to reach for, how to write it, how to verify it. This page is about the package as something that keeps existing — the branches it accumulates, the upstream it chases, and the sibling packages it depends on. None of it matters much on the day you scaffold a package, and all of it matters by the fiftieth release.

## Branches

A package has one **base branch** — the integration branch its CI is wired to. `master` and `main` are both fine; what matters is that the branch the repo actually uses is the branch its workflows name. `build.yml`'s PR target and `tagAndRelease.yml`'s push trigger both have to point at it, and a package sitting on `main` whose workflows still say `master` gets neither automatic PR checks nor releases. See [Project Structure — .github/workflows/](./project-structure.md#githubworkflows).

Ordinary work targets the base branch, never `next`: cut a feature branch from the base, open a pull request into it, merge, and let the branch be deleted.

### `next`, the long-lived iteration branch

Alongside the base sits **`next`** — a branch that is never deleted, where the package's maintainer prepares the next release. It exists so a package can be iterated on continuously without every increment having to be release-ready, and so a chain of dependent changes can build on each other before any of them ship.

**Don't open a pull request into `next`.** In the Start9Labs and Start9-Community repositories it belongs to Start9's update bot, which resets it to the base branch when it starts a new version bump, so work merged there can be lost. Pull requests into `next` don't get the CI checks that pull requests into the base do, either. The one exception is the `sync-next/<base>` pull request `syncNext.yml` opens when a sync conflicts.

[`syncNext.yml`](./project-structure.md#githubworkflows) keeps it honest: every push to the base is carried onto `next`, so it never falls behind what has already shipped. You do not have to create `next` yourself — the first run makes one at the base tip.

**After `next` picks up the base, re-check the version it claims.** The base moves on its own, and it can land — and release — the very work `next` is carrying. Two things go wrong, and neither announces itself:

- **The version is already published.** If `next` claimed `1.36.0:2` while the base was on `:1`, and the base has since released `1.36.0:2`, publishing `next` ships _different bytes under a live version_. Query the registry for the package's existing versions and take the next free revision.
- **The release notes describe work that already shipped.** When the base landed the same submodule bump or upstream refresh independently, `next`'s own commit is a no-op after the sync, but its notes still announce the fix. Drop the redundant commit and rewrite the notes to describe only what this version adds on top.

### Merge a long-lived branch with a merge commit, never a squash

This is the one branch rule that is easy to get wrong, because the habit runs the other way.

When you merge `next` into its base, use **`gh pr merge --merge`** — "Create a merge commit" in the web UI. The merge commit's second parent is `next`'s tip, which leaves `next` a true ancestor of the base, and the next sync fast-forwards it.

**Squashing re-lands the same content under a brand-new commit.** The base ends up with the changes but not the commits, so `next` is left carrying history the base will never contain — permanently diverged, with every later sync having to merge around it. Rebase-merging diverges for the same reason.

Feature branches are the opposite case: they are deleted on merge, so squash them as usual. The rule is about the head branch's **lifetime**, not about the repository. Anything long-lived — `next`, a release line, the scratch branch `syncNext` opens when a sync conflicts — takes a merge commit.

### `preview`, work on what has not shipped

Work that needs an SDK, StartOS, or `start-cli` feature not yet released goes on the package's **`preview`** branch, with its pull request against the base branch. `preview` mirrors `next`: a package with [parallel release lines](#parallel-release-lines) uses **`preview/<base>`** for a line, as it uses `next/<base>`, and every other package uses a bare `preview`. Never cut a `preview/<topic>`: git refuses a bare `preview` while any `preview/…` branch exists, and renaming the head branch of an open pull request closes it. Package CI builds `preview` and `preview/<base>` with the alpha `start-cli` and can [build an unpublished SDK](#pinning-an-sdk-that-npm-does-not-serve-yet) from start-technologies `master`. On `preview` and `preview/<base>`, `start-cli s9pk pack` uses the preview label offered by the SDK (for example `1.2.3:0-pre` for `1.2.3:0`) while recording the authored version as `dataVersion`, so a preview `.s9pk` sorts below and upgrades cleanly into the final release without changing `startos/versions/current.ts`. Bundles without a preview label keep their authored version. Use the latest StartOS alpha or a stable release of StartOS 0.4.3 or newer to test stamped artifacts.

Each locked Git dependency requested at `next` installs at the tip of its repository's `preview` branch, and one requested at `next/<base>` at the tip of `preview/<base>`, when that branch exists. The installer resolves siblings introduced by other preview branches before installing dependencies. The dependency edits stay in the build's checkout, and other lock entries remain available for npm to reuse. The install fails if a dependency name is requested from multiple `next` branches. A preview override also fails if any request for that name does not track `next` or `next/<base>`, or if its locked copies have different sources. Newly discovered requests must agree with an existing preview override's repository and branch. The build type-checks each [sibling's](#depending-on-another-packages-repo) `startos/` sources, so a sibling still on the older SDK fails it until it has a `preview` branch of its own.

Use a dedicated Git worktree for local `preview` builds. From that package worktree, install dependencies with the SDK script from a start-technologies checkout on `master`:

```sh
node /path/to/start-technologies/projects/start-sdk/install-package-deps.mjs && make
```

The installer restores the package's manifest and lockfile, but `node_modules` retains the preview dependencies. Run `npm ci` before building another branch in the same worktree, even if the lockfile did not change.

- **Keep the pull request a draft until its [lockfile records the published SDK](#pinning-an-sdk-that-npm-does-not-serve-yet).** The release workflow installs with plain `npm ci`. The relock workflow commits that lockfile once npm serves the version.
- **Test on a StartOS built from `master`** (the alpha channel).
- **Land siblings in dependency order once the SDK is published.** Builds of the base and of `next` use the committed lockfile. Land the siblings a package imports, then [refresh its lockfile](#track-the-iteration-branch-and-let-the-lockfile-do-the-pinning) to their new commits before merging that package.

## Parallel release lines

Some packages ship more than one line at once: two upstream major versions that both still receive updates, or two build flavors of the same software. Each line gets its own base branch, and each base branch gets its own paired iteration branch named **`next/<base>`**.

The slash order is forced by git, not chosen. Refs are paths, so while a branch named `29.x` exists, no branch `29.x/next` can exist beside it — a ref cannot be both a file and a directory. `next/29.x` is the form that works.

> [!IMPORTANT]
> Every operation applies to **every** line, not just the one you have checked out. A version bump, a dependency refresh, a README correction, a security fix — if it belongs on one line it almost certainly belongs on the others. `git branch -r` tells you what the package maintains; `git worktree list` is the ergonomic way to keep several checked out at once.

For example, a package wrapping a widely-deployed daemon might carry `28.x` through `31.x` as base branches, with `next/28.x` … `next/31.x` paired to them, plus a separate line for a variant build of the same software. Users on the older line keep receiving fixes without being forced onto a major upgrade, and the packaging work happens once per line rather than once per release.

If your package only ever tracks one upstream line — most do — ignore all of this. A plain `next` is the whole story.

## Chasing upstream

`UPDATING.md` at the package root is the package-specific recipe: where its version string lives, which registry and tag format to look for, and exactly which field to edit. Follow it. It is also **not automatically correct** — if its command contradicts what you can actually observe, trust the observation, fix the file in the same change, and say so in the pull request. Its scope is this package's upstream. How a package version is bumped, migrated, and given release notes belongs to [Versions](./versions.md); where `UPDATING.md` disagrees with that page, follow the page and leave the file alone — never copy the guide's rule into it.

Five disciplines apply on top of it.

### Only the wrapped application is upstream

The `<upstream>` half of a package version is the wrapped application's version, so a new release of that application is the only upstream change that moves it. A base image is upstream when the application arrives through it — a newer Alpine carries a newer Tor to a package that installs Tor from it — and not when it only supplies a runtime for code the package owns. Anything else `UPDATING.md` pins beside the application, such as a database image or a bundled plugin, never moves `<upstream>`. Bring every such pin current whenever the package ships a release or a revision bump, to its newest stable release or to the tag `UPDATING.md` says to follow; a pin left behind waits for the next one.

A pinned component's new release is not by itself a reason to ship, with one exception: **a release that fixes a security vulnerability the package can reach.** Ship it on its own as a revision bump, with `<upstream>` unchanged, as soon as the artifact resolves. Reachable means the package runs the affected code path in its shipped configuration — a fix to a listener the package enables, not to a feature it leaves off. Read the fix's changelog entry or commit to decide, and say in the pull request which of the package's settings reach it.

### A release existing does not mean the artifact exists

**Verify that the thing you are about to pin actually resolves, before you pin it.** Upstreams tag a release and fail to publish the image often enough that this is a routine failure, not an edge case — and the symptom lands on users of the package, not on you, because the manifest type-checks and only the build fails.

- For a `dockerTag`, confirm the exact tag resolves. `docker manifest inspect <image>:<tag>` works, but anonymous Docker Hub requests are rate-limited and a throttled response is indistinguishable from a missing tag — prefer the registry's tag API (`https://hub.docker.com/v2/repositories/<namespace>/<repo>/tags/<tag>` for Docker Hub).
- For a source build, confirm the git tag exists.
- If the package pins **several** images that move together, check every one.
- If the newest release has no usable artifact, target the newest one that does, and say so in the pull request.

### Skip prereleases, and don't trust "Latest"

GitHub's "Latest" badge is unreliable in both directions: it can sit on a prerelease, and it can lag behind the newest stable. Read the tag list rather than the release page, and pin a stable release unless the package deliberately tracks a prerelease line.

### Scale scrutiny to the size of the jump

Identify upstream's versioning scheme before classifying the jump; the tier decides how much of upstream you read. Preserve the [full upstream version](versions.md#preserve-the-upstream-version) in every case. The tier is a review scope, not a reason to coerce a version into SemVer.

For projects that follow **SemVer**, use the positions in the table below. Treat a SemVer `0.x` minor jump as a major jump for review. For **CalVer, build numbers, or other schemes**, read upstream's release policy and notes to classify the actual impact: compatible bugfixes take the patch scope, compatible features take the minor scope, and breaking changes take the major scope. A changed year, month, or build counter does not establish any of those on its own. If the policy and notes leave compatibility unclear, do the breaking-change pass rather than assuming a patch.

Upstream's own notes outrank the number: reindexing, data migration, or a raised dependency requirement takes the major review scope regardless of the version scheme.

| SemVer jump / review scope | What it needs                                                                                                                                                                                                                                                 |
| -------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Patch** (1.2.3 → 1.2.4)  | Bump the pin and verify the artifact. Nothing else — no changelog survey, no source reading.                                                                                                                                                                  |
| **Minor** (1.2.x → 1.3.0)  | Read the changelog and release notes for what is worth exposing: a setting a user would want (an action), a new precondition (a task), a readiness or progress signal (a health check), a config option. Wire in what is high-value and leave the rest alone. |
| **Major** (1.x → 2.0)      | Everything Minor needs, plus the breaking-change pass below and a decision on a [data migration](./recipe-version-migrations.md).                                                                                                                             |

**The breaking-change pass re-verifies every assumption the package encodes about upstream — against the new source, not the old comment.** Each is a place a bump breaks the package without breaking the build:

- **Every key the file model writes** still exists and still does what the package says. An option upstream removed is rejected or ignored; one it stopped reading is a dead knob the action still sells.
- **Every health-check probe** — the request it sends and the reply it treats as success. A readiness gate upstream dropped turns a positive confirmation into a false one.
- **Every log line the package parses**, and every path it reads or mounts.
- **The data on disk** — whether the new version opens what the old one wrote. Data it cannot read is a migration, and one that rebuilds puts its disk and time cost in the release notes.
- **What the dependency now has to provide** — a version floor in `dependencies.ts`, or a setting the dependency package must enable. A requirement the dependency's current release does not meet is an issue on that package's repo, linked from the pull request, and the pull request says it is blocked on it.

### When the packaging repo is itself a fork

To sync a fork, you need its **fork parent**, which the GitHub API knows:

```sh
gh api repos/<owner>/<repo> --jq '.parent.full_name'
```

Do **not** use the manifest's `upstreamRepo` for this. That field points at the upstream _software_ project, which is a different repository from the packaging repo you forked — using it for a fork sync merges an unrelated history.

## The pull request

Put review and testing flags above the summary. End the body with what was verified and what remains to test.

### Flag what needs a close read or a live run

When a change warrants more than a skim — a migration, a health check or a daemon's ready check, the file model, the Dockerfile beyond its tag, a carried patch, anything that runs rather than declares — put an admonition at the very top of the body, above the summary, one line each, and only the ones that apply:

```markdown
> ⚠️ **Needs a close review** — <the file or two, and what a reviewer should check>
> 🧪 **Needs live testing** — <the state it needs, and what to watch>
> ⛔ **Blocked on <issue-url>** — <what the dependency must provide>
```

Decide which flags apply from the diff and the upstream changes, even when the diff only moves a pin. Link a `⛔` flag to the issue on the dependency's package repo.

### End with a `## Testing` section

Record the typecheck result and whether you built the package. If you skipped a check or build, say why. Then list any remaining runtime checks, including what to exercise for an upstream bump. Give each check one line that names the starting state and expected result. If no live run is needed, write `Not needed — <why>`. Keep the section current as you push.

### Which pull requests need a live test

Run a pull request's package on a StartOS server before merging when:

- its body carries `🧪 Needs live testing`;
- a `⚠️` in its body names behaviour only a running service shows; or
- upstream's notes for the bumped range show a migration, a breaking change, or a config or storage change.

Patch bumps, SDK bumps, and mechanical SDK adaptations that typecheck ride on CI unless one of those criteria applies.

Test a `.s9pk` [built from the pull request's head](./project-structure.md#githubworkflows) in the starting state the PR names. For an update, start from the version users will update from, create representative data, then sideload the build. For a fresh-install check, sideload it without a previous install. Check health, data preservation on update, and the runtime behaviour that triggered the test. If the diff touches migrations or backups, back up and restore the package on its own.

Report what passed and what could not be exercised under **Verified / Untested**, including any checks from the PR body that remain untested. Request changes for a regression; report a failure that also occurs on the registry version as a separate package issue.

## Bumping the SDK

Packages pin `@start9labs/start-sdk` to an exact version, so a bump is `npm install @start9labs/start-sdk@<version> --save-exact`. Read the SDK's `CHANGELOG.md` for the range you crossed before relying on the new version.

**Then run `npm install` again until `package-lock.json` stops changing.** The first install after an SDK bump is not a fixed point: npm records the SDK's bundled dependencies only once the new tarball is extracted, so the lockfile the first install writes is one the second rewrites. Committing after a single install leaves a half-written lock; two installs have always been enough. Then check that no nested copy of the previous SDK survives in the lock — if one does, a sibling's pin didn't move (see [Keep one copy of the SDK](#keep-one-copy-of-the-sdk)).

### Pinning an SDK that npm does not serve yet

Work against an SDK version that is only on start-technologies `master` goes on the [`preview` branch](#preview-work-on-what-has-not-shipped). Pin the version with `npm install` through `projects/start-sdk/unpublished-sdk.mjs`, which serves a tarball built from a `master` checkout of start-technologies to npm:

```sh
# In a start-technologies checkout on master
make -C projects/start-sdk start-sdk.tgz

# In the package
node <start-technologies>/projects/start-sdk/unpublished-sdk.mjs \
  <start-technologies>/projects/start-sdk/start-sdk.tgz \
  npm install --save-exact @start9labs/start-sdk@<version>
```

Run the install twice, as above, through the same wrapper. The lock entry for `node_modules/@start9labs/start-sdk` must then show the new `version`, a `resolved` URL on `registry.npmjs.org`, and **no `integrity`**. The missing hash tells package CI to check npm and build the SDK from `master` if the version is unpublished. While the lock entry has no `integrity`, CI and `install-package-deps.mjs` resolve the SDK's dependencies afresh: against the tarball they build while the version is unpublished, and against npm once it is published. Either way they leave the committed lockfile intact.

The lockfile must record the published tarball, with its `integrity`, before the pull request merges: `npm ci` uses the dependencies in the committed lockfile, even if the published tarball needs different ones. For the `preview` and `preview/<base>` branches of packages in the Start9Labs and Start9-Community organizations on GitHub, and the Start9 organization on git.start9labs.com, start-technologies does this itself. Its nightly `preview-sdk-relock.yml` workflow commits the published lock once npm serves the version. Any other branch relocks by hand once the version is published, from the package with a start-technologies checkout, then commits the lockfile:

```sh
node <start-technologies>/projects/start-sdk/relock-sdk.mjs
```

**Never edit the pin in `package.json` by hand.** The lock keeps the old SDK and its integrity hash. CI reads that lock entry to decide whether to build the unpublished tarball.

## Depending on another package's repo

A package can depend on another package's repo through npm, to reuse its exported constants and types:

```json
"dependencies": {
  "some-service-startos": "github:<org>/some-service-startos#next"
}
```

### Track the iteration branch, and let the lockfile do the pinning

Pin the git dependency at **`#next`** (or `#next/<base>` for a package with parallel lines) rather than at the base branch, so your package compiles against the sibling's newest types instead of the last integrated ones.

What makes a moving branch safe is the **lockfile**, not the specifier. `package-lock.json` records an exact commit, and CI installs it with `npm ci` outside [preview builds](#preview-work-on-what-has-not-shipped). Refreshing the dependency brings in a new commit as a reviewable lockfile diff.

> [!WARNING]
> `npm update` is a **no-op on a git-ref dependency**. npm considers `github:org/repo#next` already satisfied and will not re-fetch it, so the pin stays stale however many times you run it. To actually refresh: delete the git-resolved entries and their subtrees from `package-lock.json`, then `npm install` to re-resolve from `package.json`. That refreshes direct and transitive git dependencies together, which naming one package on the command line does not.

### Read the lockfile diff as code review, not as a version bump

Whether a sibling's code ends up in your `.s9pk` depends on how you import it, because the bundler tree-shakes what it can:

- A **type-only** use (`typeof manifest`) sits in a type position and is erased entirely.
- A **scalar constant** (a port number, a path) is inlined as its value; nothing else comes with it.
- A **value object** pulls its whole reachable graph in. Importing one exported config object can drag an entire configuration spec into your package — and then a sibling's changes become your package's changes.

So a lockfile diff that moves a sibling commit can change what ships. Check what actually landed:

```sh
start-cli s9pk inspect <package>.s9pk cat javascript.squashfs | unsquashfs -d out /dev/stdin
```

### Keep one copy of the SDK

When a sibling pins an older `@start9labs/start-sdk` than yours, npm hoists two copies, and generic helpers start failing to type-check in ways that read as bugs in your own code — a payload "not assignable to type `never`" is the usual shape, because the imported value no longer structurally matches the generic it is being matched against.

Force a single copy with an override, and remove it once the sibling catches up:

```json
"overrides": { "@start9labs/start-sdk": "<version>" }
```
