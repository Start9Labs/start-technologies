# Threat model — start-registry

What the registry server defends against. The positions shared by every product, and the meaning of each section, are in the [root threat model](../../THREAT_MODEL.md). What a registry can do to a StartOS server that connects to it is in the [StartOS threat model](../start-os/THREAT_MODEL.md).

## Assets

- The index: which packages and OS versions the registry lists, at which URLs, with which commitments and signatures.
- Signer and admin authorization.
- Private packages, readable only by their reader keys.
- Metrics and the device information clients send.

## Trusted parties

- **The registry's admins.** An admin authorizes signers, manages admins, readers and categories, and passes every publishing check.
- **The registry host and its operator.**

## In scope

- **An anonymous client.** A client without a registered key reads the public index and downloads public assets. It must not change the index or read a private package.
- **A package signer.** Admins authorize signers. A package signer is confined to the version range an admin authorized it for: it must not publish, remove or change versions of a package outside that range, create a package, or perform admin actions.
- **An OS asset signer.** It manages assets only for the OS versions it is authorized on.
- **A mirror or CDN serving an asset.** It cannot alter an asset without failing the commitment the uploader signed.
- **A mirror registry's upstream.** A mirror copies its upstream's index; it must not let that upstream change the mirror's admins or identity.

## Out of scope

- **Signatures endorsing an asset.** An endorsement adds a signature for clients to weigh; it grants no publishing rights.
