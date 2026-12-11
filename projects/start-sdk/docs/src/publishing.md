# Publishing

Registries distribute `.s9pk` packages for installation on StartOS devices; local files can also be sideloaded. StartOS is deliberately flexible about which registry that is — you can run your own forever, submit to the Start9 Community Registry, or do both in parallel. Nothing about the packaging workflow requires you to distribute through Start9.

## Endorsing a package file

Run `start-cli s9pk sign <file.s9pk>` to add a supplemental signature using your identity key, including a configured GPG-agent key. This preserves the original archive bytes and embedded signature. Signing again with an existing valid signer leaves the file unchanged. StartOS verifies endorsements before installation and enforces both server trust and the installation's requested signing identities. Signing a file does not register a registry signer or grant publishing permission.

Sign the final package after editing its manifest or images: content-changing edits discard old supplemental metadata with a warning. Trailer-only signing preserves unknown records and refuses malformed known records, invalid framing, or unsupported trailer versions.

When publishing or adding an already hosted package, the CLI submits verified endorsements from its local file separately from the uploader's signature. The registry verifies them against the exact indexed commitment before adding them to the signature map. The hosted file may contain only the base archive. Promotion carries the indexed endorsements to the destination registry.

## Self-Hosted Registry

The fastest and most autonomous path is to run your own registry — install the `startos-registry` service on a StartOS device, point `start-cli` at it, and publish. See [Hosting a Registry](host-registry.md) for the full walkthrough (install, first-run setup, administration).

When distributing outside Start9's pipeline, [publish your package-signing public keys](host-registry-setup.md#publish-signing-keys) through an independent source users already trust. For a self-hosted registry, [select which signers' keys it offers](host-registry-administration.md#offering-signing-keys-to-users) before users connect. Users manage package trust under **System → [Trusted Keys](/start-os/trusted-keys.html)**; permission to publish to a registry does not make a package trusted on their servers. Marketplace installs and updates without a trusted signing key warn and require risk confirmation.

You can run a self-hosted registry in parallel with a Start9 Community submission: developers often keep an alpha/testing registry of their own while a more stable build is promoted through the community pipeline.

## Start9 Community Registry

If you want your package on Start9's official community registry, the current flow is email-driven. A developer portal with self-service submission and promotion is on the roadmap; until it ships, this is the interface.

The community registries, in promotion order:

- **community-beta** — <https://community-beta-registry.start9.com> — receives every PR-merge build automatically
- **community** (production) — <https://community-registry.start9.com> — promoted from beta on your go-ahead

### Initial Submission

1. **Email <submissions@start9.com>** with a link to your public GitHub repository. Its `SECURITY.md` must name a contact you read: vulnerability reports for your package go to you, not to Start9.
2. Start9 **forks** your repo into the [Start9-Community GitHub organization](https://github.com/Start9-Community) and reviews it against this guide — correctness, conformance, docs, localization, CI. The review lands as a pull request on the fork, so you see every change before it merges.
3. **The fork is the upstream from that point on.** Anything left for you to fix, and every later version, is a PR against the fork — not your original repo.

### The Pipeline

Once your fork exists inside Start9-Community:

1. **Open a PR** against the fork with your changes. If an AI agent wrote any of it, give its agent metadata in the PR description, each on a line of its own — `harness: <harness>`, `model: <model id>`, `effort: <level>` (`harness: claude-code`, `model: claude-opus-5-5`, `effort: high`), repeated for each agent — so Start9 can pick the AI reviewer to match.
2. **Merge** — when Start9 merges the PR, a workflow automatically builds, tags, and deploys the package to **community-beta**. You don't run any publish commands yourself; the automation handles it.
3. **Test the beta build.** This is where a release soaks: install it from community-beta, exercise it, and give other users a chance to.
4. **Promote to production** — when you're ready to ship broadly, email <submissions@start9.com> or open an issue on the fork. Start9 promotes the current beta build to **community**. The go-ahead is yours to give, not Start9's.

Every subsequent change or version bump is another PR through the same cycle — merge publishes to beta, email/issue promotes onward.

**Start9's review of your PRs blocks only on defects:** correctness, security, data loss, anything StartOS or the build enforces, and the rules this guide states as requirements. Choices that are yours to make are raised as notes, never as a reason to hold the merge: whether a release allows rollback, and how the short and long descriptions and release notes are worded, as long as they stay within the manifest's validated limits.

## Pre-Publish Checklist

Before publishing to your own registry — or before opening / updating a PR on the Start9-Community fork — walk through this. For community submissions, these checks must pass **before** you open the PR: the merge triggers the build, and anything wrong will ship directly to community-beta.

1. **SDK is current.** Compare `npm view @start9labs/start-sdk version` with the pin in `package.json`. If a newer SDK is out, bump to it first ([Bumping the SDK](./maintaining-a-package.md#bumping-the-sdk)) — every check below runs against it. A PR on an outdated SDK costs a review round trip.
2. **Tag convention followed.** Your version tag matches [Git Tag Conventions](./versions.md#git-tag-conventions).
3. **All checks pass.** `tsc --noEmit`, tests, and the pack step must be green.
4. **README is current.** Every action, volume, port, dependency, and limitation matches the code. No version numbers anywhere — see [Writing READMEs](./writing-readmes.md).
5. **Tested end-to-end on StartOS.** Installed cleanly, service started, UI loaded (if applicable), health checks went green. Uninstall and reinstall to confirm teardown works.

## Available on Start9 badge

Once your package is on a Start9 registry, the upstream project can say so in its README with the official badge, the way many READMEs show an app store's. Offer it to the upstream maintainers when you publish: paste the snippet below into an issue or pull request on their repository, with your package's ID in place of `YOUR-PACKAGE-ID`.

<!-- prettier-ignore -->
```html
<a href="https://marketplace.start9.com/?registry=https:%2F%2Fcommunity-registry.start9.com&id=YOUR-PACKAGE-ID"><picture><source media="(prefers-color-scheme: dark)" srcset="https://start9.com/design/badge/badge_dark.svg"><img src="https://start9.com/design/badge/badge_light.svg" alt="Available on Start9"></picture></a>
```

The badge follows the reader's light or dark mode and links to the package's page on the Start9 Marketplace. For a package on the Start9 registry rather than the community one, drop `community-` from the link. Never redraw the badge or change its colors; [start9.com/design](https://start9.com/design) has both versions as SVG and PNG, and the rules for using Start9's marks.
