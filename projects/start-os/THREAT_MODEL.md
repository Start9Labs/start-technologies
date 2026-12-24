# Threat model — StartOS

What StartOS defends against. The positions shared by every product, and the meaning of each section, are in the [root threat model](../../THREAT_MODEL.md).

## Assets

- Control of the server: the RPC API, the web UI, SSH, and root on the host.
- Each service's data, secrets and configuration, and the funds some services hold.
- The server's identity: its Root CA key, its signing identity key and its SSH host key.
- Backups, and the credentials for the targets they are written to.

## Trusted parties

- **The owner.** StartOS has one administrator. The master password, a web or CLI session, an SSH key, the local authentication cookie and a bearer token each grant full control of the server.
- **Keys the owner trusts.** StartOS accepts a package-trusted key's signature for any package and an update-trusted key's signature for StartOS updates. [Trusted Keys](docs/src/trusted-keys.md) describes how registry selection and explicit trust decisions affect these keys.

## In scope

- **The Internet.** An Internet client reaches only the addresses the owner made public. Every other binding stays unreachable from outside the server's private networks.
- **A device on the LAN.** A LAN device is a private client by design: it reaches every address enabled for private access. It must not reach a binding that is internal-only, has LAN access disabled, or is restricted to a WireGuard gateway, and it must not gain control of the server without the owner's credentials.
- **A device on the LAN before setup completes.** Any device that reaches the setup wizard can claim an unconfigured server. That is in scope only when the claim leaves a permanent compromise the owner cannot detect; a claim the owner can see, reset and respond to is griefing.
- **A malicious or compromised service.** StartOS isolates each service in its own container. Code in a service must not:
  - gain root on the host or control of the server;
  - act on the host or on other services through the effects API beyond the permissions of the calling service;
  - access another service's filesystem except through a dependency mount, confined to the mounted volume path and the access mode it was mounted with;
  - obtain a new [shared-volume mount](docs/src/shared-volumes.md#grant-service-access) without an owner grant to the calling service, or exceed the granted source or access mode. Revocation does not guarantee that previously opened handles stop working.
- **A malicious website in the owner's browser.** Cross-site requests, DNS rebinding and other browser-borne attacks must not act on the server or its services with the owner's authority.
- **A registry.** Registries carry some trust: they choose what to list and which keys to offer. A registry must not be able to get an archive installed that no trusted key signed, or one whose package id or version differs from what the owner chose to install, and a mirror or CDN serving an asset cannot alter it without failing its signed commitment.
  StartOS shows an advisory only when a key trusted for packages or StartOS updates, as appropriate,
  signed its subject, ID and specification.
- **A malicious backup target.** A backup target, or whoever controls the share or disk, must not be able to do anything besides roll a backup back to an earlier genuine state or make it unavailable. It must not read backup contents, alter what a restore produces, or learn the master password from what the backup stores beyond an offline guess against its password hash.
- **Network privacy the product promises.** An onion service does not reveal the server's address, and an outbound gateway carries the traffic routed through it.

## Out of scope

- **Physical access.** Physical access to the server is root access. The master password does not encrypt the data drive ([Architecture](docs/src/architecture.md#physical-access)).
- **A member of the `startos` group.** The local authentication cookie is readable by that group and grants full control.
- **The legacy backup format.** Its threat model was smash-and-grab: someone who takes a copy of the backup without the password. Accepting legacy backups and converting them to the current format on the owner's request are intentional.
- **The rule blocking services from sending DNS straight to the gateway.** It steers package developers onto the system resolver; it is not a security boundary.
- **Scope of MCP and bearer tokens.** A bearer token, including one an MCP client uses, is full root by design. Tokens have no scopes.
- **What a public interface's own service permits.** StartOS controls whether an address is reachable; the service behind it authenticates its own users.

## Planned

- **Signed OS update metadata.** Update images are signed. Binding the signature to the version and platform it is published under is planned; until then, which signed image a registry offers as which version is not a guarantee.
- **Owner grants for dependency mounts.** Which other package's volumes a service may mount is to be gated on an owner grant. Until then, the choice of volume is not a boundary.
- **Network isolation between service containers.** Until it ships, a service reaching another service over the container network does not cross a boundary.
