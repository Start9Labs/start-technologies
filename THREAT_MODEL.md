# Threat model

This file holds the positions that apply to every product in this repository. Each product's own threat model builds on it:

| Product               | Threat model                                                                                     |
| --------------------- | ------------------------------------------------------------------------------------------------ |
| StartOS               | [`projects/start-os/THREAT_MODEL.md`](projects/start-os/THREAT_MODEL.md)                         |
| StartWRT              | [`projects/start-wrt/THREAT_MODEL.md`](projects/start-wrt/THREAT_MODEL.md)                       |
| StartTunnel           | [`projects/start-tunnel/THREAT_MODEL.md`](projects/start-tunnel/THREAT_MODEL.md)                 |
| start-registry        | [`projects/start-registry/THREAT_MODEL.md`](projects/start-registry/THREAT_MODEL.md)             |
| start-cli             | [`projects/start-cli/THREAT_MODEL.md`](projects/start-cli/THREAT_MODEL.md)                       |
| Start SDK             | [`projects/start-sdk/THREAT_MODEL.md`](projects/start-sdk/THREAT_MODEL.md)                       |
| Marketplace website   | [`projects/brochure-marketplace/THREAT_MODEL.md`](projects/brochure-marketplace/THREAT_MODEL.md) |
| Documentation website | [`projects/start-docs/THREAT_MODEL.md`](projects/start-docs/THREAT_MODEL.md)                     |

A threat model says what a product is meant to defend against, including the boundaries that contain an attacker's existing access. It states the intended guarantee, not what the code happens to enforce: a finding that defeats a guarantee listed here is a defect even when the code never enforced it, and a finding that only shows a property listed as out of scope is hardening. [SECURITY.md](SECURITY.md) defines which defects are vulnerabilities and how to report one; these files settle whether a finding is inside the threat model at all.

## Sections

Each product's file has the same sections:

- **Assets** — what an attacker wants.
- **Trusted parties** — whom the product relies on. An attack that relies on one of them already being compromised is out of scope.
- **In scope** — the attackers the product defends against, and the guarantee it gives each of them.
- **Out of scope** — attacks the product does not defend against. Fixes for them are hardening, welcome as public issues and pull requests.
- **Planned** — guarantees on the roadmap that do not hold yet. A finding against one is hardening until the guarantee moves to In scope.

## Every product

### Out of scope

- **A malicious or compromised service using its own access.** Code running in a service, whether the package is hostile or an outside attacker exploited its upstream application, has the access that service has. Using that access is hardening. Crossing a boundary a product's threat model says it isolates is in scope.
- **Zero-days in the tools a product relies on for isolation**, such as the Linux kernel, LXC, AppArmor and WireGuard. Reports are still welcome: Start9 tracks those projects' CVEs and ships their patches, but issues no bounty for them.
- **Known side-channel attacks without a general fix**, such as speculative-execution and cache-timing attacks between processes on the same hardware.
- **Tampering with hardware before the owner receives it**, such as a prepared second-hand disk or modified device.
- **Unprivileged local user accounts on appliance hosts.** The appliances are single-owner systems.
- **Denial of service and loss of availability alone.** See the [vulnerability definition](SECURITY.md#what-we-treat-as-a-vulnerability).
- **Use of access the owner approves**, including installing software with an explicitly trusted signer or accepting an untrusted signer after a warning.

### Trusted parties

- **Signing keys the owner trusts.** Where a product manages trusted keys, as StartOS does, the owner's selection governs trust and defaults to Start9's keys. Consumers trust Start9's signing key for the `stable` apt suite and its npm publishing account for the SDK. See the [StartWRT model](projects/start-wrt/THREAT_MODEL.md#trusted-parties) for router update trust.
- **Start9's build and release infrastructure.**
- **The owner's own client devices.** A malicious website the owner visits is not trusted: cross-site attacks against a product's web interfaces are in scope.

## Keeping these files current

See [AGENTS.md](AGENTS.md#threat-models) for updating and using the threat models.
