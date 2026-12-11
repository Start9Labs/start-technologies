# Threat model — Marketplace website

What marketplace.start9.com defends against. The positions shared by every product, and the meaning of each section, are in the [root threat model](../../THREAT_MODEL.md).

The site is a static single-page app with no backend and no login. It reads package registries from the visitor's browser.

## Assets

- The visitor's browser session on marketplace.start9.com.
- What the site tells a visitor about a package.

## In scope

- **A registry the visitor browses.** Any registry can be loaded through the `?registry=` parameter. Content it supplies, such as descriptions and release notes, must not run script in the site's origin.
- **A link to the site.** A crafted link must not run script in the site's origin.

## Out of scope

- **What a registry says about its own packages.** The site shows a registry's listing as that registry publishes it.
