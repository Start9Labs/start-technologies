# Threat model — start-cli

What `start-cli` defends against. The positions shared by every product, and the meaning of each section, are in the [root threat model](../../THREAT_MODEL.md).

## Assets

- The user's identity key, which authenticates them to servers, registries and tunnels.
- Package signing keys in a packaging workspace.
- Credentials the user types, such as a server's master password.

## Trusted parties

- **The user's machine and account.**
- **The directory tree the CLI runs in.** Hierarchical workspace configuration takes effect from the current tree by design. Running `start-cli` inside a tree you have not read is comparable to running `make` in one: the tree chooses the host and registry the CLI talks to, and packing a package runs its code and image builds.

## In scope

- **The network between the CLI and a server, registry or tunnel.** A network attacker must not read or alter keyed RPC, or reuse a signed request against another host or at another time. A failed encrypted exchange never falls back to plaintext.
- **A server, registry or tunnel the CLI talks to.** It must not obtain the user's private keys, or a signature it can replay against a different host.

## Out of scope

- **A registry's key changing after first contact.** The CLI warns and continues.
- **`--insecure`**, which disables TLS verification at the user's request.
