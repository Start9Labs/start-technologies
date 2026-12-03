# Threat model — Documentation website

What docs.start9.com defends against. The positions shared by every product, and the meaning of each section, are in the [root threat model](../../THREAT_MODEL.md).

The site is static mdBook output with no backend, no login and no user-supplied content.

## Assets

- The integrity of the published instructions, including the commands and download links readers run.

## Trusted parties

- **Contributors whose changes are merged**, and the publishing pipeline that deploys `live-docs`.

## In scope

- **A visitor or a crafted link.** Neither must run script in the site's origin.
- **A pull request to `live-docs`.** It may edit the docs-site tree and published books, not the product code or SDK package template carried on the branch. Those are written by release sync; see [Branches and channels](../../AGENTS.md#branches-and-channels).
