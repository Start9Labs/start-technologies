# Threat model — start-registry

What the registry server defends against. The positions shared by every product, and the meaning of each section, are in the [root threat model](../../THREAT_MODEL.md). What a registry can do to a StartOS server that connects to it is in the [StartOS threat model](../start-os/THREAT_MODEL.md).

## Assets

- The index: which packages and OS versions the registry lists, at which URLs, with which commitments and signatures.
- Signer and admin authorization.
- Private package entries and their archive decryption material.
- Metrics and the device information clients send.

## Trusted parties

- **The registry's admins.** An admin authorizes signers, manages admins, readers and categories, and has publishing authority for all packages and OS versions.
- **The registry host and its operator.**

## In scope

- **An anonymous client.** It can read the public index and fetch public assets, but must not change the index.
- **An unauthorized reader.** The registry reveals private package entries and their archive decryption material only to admins, the package's authorized publishers, and the archive's designated readers.
- **A package signer.** Admins authorize signers. A package signer is confined to the version range an admin authorized it for: it must not publish, remove or change versions of a package outside that range, create a package, or perform admin actions.
- **An OS asset signer.** It manages assets only for the OS versions it is authorized on.
- **An asset endorser.** Endorsing an asset must not confer publishing rights.
- **A mirror or CDN serving an asset.** It cannot alter an asset without failing the commitment the uploader signed.
- **A mirror registry's upstream.** A mirror copies its upstream's index; it must not let that upstream change the mirror's admins or identity.
