# Threat model — Start SDK

What the SDK and the reusable package CI defend against. The positions shared by every product, and the meaning of each section, are in the [root threat model](../../THREAT_MODEL.md). The isolation between a service and its StartOS host is in the [StartOS threat model](../start-os/THREAT_MODEL.md).

## Assets

- The integrity of packages built with the SDK and its build plumbing (`s9pk.mk`, `pack.mjs`, the package template).
- Secrets the reusable package CI handles for a package repository: its signing key, its registry and storage credentials.

## Trusted parties

- **The package developer and their repository.** The SDK runs inside the developer's own service, and the reusable CI runs the repository's own build with the repository's own secrets.
- **The npm registry and the dependencies a package installs.**

## In scope

- **A pull request from a fork.** It must not obtain the repository's secrets or publish a package.
- **Defaults the SDK chooses for a package**, such as generated credentials and the interfaces it exposes. A default the SDK picks must not expose a service's data to an attacker the [StartOS threat model](../start-os/THREAT_MODEL.md) places in scope.

## Out of scope

- **The SDK as an isolation boundary.** Package code can call the container runtime and the effects socket directly. Isolation is enforced by StartOS.
- **A package's own build code reading its own secrets.** The repository's build runs with them by design.
