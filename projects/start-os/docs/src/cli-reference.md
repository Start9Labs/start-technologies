# start-cli Reference

The primary CLI for managing a StartOS server. Connect via [SSH](ssh.md) to run commands locally, or use `--host` to manage a server remotely. Pass `-h` at any level to see subcommands and options.

Service developers will find the [S9PK Packaging](#s9pk-packaging) and [Registry](#registry) sections especially useful. The `tunnel` subcommand group is documented separately in the [StartTunnel CLI Reference](/start-tunnel/cli-reference.html).

## Global Options

These apply to all subcommands.

- `-c, --config <PATH>` — Configuration file path
- `-H, --host <URL>` — StartOS server URL
- `-r, --registry <URL>` — Registry URL
- `--registry-hostname <HOST>` — Registry server hostname
- `--s9pk-s3base <URL>` — Base URL for publishing s9pks
- `--s9pk-s3bucket <BUCKET>` — S3 bucket for publishing
- `-t, --tunnel <URL>` — Tunnel server address
- `-p, --proxy <URL>` — HTTP/SOCKS proxy
- `--id-key-path <PATH>` — Identity signing key path (`--developer-key-path` is accepted as an alias)
- `--id-key-gpg <KEY>` — Sign through gpg-agent with this GnuPG key (fingerprint, key ID, or user ID) instead of the identity key file

## Shell Completion

The Debian package and StartOS image enable Bash tab completion automatically in new shells. For other installations, add `eval "$(start-cli completions bash)"` to `~/.bashrc`. `start-cli completions <shell>` also supports Zsh, fish, elvish, and PowerShell.

## From the Browser Console

The same API is reachable from the StartOS web interface. While logged in, open your browser's developer console and call a command through `rpcClient.rpc`, writing its path in camelCase and passing its arguments as an object:

```js
await rpcClient.rpc.server.setHostname({ hostname: 'my-server' })
await rpcClient.rpc.package.start({ id: 'bitcoind' })
```

## Authentication

Log in, log out, manage enrolled device keys and bearer tokens, and reset the master password.

### `start-cli auth login`

Log in and enroll this device's signing key. Required before running any commands against a remote server.

### `start-cli auth logout <SESSION>`

Remove an enrolled device key.

### `start-cli auth reset-password`

Reset the master password. Must be run locally (via SSH or physical access).

### `start-cli auth get-pubkey`

Retrieve the server's public key.

### `start-cli auth key add <KEY> [--name <NAME>] [--user-agent <USER_AGENT>]`

Enroll a device key without a password or the login rate limit. `--name` and `--user-agent` label it in `auth key list`. The web UI shows this command, with its own key and user agent, when too many login attempts block signing in.

### `start-cli auth key list`

List enrolled device keys, including the web interface's and `start-cli`'s. The key making the request is highlighted.

- `--format` — Output format

### `start-cli auth key remove <KEY>...`

Remove one or more enrolled device keys, ending their sessions.

### `start-cli auth token create --name <NAME>`

Create a bearer token for an API client that cannot sign requests. The token is printed once and is not stored; the client sends it as `Authorization: Bearer <token>`. It appears in `auth token list` under its name and is revoked with `auth token remove` or after 30 days unused.

An MCP client authenticates with the same token to use the server's API as tools at `https://<server-address>/mcp`, over the streamable HTTP transport.

### `start-cli auth token list`

List bearer tokens by ID and name.

- `--format` — Output format

### `start-cli auth token remove <ID>...`

Revoke one or more bearer tokens by the ID `auth token list` shows.

## Server

Restart, shut down, update, and configure the server.

### `start-cli server restart`

Restart the server.

### `start-cli server shutdown`

Shut down the server.

### `start-cli server update`

Apply the newest available OS update from the selected update registry. Pass a registry URL to check that registry once instead. See [Trusted Keys](trusted-keys.md) for signer requirements.

- `--trust` — Explicitly accept an untrusted signer while retaining signature and integrity checks

### `start-cli server update-firmware`

Update the server firmware.

### `start-cli server logs`

Display StartOS system logs. These are also readable and downloadable in the web interface under **System** — see [Logs](logs.md).

- `-l, --limit <N>` — Max entries
- `-f, --follow` — Stream in real-time
- `-c, --cursor <POS>` — Start from cursor
- `-B, --before` — Show logs before cursor
- `-b, --boot <ID>` — Filter by boot ID

### `start-cli server set-log-level <LEVEL>`

Set the running daemon's verbosity for `start-core`/`start-os` code to `error`, `warn`, `info`, `debug`, or `trace`. Dependency logs keep their startup filter. Restarting the daemon restores the startup filter without changing saved configuration. Trace output may include sensitive details; see [Log Level](logs.md#log-level).

### `start-cli server kernel-logs`

Display kernel logs. Same options as `server logs`.

### `start-cli server metrics`

Display server metrics: CPU, RAM, disk, and temperature in °C.

- `--format` — Output format

### `start-cli server time`

Display server time and uptime.

- `--format` — Output format

### `start-cli server device-info`

Display hardware and device information.

- `--format` — Output format

### `start-cli server rebuild`

Tear down and rebuild all service containers.

### `start-cli server trust-ca --cert <PEM>`

Add a PEM-encoded CA root to the StartOS host trust store. Pass the certificate text with `--cert`.
Use shell substitution to read it from a file or standard input:

```sh
start-cli --host https://server.local server trust-ca --cert="$(cat company-root.crt)"
cat company-root.crt | start-cli --host https://server.local server trust-ca --cert="$(cat)"
```

The command requires authentication and reports the certificate subject and SHA-256 fingerprint.
StartOS identifies the root by that fingerprint, so installing the same certificate again keeps a
single copy. StartOS's own HTTPS connections, such as registry, update, and package downloads, trust
the root immediately, and it persists across reboots and OS updates. It is added alongside the
StartOS local Root CA and the distribution trust bundle.

This command changes the host trust store. Services use the trust store provided by their package,
so configure custom roots within a service separately when supported.

- `--format` — Output format

### `start-cli server set-hostname <HOSTNAME>`

Set the server's name, which is its `.local` address without the `.local` on the end.

### `start-cli server set-smtp`

Configure SMTP for email notifications.

- `--host <HOST>` — SMTP server hostname (required)
- `--port <PORT>` — SMTP port (required)
- `--from <EMAIL>` — Sender address (required)
- `--username <USER>` — Auth username (required)
- `--password <PASS>` — Auth password
- `--security <MODE>` — `starttls` or `tls` (required)

### `start-cli server test-smtp`

Send a test email to verify SMTP configuration.

- `--host <HOST>` — SMTP server hostname (required)
- `--port <PORT>` — SMTP port (required)
- `--from <EMAIL>` — Sender address (required)
- `--to <EMAIL>` — Recipient address (required)
- `--username <USER>` — Auth username (required)
- `--password <PASS>` — Auth password (required)
- `--security <MODE>` — `starttls` or `tls` (required)

### `start-cli server clear-smtp`

Remove SMTP configuration and credentials.

### `start-cli server set-language <LANGUAGE>`

Set the system display language.

### `start-cli server set-keyboard <KEYBOARD>`

Set the keyboard layout.

### `start-cli server set-echoip-urls [URLS...]`

Set the Echo IP service URLs used for external IP detection.

### `start-cli server governor [SET]`

View or set the CPU governor (e.g., `performance`, `powersave`).

- `--format` — Output format

### `start-cli server epp [SET]`

View or set the CPU energy/performance preference. StartOS applies `balance_power`
on Librem Mini v2 systems when no preference is saved and the setting is available.

- `--format` — Output format

### `start-cli server experimental zram`

Enable or disable ZRAM compressed swap.

- `--enable` — Enable zram

### `start-cli server registries list`

List the registries this server's Marketplace is connected to, with their names.

- `--format` — Output format

### `start-cli server registries add <URL>`

Connect a registry. The keys it offers that the server doesn't already have become trusted for packages; prints their IDs. See [Trusted Keys](trusted-keys.md#keys-from-registries).

- `--name <NAME>` — Name to show for the registry instead of its own

### `start-cli server registries remove <URL>`

Disconnect a registry, including the Start9 Registry and the Community Registry, which the web interface doesn't remove. The registry that provides StartOS updates can't be removed until another is chosen with `set-os`. Prints the IDs of keys the registry added that no connected registry still offers; remove them with `server trusted-keys remove`.

### `start-cli server registries set-os <URL>`

Use a connected registry for StartOS updates. The keys it offers become trusted for StartOS updates; prints their IDs.

### `start-cli server trusted-keys list`

List trusted keys by ID, with each key's name and whether it is trusted for packages and for StartOS updates. See [Trusted Keys](trusted-keys.md).

- `--format` — Output format

### `start-cli server trusted-keys add <PUBLIC_KEYS>...`

Import Ed25519 public keys in PEM or armored GPG format. Put options before `--` and the quoted keys after it. Newly added keys are trusted for packages; `--trust-for os` additionally trusts them for StartOS updates.

- `--name <NAME>` — Name for the keys; blank names each GPG key after its identity
- `--trust-for <marketplace|os>` — Grant this trust to every imported key, including keys already present

### `start-cli server trusted-keys update <ID>`

Rename a key and set both trust selections at once.

- `--name <NAME>` — New name (required)
- `--marketplace <true|false>` — Trust for packages (required)
- `--os <true|false>` — Trust for StartOS updates (required)

### `start-cli server trusted-keys remove <ID>`

Remove a key. Keys a connected registry offers can't be removed; distrust them with `update` instead.

### Server Host Management

Manage network addresses and bindings for the server UI host.

### `start-cli server host address list`

List all addresses assigned to the server host.

- `--format` — Output format

### `start-cli server host address domain private add <FQDN> <GATEWAY>`

Add a private domain to the server host.

### `start-cli server host address domain private remove <FQDN>`

Remove a private domain from the server host.

### `start-cli server host address domain public add <FQDN> <GATEWAY> <INTERNAL_PORT>`

Add a public domain to the server host.

- `--acme <PROVIDER>` — ACME provider for certificate

### `start-cli server host address domain public remove <FQDN>`

Remove a public domain from the server host.

### `start-cli server host binding list`

List network bindings for the server host.

- `--format` — Output format

### `start-cli server host binding reassign-port <INTERNAL_PORT> <EXTERNAL_PORT>`

Change the server binding's assigned external port, preserving its address enable/disable settings. The chosen port must be available and not reserved for a host daemon. The server UI's SSL port is fixed at 443; `--ssl` accepts 443 to retain or restore that assignment.

- `--ssl` — Change the assigned SSL port instead of the non-SSL port

Preferred ports stay unchanged. TLS domains continue to use the preferred port when a shared TLS listener serves it; otherwise they use the assigned SSL port. Update any router forwarding rules for addresses whose port changes.

### `start-cli server host binding set-address-enabled <INTERNAL_PORT>`

Enable or disable a specific address binding.

- `--address <ADDRESS>` — Address to modify (required)
- `--enabled <true|false>` — Enable or disable
- `--allow-insecure` — Accept readable and alterable plaintext traffic, including passwords; required to enable a [plain-HTTP private address](interfaces.md#plain-http-private-addresses) on an insecure gateway

## Services

Install, start, stop, and manage service packages.

### `start-cli package list`

List all installed packages.

- `--format` — Output format

### `start-cli package install [ID] [VERSION]`

Install a package from the registry or sideload a local `.s9pk` file.

- `-s, --sideload` — Install from local file
- `--trust` — Explicitly accept an untrusted signer while retaining signature and integrity checks

Registry installs and sideloads require a signer [trusted](trusted-keys.md) for packages by default.

### `start-cli package start <ID>`

Request that a service run. If active critical tasks block execution, the CLI warns and records running intent. The service starts automatically when its blocking tasks clear.

### `start-cli package stop <ID>`

Stop a running service.

### `start-cli package restart <ID>`

Restart a running service. If the service is still starting, StartOS lets startup
complete, then stops and starts the service again. Repeated restart requests during
the same startup coalesce into one additional restart.

### `start-cli package uninstall <ID>`

Remove a package and its data. See [Uninstalling](uninstalling.md).

- `--soft` — Keep the package's data
- `--force` — Remove the package even when its own uninstall step fails or can't run

### `start-cli package logs <ID>`

Display logs from a service. These are also readable and downloadable on the service's **Logs** tab in the web interface — see [Logs](logs.md).

- `-l, --limit <N>` — Max entries
- `-f, --follow` — Stream in real-time
- `-c, --cursor <POS>` — Start from cursor
- `-B, --before` — Show logs before cursor
- `-b, --boot <ID>` — Filter by boot ID

### `start-cli package attach <ID> [-- COMMAND]`

Open a shell inside a service's subcontainer (within the LXC container), or run a one-off command. If the service has only one subcontainer, you are placed directly into it; if there are multiple, you will be prompted to choose. See [Accessing Service Containers](service-containers.md) for details.

- `-n, --name <NAME>` — Select the subcontainer by name; the package's README lists them
- `-s, --subcontainer <GUID>` — Select the subcontainer by its internal Guid, or a prefix of it (names go to `-n`)
- `-i, --image-id <ID>` — Select the subcontainer by the image it runs
- `-u, --user <USER>` — Run as this user instead of the image's default
- `--force-tty` — Force TTY mode

### `start-cli package stats`

Display LXC container memory usage and limit for every installed service. It does not report CPU use.

- `--format` — Output format

### `start-cli package rebuild <ID>`

Rebuild a service's container.

### `start-cli package installed-version <ID>`

Show the installed version of a package.

- `--format` — Output format

### `start-cli package cancel-install <ID>`

Cancel a pending install or download.

### `start-cli package set-outbound-gateway <PACKAGE> [GATEWAY]`

Override the outbound gateway for a specific service, taking precedence over the system-wide default.

### `start-cli package action run <PACKAGE_ID> <ACTION_ID> <INPUT>`

Run a service action (e.g., show credentials, configure settings).

- `-p, --package-id <ID>` — Package identifier
- `--format` — Output format

### `start-cli package action get-input <ACTION_ID>`

Retrieve the input spec for a service action.

- `-p, --package-id <ID>` — Package identifier
- `--format` — Output format

### `start-cli package action clear-task <PACKAGE_ID> <REPLAY_ID>`

Clear a pending service task.

- `--force` — Force clear even if running

### `start-cli package backup restore <TARGET_ID> [IDS...]`

Restore one or more packages from a backup.

- `--server-id <ID>` — Server identifier

### `start-cli package backup restore-checkpoint <TARGET_ID> <PACKAGE_ID=SNAPSHOT_ID>...`

Restore one or more services from selected automatic checkpoints. Obtain the
snapshot IDs from `start-cli backup checkpoint list` or `backup checkpoint discover`.

- `--server-id <ID>` — Source StartOS server ID; defaults to this server
- `--prompt-password` — Ask for the backup password when the target has no saved credential. Selecting a source server prompts automatically.

### Service Host Management

Manage network addresses and bindings for a service host.

### `start-cli package host address list`

List all addresses for a service host.

- `--format` — Output format

### `start-cli package host address domain private add <FQDN> <GATEWAY>`

Add a private domain to a service host.

### `start-cli package host address domain private remove <FQDN>`

Remove a private domain from a service host.

### `start-cli package host address domain public add <FQDN> <GATEWAY> <INTERNAL_PORT>`

Add a public domain to a service host.

- `--acme <PROVIDER>` — ACME provider for certificate

### `start-cli package host address domain public remove <FQDN>`

Remove a public domain from a service host.

### `start-cli package host binding list`

List network bindings for a service host.

- `--format` — Output format

### `start-cli package host <PACKAGE> binding <HOST> reassign-port <INTERNAL_PORT> <EXTERNAL_PORT>`

Change a service binding's assigned external port, preserving its address enable/disable settings. The chosen port must be available, above 1024, and not reserved for a host daemon. The assignment survives service restarts.

- `--ssl` — Change the assigned SSL port instead of the non-SSL port

Preferred ports stay unchanged, with the same shared-TLS behavior as [server bindings](#start-cli-server-host-binding-reassign-port-internal_port-external_port).

### `start-cli package host binding set-address-enabled <INTERNAL_PORT>`

Enable or disable a specific address binding for a service.

- `--address <ADDRESS>` — Address to modify (required)
- `--enabled <true|false>` — Enable or disable
- `--allow-insecure` — Accept readable and alterable plaintext traffic, including passwords; required to enable a [plain-HTTP private address](interfaces.md#plain-http-private-addresses) on an insecure gateway

## Backups

Create backups and manage registered local-folder, drive-folder and network-share targets. Register local and drive targets in **System → Backup Targets**, then obtain their IDs with `start-cli backup target list`. Direct `disk-<logicalname>` IDs are replaced by registered IDs; existing `cifs-N` IDs remain valid.

Target info/mount and package restore read the backup password from `BACKUP_PASSWORD` or prompt for it. CIFS add/update read `CIFS_PASSWORD` or prompt; an empty password selects guest access.

### `start-cli backup create <TARGET_ID> <PASSWORD>`

Create a backup of all or selected packages. The backup continues in the background; `start-cli backup history list` reports its result.

- `--old-password <PASS>` — Previous backup password (for re-encryption)
- `--package-ids <IDS>` — Limit to specific packages
- `--shared-volume-ids <IDS>` — Limit to specific shared volumes

### `start-cli backup estimate-capacity <TARGET_ID>`

Estimate per-service automatic-backup storage and next-run staging requirements
before creating a schedule. With no service filters it includes every currently
installed service; with no version-history rules it estimates latest-only
retention. The command previews the supplied rules even when the location has a
saved history policy. Adding a schedule preserves an established history policy;
use `backup policy preview-change` and `backup policy apply` to change it.
The result separates live data, retained and archived checkpoints, staging
headroom, and the conservative projected peak. A schedule created without
filters also includes services installed in the future, whose size cannot yet
be estimated.

- `--package-ids <IDS>` — Include only comma-separated package IDs
- `--exclude-package-ids <IDS>` — Include current and future services except
  these comma-separated IDs
- `--system-data <include|exclude>` — Include or exclude StartOS System data
  independently of the service filters
- `--keep-rule <INTERVAL:COVERAGE>` — Estimate a version-history rule; accepts
  the same repeatable duration syntax as `backup job add`
- `--service-keep-rule <PACKAGE_ID=INTERVAL:COVERAGE>` — Estimate a retention
  rule for one service; repeat the option to add more rules or services
- `--service-latest-only <PACKAGE_ID>` — Estimate latest-checkpoint-only
  retention for one or more comma-separated service IDs

### Automatic backup schedules

#### `start-cli backup job list`

List automatic backup schedules, their IDs, timing, target state, and next-run
status.

#### `start-cli backup job add <NAME> <TARGET_ID>`

Create an automatic backup schedule. It defaults to all current and future
services, daily at 03:00 UTC, and latest-checkpoint-only retention.

- `--cron <CRON>` — Five-field cron schedule. For example, `15 * * * *` runs at
  15 minutes past every hour.
- `--timezone <ZONE>` — IANA timezone; defaults to `UTC`
- `--package-ids <IDS>` — Include only comma-separated package IDs
- `--exclude-package-ids <IDS>` — Include current and future services except
  these comma-separated IDs
- `--system-data <include|exclude>` — Include or exclude StartOS System data
  independently of the service filters
- `--keep-rule <INTERVAL:COVERAGE>` — Retain versions at this interval for this
  coverage. Repeat for multiple rules; suffixes are `s`, `m`, `h`, `d`, and `w`.
  For example, `--keep-rule 1h:1d --keep-rule 1d:1w` retains hourly versions for
  one day and daily versions for one week.
- `--service-keep-rule <PACKAGE_ID=INTERVAL:COVERAGE>` — Override retention for
  one service. Repeat it to build multiple rules or configure more services.
- `--service-latest-only <PACKAGE_ID>` — Override one or more comma-separated
  services to retain only their latest checkpoint.
- `--disabled` — Create the schedule paused

Run `start-cli backup job run-now <ID>` after creating the schedule when you
want the first backup immediately.

#### `start-cli backup job edit <ID>`

Update only the supplied schedule settings. Timing flags, service-selection
flags, and repeated `--keep-rule` values use the same forms as `job add`.
Version-history flags change the schedule defaults used for histories created
later. Existing service histories keep their policies because several schedules
can share one history. Use `backup policy preview-change` and `backup policy
apply` to change an existing history.

- `--name <NAME>` — Change the display name
- `--all-services` — Include every current and future service
- `--system-data <include|exclude>` — Change System-data inclusion without
  changing the current/future service-selection mode
- `--latest-only` — Set the schedule default to the newest checkpoint only
- `--service-keep-rule <PACKAGE_ID=INTERVAL:COVERAGE>` — Add or replace a
  service-specific schedule default; repeat for multiple rules
- `--service-latest-only <PACKAGE_ID>` — Set comma-separated services to
  latest-checkpoint-only by default
- `--use-default-retention <PACKAGE_ID>` — Remove service-specific overrides
  from comma-separated services so they inherit the schedule default

#### Schedule state and target recovery

- `start-cli backup job enable <ID>` — Resume an automatic schedule
- `start-cli backup job disable <ID>` — Pause an automatic schedule
- `start-cli backup job delete <ID>` — Delete the schedule definition
- `start-cli backup job run-now <ID>` — Run the schedule immediately
- `start-cli backup job retry-target <TARGET_ID>` — Reconnect a
  target and resume its paused schedules
- `start-cli backup job reassign-target <ID> <TARGET_ID>` — Move a
  schedule to another target. Pass `--wait-for-schedule` to avoid an immediate
  run.

### Activity and checkpoint history

The commands `backup job add`, `retry-target`, `reassign-target`, and
`backup checkpoint delete-archived` prompt for the current master password.
If the location needs its original password, StartOS asks for it separately.
For automation, supply `BACKUP_MASTER_PASSWORD` and, when needed,
`OLD_BACKUP_PASSWORD` through a protected environment.
`backup checkpoint discover` and restores use `BACKUP_PASSWORD` for the backup
password. Automatic restores use the saved credential by default when available.
Use `--prompt-password` for a local restore without a saved credential.

- `start-cli backup activity list` — List manual backup, automatic backup, and
  restore activity
- `start-cli backup checkpoint list` — List automatic checkpoint history known to
  this server
- `start-cli backup checkpoint discover <TARGET_ID> <SERVER_ID>` — Read
  automatic history directly from an encrypted target
- `start-cli backup checkpoint delete-archived` — Delete selected archived
  checkpoint IDs for a target and package. Active checkpoints are rejected; use
  the command's `-h` output for positional argument details.

### Retention policies

Find the backup location ID with `start-cli backup target list` and set
`target_id` to that ID. Preview every retention change before applying it:

```sh
start-cli backup policy preview-change "$target_id" bitcoind --keep-rule 1h:1d --keep-rule 1d:1w
```

Then apply the identical policy and repeat `--confirm-removal` for every
checkpoint ID listed in the preview:

```sh
start-cli backup policy apply "$target_id" bitcoind --keep-rule 1h:1d --keep-rule 1d:1w \
  --confirm-removal <CHECKPOINT_ID>
```

Use `--latest-only` instead of `--keep-rule` to retain only the newest automatic
checkpoint. Apply fails if the confirmation set differs from a fresh preview,
which prevents stale or unintended deletion.

### Using the CLI for UI workflows

Most UI backup actions have a direct `start-cli` command:

- backup locations use `backup target list|create|find|inspect|rename|remove`,
  `backup target update-cifs`, and `backup target delete-legacy`;
- one-time backups use `backup create`;
- automatic schedules use `backup job list|add|edit|enable|disable|run-now|delete`,
  with `retry-target` and `reassign-target` for repair. Use
  `backup job set-enabled-bulk <JOB_ID>... --enabled false` to pause several
  jobs together, or `--enabled true` to resume them;
- estimates, activity, history, version-history changes, and new-service
  decisions use `backup estimate-capacity`, `backup activity`, `backup checkpoint`,
  `backup policy`, and `backup review`;
- manual restores use `package backup restore`, automatic restores use `package
backup restore-checkpoint`, and a UI-style selection mixing manual and
  automatic checkpoints uses `package backup restore-mixed` with repeatable
  `--checkpoint PACKAGE_ID=SNAPSHOT_ID` values and `--manual-ids`.

Use `backup checkpoint refresh <TARGET_ID>` to refresh history on a known
target using its saved unlock credentials.

`backup job validate`, `backup job delete-with-backups`,
`backup checkpoint delete-archived-snapshots-bulk`, and `backup policy estimate`
read their JSON-RPC parameters from standard input. To remove only a schedule,
use `backup job delete <JOB_ID>`. To delete archived checkpoints for one
service, use `backup checkpoint delete-archived`.

### New-service reviews

- `start-cli backup review list` — List newly installed services awaiting a
  decision and the current automatic schedules available to each review
- `start-cli backup review decide <PACKAGE_ID> --decision <JOB_ID=add|skip>` —
  Include or exclude the service for a current schedule. Repeat `--decision`
  for every schedule returned by a fresh `backup review list`; if schedules
  change in between, StartOS asks you to list them again rather than applying a
  partial decision. Use `--dismiss` alone to clear the recommendation and
  leave all schedules unchanged.

### `start-cli backup history list`

List past backups and their reports, newest first.

- `--offset <N>` — Number of most recent backups to skip (default `0`)
- `--limit <N>` — Maximum number of backups to return (default `10`)
- `--format` — Output format

### `start-cli backup target list`

List configured backup targets.

- `--format` — Output format

### `start-cli backup target info <TARGET_ID> <SERVER_ID>`

Display backup information for a target.

- `--format` — Output format

### `start-cli backup target mount <TARGET_ID>`

Mount a backup target.

- `--server-id <ID>` — Server identifier
- `--allow-partial` — Leave media mounted even if backupfs fails

### `start-cli backup target umount [TARGET_ID]`

Unmount a backup target.

### `start-cli backup target delete-legacy <TARGET_ID>`

Delete this server's legacy (V1) backup from a target. The backup is removed
immediately; its space is reclaimed in the background, with a notification
when it finishes.

### `start-cli backup target cifs add <HOSTNAME> <PATH> <USERNAME>`

Add a new CIFS/SMB network share as a backup target.

### `start-cli backup target cifs update <ID> <HOSTNAME> <PATH> <USERNAME>`

Update an existing CIFS backup target.

### `start-cli backup target cifs remove <ID>`

Remove a CIFS backup target.

## Networking

Manage gateways, DNS, ACME certificates, tunnels, port forwards, and SSL vhosts.

### `start-cli net gateway list`

List all gateways.

- `--format` — Output format

### `start-cli net gateway set-name <GATEWAY> <NAME>`

Rename a gateway.

### `start-cli net gateway set-default-outbound <GATEWAY>`

Set the system-wide default outbound gateway, used by every service without its own override.

### `start-cli net gateway set-secure <GATEWAY> [SECURE]`

Mark a gateway's network as trusted, so services' non-SSL addresses are offered on it. See [Secure Gateways](gateways.md#secure-gateways).

- `SECURE` — `true` (the default) or `false`

### `start-cli net gateway unset-secure <GATEWAY>`

Let StartOS decide whether a gateway's network is trusted with unencrypted traffic — it trusts only the loopback and container-bridge gateways.

### `start-cli net gateway check-dns <GATEWAY>`

Test DNS resolution through a gateway.

- `--format` — Output format

### `start-cli net gateway check-port <GATEWAY>`

Test port connectivity through a gateway.

- `--format` — Output format

### `start-cli net gateway forget <GATEWAY>`

Remove a gateway from the system.

### `start-cli net dns set-static [SERVERS...]`

Set static DNS server addresses.

### `start-cli net dns query <FQDN>`

Test DNS resolution for a domain.

- `--format` — Output format

### `start-cli net dns dump-table`

Display the full DNS routing table.

- `--format` — Output format

### `start-cli net ssl generate-certificate <HOSTNAMES>...`

Generate an SSL certificate signed by the system Root CA. The command outputs the private key and full certificate chain in PEM format.

- `HOSTNAMES` — One or more hostnames or IP addresses to include in the certificate (required)
- `--ed25519` — Use Ed25519 instead of the default NIST P-256

### `start-cli net acme init`

Initialize ACME (Let's Encrypt) certificate provisioning.

- `--provider <PROVIDER>` — ACME provider identifier or URL (required)
- `--contact <EMAIL>` — Contact email for the certificate authority

### `start-cli net acme remove`

Remove ACME certificate configuration.

- `--provider <PROVIDER>` — ACME provider to remove (required)

### `start-cli net acme check-challenge <FQDN> <GATEWAY>`

Test whether a certificate authority can reach the domain to validate it. An
ACME authority connects on port `443` regardless of which port the address
itself is served on, so this tests `443` — over IPv4, and over IPv6 where the
gateway has a global address. Reports nothing when the domain needs no such
test: it holds a certificate with life left in it. A domain with no ACME
authority, or one already served on `443`, has no question to ask here.

- `--acme <PROVIDER>` — ACME provider identifier or URL (required)
- `--format` — Output format

### `start-cli net tunnel add <NAME> <CONFIG> [GATEWAY_TYPE]`

Add a WireGuard tunnel gateway.

- `--set-as-default-outbound` — Use this tunnel as the default outbound gateway
- `GATEWAY_TYPE` — `inbound-outbound` or `outbound-only`

### `start-cli net tunnel remove <ID>`

Remove a tunnel gateway.

### `start-cli net forward dump-table`

Display the port forwarding table.

- `--format` — Output format

### `start-cli net vhost add-passthrough`

Add an SSL passthrough vhost.

- `--hostname <HOST>` — Hostname (required)
- `--listen-port <PORT>` — Listen port (required)
- `--backend <ADDR>` — Backend address (required)
- `--public-gateway <ID>` — Public gateway
- `--private-ip <IP>` — Private IP

### `start-cli net vhost remove-passthrough`

Remove an SSL passthrough vhost.

- `--hostname <HOST>` — Hostname (required)
- `--listen-port <PORT>` — Listen port (required)

### `start-cli net vhost list-passthrough`

List SSL passthrough vhosts.

- `--format` — Output format

### `start-cli net vhost dump-table`

Display the full vhost routing table.

- `--format` — Output format

## SSH Keys

Manage authorized SSH keys for server access.

### `start-cli ssh add <KEY>`

Add an SSH public key. Pass the key's text, not its path, as a single quoted argument:

```sh
start-cli ssh add "$(cat ~/.ssh/id_ed25519.pub)"
```

### `start-cli ssh list`

List authorized SSH keys.

- `--format` — Output format

### `start-cli ssh remove <FINGERPRINT>`

Remove an SSH key by the fingerprint `start-cli ssh list` shows for it.

## WiFi

Connect to and manage wireless networks.

### `start-cli wifi add <SSID> <PASSWORD>`

Save a WiFi network and its credentials.

### `start-cli wifi connect <SSID>`

Connect to a saved WiFi network.

### `start-cli wifi remove <SSID>`

Remove a saved WiFi network.

### `start-cli wifi get`

Display the current WiFi connection.

- `--format` — Output format

### `start-cli wifi available`

List available WiFi networks.

- `--format` — Output format

### `start-cli wifi available get <SSID>`

Get details of a specific available network.

- `--format` — Output format

### `start-cli wifi country`

Display the current WiFi country code.

- `--format` — Output format

### `start-cli wifi country set <COUNTRY>`

Set the WiFi country code (ISO 3166-1 alpha-2).

### `start-cli wifi set-enabled`

Enable or disable WiFi.

- `--enabled` — Enable WiFi

## Notifications

View and manage system notifications.

### `start-cli notification list [BEFORE] [LIMIT]`

List notifications.

- `--format` — Output format

### `start-cli notification create <LEVEL> <TITLE> <MESSAGE>`

Create a notification.

- `-p, --package <ID>` — Associate with a package

### `start-cli notification mark-seen [IDS...]`

Mark notifications as read.

### `start-cli notification mark-seen-before <BEFORE>`

Mark all notifications before an ID as read.

### `start-cli notification mark-unseen [IDS...]`

Mark notifications as unread.

### `start-cli notification remove [IDS...]`

Delete notifications.

### `start-cli notification remove-before <BEFORE>`

Delete all notifications before an ID.

## Kiosk Mode

Control the local display.

### `start-cli kiosk enable`

Enable kiosk mode on the connected display.

### `start-cli kiosk disable`

Disable kiosk mode.

## Disks

Repair and format storage devices.

### `start-cli disk repair`

Repair filesystem issues on the data partition.

### `start-cli disk format <DISK>`

Erase a whole drive and leave it with a single Btrfs partition ready for backups, then print the new partition. The drive holding StartOS or its data, the live boot medium, anything mounted, and drives smaller than 1 GiB are refused.

- `--label <LABEL>` — Volume label, at most 255 bytes (default `StartOS Backups`)

## Diagnostics

Troubleshoot issues when the system is in diagnostic mode.

### `start-cli diagnostic logs`

Display diagnostic logs. Same log options as `server logs`.

### `start-cli diagnostic kernel-logs`

Display diagnostic kernel logs. Same log options as `server logs`.

### `start-cli diagnostic error`

Display the current diagnostic error.

- `--format` — Output format

### `start-cli diagnostic restart`

Restart the server from diagnostic mode.

### `start-cli diagnostic rebuild`

Rebuild all containers from diagnostic mode.

Off the server, prompts for the server password once one is set.

### `start-cli diagnostic disk forget <GUID>`

Forget a disk so the system no longer expects it.

### `start-cli diagnostic disk repair`

Repair a disk from diagnostic mode.

## Database

Low-level access to the system database.

### `start-cli db dump [-p] [PATH]`

Dump the server's public database.

- `-p, --include-private` — Include the private database, which holds secrets such as keys and password hashes
- `--format` — Output format
- `PATH` — Read a database file directly instead of the running server. The whole file is dumped, private data included.

> [!WARNING]
> Never share a dump made with `-p` or `PATH`. Both contain secrets.

### `start-cli db apply <EXPR> [PATH]`

Apply a patch expression to the database.

### `start-cli db put [PATH] [VALUE]`

Set a value in the database.

### `start-cli db put-ui [PATH] [VALUE]`

Set a value in the UI database.

## S9PK Packaging

Build, inspect, edit, and publish service packages.

### `start-cli s9pk init-workspace [PATH]`

Initialize a StartOS packaging workspace in PATH (default: the current directory). Clones the monorepo's `live-docs` branch — what every product has published — writes the agent-context files (`AGENTS.md`, `AGENTS.local.md`, `CLAUDE.md`), and creates a `.startos/` directory holding the workspace signing key and host/registry config. Nesting is allowed; it refuses to run inside a package repo. See [Set Up Your Packaging Workspace](/packaging/environment-setup.html#set-up-your-packaging-workspace).

### `start-cli s9pk init-package <NAME>`

Scaffold a new package from the current workspace's template, using NAME (e.g. `"Hello World"`) as the human-readable package name, then run `npm install`. Must be run inside a workspace.

### `start-cli s9pk pack [PATH]`

Build an s9pk package from source files.

- `-o, --output <PATH>` — Output file path
- `--javascript <PATH>` — JavaScript bundle path
- `--icon <PATH>` — Service icon path
- `--license <PATH>` — License file path
- `--assets <PATH>` — Assets directory path
- `--no-assets` — Build without assets
- `--arch <ARCH>` — Filter by CPU architecture

### `start-cli s9pk sign <S9PK>`

Add a supplemental signature to a v2 package using the configured identity key (including a GPG-agent identity). The base archive and its embedded signature remain unchanged. Existing valid supplemental metadata and unknown fields are preserved; malformed or unsupported trailer versions are refused. Content-changing edits discard supplemental metadata with a warning, requiring the resulting package to be signed again.

### `start-cli s9pk publish <S9PK>`

Publish an s9pk to the configured S3 bucket and index it on the registry.

### `start-cli s9pk convert <S9PK>`

Convert an s9pk from v1 to v2 format.

### `start-cli s9pk select [S9PKS...]`

Select the best compatible s9pk for the target device from a list.

### `start-cli s9pk list-ingredients [PATH]`

List all file paths that would be included in a pack. Same options as `s9pk pack`.

### `start-cli s9pk inspect manifest`

Display the package manifest.

- `--format` — Output format

### `start-cli s9pk inspect file-tree`

Display the file tree inside the s9pk.

- `--format` — Output format

### `start-cli s9pk inspect cat <FILE_PATH>`

Extract and display a file from the s9pk.

### `start-cli s9pk inspect commitment`

Display the root sighash and max size.

- `--format` — Output format

### `start-cli s9pk edit manifest <EXPRESSION>`

Apply a patch expression to the manifest.

- `--format` — Output format

### `start-cli s9pk edit add-image <ID>`

Add a container image to the s9pk.

- `--docker-build` — Build from Dockerfile
- `--dockerfile <PATH>` — Dockerfile path
- `--workdir <PATH>` — Build context directory
- `--docker-tag <TAG>` — Docker image tag
- `--arch <ARCH>` — CPU architecture filter
- `--emulate-missing-as <ARCH>` — Emulate missing arch
- `--nvidia-container` — Enable NVIDIA support

## Registry

Manage a StartOS package registry — the server that hosts, indexes, and distributes s9pk packages and OS updates. These commands can be run remotely via `start-cli registry`, or locally on the registry server using the standalone `start-registry` binary (same subcommands, different entry point).

### `start-cli registry index`

List registry metadata and all packages.

- `--format` — Output format

### `start-cli registry info`

Display the registry name, icon, and description.

- `--format` — Output format

### `start-cli registry info set-name <NAME>`

Set the registry's display name.

### `start-cli registry info set-icon [ICON] [--clear]`

Set the registry's icon from a file path, an http(s) URL, or a data URL. Supply either `ICON` or `--clear`, but not both.

- `--clear` — Remove the registry's icon

Over RPC, pass `null` in the setter's `icon` field to clear it; a value sets it.

### `start-cli registry info set-description [DESCRIPTION] [--clear]`

Set the registry's description (markdown), shown above its services in the marketplace. Supply either `DESCRIPTION` or `--clear`, but not both.

- `--clear` — Remove the registry's description

Over RPC, pass `null` in the setter's `description` field to clear it; a value sets it.

### `start-cli registry info set-default-locale [DEFAULT_LOCALE] [--clear]`

Set the locale, such as `en_US`, that the registry's own description, category names and OS release notes fall back to when a reader's language is missing. Supply either `DEFAULT_LOCALE` or `--clear`, but not both.

- `--clear` — Remove the registry's default locale

Over RPC, pass `null` in the setter's `defaultLocale` field to clear it; a value sets it.

### `start-cli registry info set-trust-signers [SIGNER...]`

Select which existing signers the registry offers to StartOS servers for package trust. Run it without signer IDs to clear the selection. See [Trusted Keys](trusted-keys.md#keys-from-registries) for how StartOS treats offered keys.

### Registry Admin Management

Manage registry administrators and their signing keys.

### `start-cli registry admin add <SIGNER> [DATABASE]`

Add a signer as an administrator.

### `start-cli registry admin remove <SIGNER>`

Remove an administrator.

### `start-cli registry admin list`

List all administrators.

- `--format` — Output format

### `start-cli registry admin signer add [DATABASE]`

Register a new signer identity.

- `-n, --name <NAME>` — Signer display name (required)
- `-c, --contact <INFO>` — Contact information
- `--key <KEY>` — Public key

### `start-cli registry admin signer edit <ID>`

Edit a signer's metadata.

- `-n, --set-name <NAME>` — Update name
- `-c, --add-contact <INFO>` — Add contact
- `-k, --add-key <KEY>` — Add public key
- `-C, --remove-contact <INFO>` — Remove contact
- `-K, --remove-key <KEY>` — Remove public key
- `--remove-gpg-export <PRIMARY_FINGERPRINT>` — Remove whole GPG exports containing this primary-key fingerprint, preserving signing keys (repeatable, case-insensitive)

### `start-cli registry admin signer list`

List all registered signers.

- `--format` — Output format

### Registry Package Management

Add, remove, index, and distribute service packages.

### `start-cli registry package index`

List all packages and categories.

- `--format` — Output format

### `start-cli registry package add <FILE>`

Add a package to the registry from a local s9pk file.

- `--url <URL>` — URL of the package
- `--no-verify` — Skip signature verification

### `start-cli registry package remove <ID> <VERSION>`

Remove a package version from the registry.

- `--sighash <HASH>` — Hash for signature verification

### `start-cli registry package get [ID] [OTHER_VERSIONS]`

List installation candidates for a package.

- `-v, --target-version <RANGE>` — Version range constraint
- `--source-version <VERSION>` — Source version for upgrade path
- `--format` — Output format
- `OTHER_VERSIONS` — Detail level: `none`, `short`, or `full`

### `start-cli registry package download <ID>`

Download an s9pk package file.

- `-v, --target-version <RANGE>` — Version constraint
- `-d, --dest <PATH>` — Destination path

### `start-cli registry package add-mirror <FILE> <URL>`

Add a download mirror for a package.

- `--no-verify` — Skip signature verification

### `start-cli registry package remove-mirror <ID> <VERSION>`

Remove a package mirror.

- `--url <URL>` — Mirror URL to remove (required)

### `start-cli registry package sign [FILE]`

Add your signature to a package in the registry index.

- `--no-verify` — Sign the commitments the registry lists instead of a local s9pk
- `--id <ID>` — Package identifier (with `--no-verify`)
- `--version <VERSION>` — Package version (with `--no-verify`)

### Registry Package Categories

Organize packages into browseable categories.

### `start-cli registry package category add <ID> <NAME>`

Create a new category.

### `start-cli registry package category remove <ID>`

Delete a category.

### `start-cli registry package category list`

List all categories.

- `--format` — Output format

### `start-cli registry package category add-package <ID> <PACKAGE>`

Add a package to a category.

### `start-cli registry package category remove-package <ID> <PACKAGE>`

Remove a package from a category.

### Registry Package Signers

Manage cryptographic signers authorized for packages.

### `start-cli registry package signer add <ID> <SIGNER>`

Authorize a signer for a package.

- `--versions <RANGE>` — Version range to authorize
- `--merge` — Merge with existing range instead of replacing

### `start-cli registry package signer remove <ID> <SIGNER>`

Revoke a signer for a package.

### `start-cli registry package signer list <ID>`

List authorized signers for a package.

- `--format` — Output format

### Registry OS Versions

Manage StartOS version records in the registry.

### `start-cli registry os index`

List all OS versions.

- `--format` — Output format

### `start-cli registry os version add <VERSION> <RELEASE_NOTES> <SOURCE_VERSION>`

Register a new OS version.

### `start-cli registry os version get`

Get OS version information with filters.

- `--src <VERSION>` — Source version to upgrade from
- `--target-version <VERSION>` — Target version constraint
- `--id <SERVER_ID>` — Server identifier
- `--platform <PLATFORM>` — Target platform
- `--format` — Output format

### `start-cli registry os version remove <VERSION>`

Remove an OS version.

### `start-cli registry os version signer add <VERSION> <SIGNER>`

Add a signer for an OS version.

### `start-cli registry os version signer remove <VERSION> <SIGNER>`

Remove a signer from an OS version.

### `start-cli registry os version signer list <VERSION>`

List signers for an OS version.

- `--format` — Output format

### Registry OS Assets

Upload and manage OS installation images (IMG, ISO, squashfs).

### `start-cli registry os asset add <FILE> <URL>`

Upload an OS asset to the registry.

- `-p, --platform <PLATFORM>` — Target platform (required)
- `-v, --version <VERSION>` — OS version (required)

### `start-cli registry os asset sign <FILE>`

Sign an OS asset and register the signature.

- `-p, --platform <PLATFORM>` — Target platform (required)
- `-v, --version <VERSION>` — OS version (required)

### `start-cli registry os asset remove img <VERSION> <PLATFORM>`

Drop one platform's IMG file from a version's index entry. The asset bytes stay
where they are; this removes the registry's record of them, which is what frees
the platform slot for a re-index.

### `start-cli registry os asset remove iso <VERSION> <PLATFORM>`

Drop one platform's ISO file from a version's index entry. Same arguments as
`remove img`.

### `start-cli registry os asset remove squashfs <VERSION> <PLATFORM>`

Drop one platform's squashfs file from a version's index entry. Same arguments
as `remove img`.

### `start-cli registry os asset get img <VERSION> <PLATFORM>`

Download an IMG file.

- `-d, --download <DIR>` — Download directory
- `-r, --reverify` — Verify hash after download

### `start-cli registry os asset get iso <VERSION> <PLATFORM>`

Download an ISO file. Same options as `get img`.

### `start-cli registry os asset get squashfs <VERSION> <PLATFORM>`

Download a squashfs file. Same options as `get img`.

### Registry Database

Low-level access to the registry database.

### `start-cli registry db dump [-p <POINTER>] [PATH]`

Dump database contents, optionally filtered by JSON pointer.

- `-p, --pointer <PTR>` — JSON pointer
- `--format` — Output format

### `start-cli registry db apply <EXPR> [PATH]`

Apply a patch expression to the database.

## Initial Setup

Commands for the first-boot setup process.

### `start-cli setup disk`

Configure the data disk during initial setup.

### `start-cli setup cifs`

Configure a CIFS/SMB network share during initial setup.

### `start-cli setup logs`

Display setup logs. Same log options as `server logs`.

### `start-cli init subscribe`

Stream initialization progress events.

### `start-cli init logs`

Display initialization logs. Same log options as `server logs`.

### `start-cli init kernel-logs`

Display initialization kernel logs. Same log options as `server logs`.

### `start-cli init-key`

Create a new developer signing key.

## Utilities

### `start-cli echo <MESSAGE>`

Echo a message back from the server. Useful for testing connectivity.

### `start-cli flash-os <SQUASHFS> <DISK>`

Flash a StartOS image to a drive.

- `--efi <true|false>` — Use EFI boot mode

### `start-cli git-info`

Display the git hash of this build.

### `start-cli pubkey`

Display the developer public key.

### `start-cli state`

Display the current API specification.

### `start-cli util b3sum <FILE>`

Calculate the BLAKE3 hash of a file.

- `--no-mmap` — Disable memory-mapped I/O
