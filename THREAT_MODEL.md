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

A threat model says what a product is meant to defend against. It states the intended guarantee, not what the code happens to enforce: a finding that defeats a guarantee listed here is a defect even when the code never enforced it, and a finding that only shows a property listed as out of scope is hardening. [SECURITY.md](SECURITY.md) defines which defects are vulnerabilities and how to report one; these files settle whether a finding is inside the threat model at all.

## Sections

Each product's file has the same sections:

- **Assets** — what an attacker wants.
- **Trusted parties** — whom the product relies on. An attack that relies on one of them already being compromised is out of scope.
- **In scope** — the attackers the product defends against, and the guarantee it gives each of them.
- **Out of scope** — attacks the product does not defend against. Fixes for them are hardening, welcome as public issues and pull requests.
- **Planned** — guarantees on the roadmap that do not hold yet. A finding against one is hardening until the guarantee moves to In scope.

## Every product

### Out of scope

- **An already-malicious package or service.** Anything that requires hostile code running in a package or service is hardening. A service whose upstream application an outside attacker has exploited counts as malicious: what that attacker can do next from inside the service is hardening too, not a vulnerability. Hardening that limits the impact of a compromised service, such as isolation between services and from the host, is still wanted.
- **Tampering with hardware before the owner receives it**, such as a prepared second-hand disk or modified device.
- **Unprivileged local user accounts on the host.** No product defends its host against a local account; the products are single-owner appliances.
- **Denial of service, and loss of availability alone.** A vulnerability needs loss of funds, or someone else gaining control of a server, a service or its data ([SECURITY.md](SECURITY.md#what-we-treat-as-a-vulnerability)). A crash or outage an attacker can cause is a bug, not a vulnerability.
- **Actions the owner approves**, including installing software signed by a key the owner chose to trust and overriding a trust warning.

### Trusted parties

- **Signing keys the owner trusts.** Where a product manages trusted keys, as StartOS does, these are the keys the owner trusted, which default to Start9's. Elsewhere they are Start9's signing keys: the keys StartWRT verifies updates with, the key signing the `stable` apt suite, and the npm account publishing the SDK.
- **Start9's build and release infrastructure.**
- **The owner's own client devices.** A malicious website the owner visits is not trusted: cross-site attacks against a product's web interfaces are in scope.

## Keeping these files current

A change that adds, removes or narrows a guarantee updates the product's threat model in the same change: a security feature that expands what a product defends against moves the guarantee into In scope, and a deliberate trade-off goes under Out of scope. See [AGENTS.md](AGENTS.md#threat-models).
