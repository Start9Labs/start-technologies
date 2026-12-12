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

A threat model states the boundaries a product is meant to enforce, including those that contain an attacker's existing access. A finding that defeats an in-scope guarantee is a defect even if no release enforced it. [SECURITY.md](SECURITY.md) defines which defects are vulnerabilities and how to report them.

## Sections

Product models use these sections where applicable:

- **Assets** — what the product protects.
- **Trusted parties** — whom the product relies on and what authority it entrusts to them. Using that authority after a compromise is out of scope; crossing another boundary is not.
- **In scope** — the attackers the product defends against and the guarantees it makes against them.
- **Out of scope** — attacks or effects the product does not promise to prevent.
- **Planned** — guarantees on the roadmap that the product does not yet make.

## Every product

### Out of scope

- **A malicious or compromised service using access it already has.** Running code in a service does not authorize access beyond that service's boundaries.
- **Zero-days in upstream isolation components**, such as the Linux kernel, LXC, AppArmor and WireGuard. Report them privately to the upstream project; private reports to Start9 are also welcome. Start9 tracks upstream CVEs and ships their patches, but issues no bounty for upstream-only flaws. Mistakes in how Start9 uses or configures those components are not covered by this exclusion.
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
