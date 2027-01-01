# StartWRT API Contract

Complete RPC API contract for the StartWRT backend. RPC uses **JSON-RPC 2.0** over signed ephemeral-DH WebSocket sessions at `/rpc/v2`; HTTP POST `/rpc/v1` remains for compatibility clients. Browser bootstrap and native missing-key/local-token calls use encrypted admission without enrollment. Request and response types are defined in Rust.

**Goal:** The frontend should never touch UCI files, run shell commands, or read raw files. Every operation goes through a purpose-built RPC method. The backend handles all UCI manipulation, service restarts, and system queries internally.

RPC replies carry generated `FirmwareMetadata` as `meta.gitHash`, including authorization errors; encrypted replies authenticate that value. Every `/rpc/v1` response also retains an `x-startwrt-git-hash` header with the firmware's build stamp (full git hash, `-modified` suffix on dirty builds — same value as `system.info`'s `gitHash`, exposed through CORS). The UI compares authenticated RPC metadata against its baked-in `config.json` gitHash on every response, so an open tab detects a firmware update from its next request (including the periodic background form polls) even when the daemon restart was too quick to drop a connection.

---

## Shared Types

```rust
/// Identifies a security profile. Used across WiFi, VPN, Ethernet, and Profiles.
#[derive(Serialize, Deserialize)]
struct ProfileId {
    fullname: String,
    interface: String,
    vlan_tag: u16,
}

/// Partial profile identifier for lookups where not all fields are known.
#[derive(Serialize, Deserialize)]
struct ProfileIdOpt {
    fullname: Option<String>,
    interface: Option<String>,
    vlan_tag: Option<u16>,
}

/// A single DNS server entry with protocol info.
#[derive(Serialize, Deserialize)]
struct DnsServer {
    /// IPv4 address of the DNS server
    address: String,
    /// false = plain UDP (port 53), true = DNS-over-HTTPS via SmartDNS
    ssl: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Protocol {
    Tcp,
    Udp,
    #[serde(rename = "tcp+udp")]
    TcpUdp,
}
```

---

## 1. Auth

A request is authorized through a verified encrypted peer or a compatibility credential:

- **Encrypted session** — `/rpc/v2` requires the shared two-message captured-CBOR signed ephemeral-DH exchange. Generic request-commitment proofs authenticate independent client/server signing schemes; X25519, HKDF-SHA256 and AES-256-GCM use maintained standard implementations. Client signing finishes before connection/response deadlines without exporting its private key. The selected name follows the existing hostname/ingress policy. Following messages carry no per-request proof; enrollment/expiry/revocation and login hooks remain live per call. Rejected admission never falls back to plaintext. WebSocket GUIDs follow the [shared route-owned admission contract](../../shared-libs/crates/start-core/signed-session.md#admission): the redemption route chooses encryption, independently of the issuing request. Application close results are encrypted; physical EOF is not an authenticated update result.

- **HTTP signature** — `X-Start-Auth-Sig` from a key enrolled through `auth.login`. Compatibility clients use `@start9labs/start-core`'s `auth.signRequest` over captured raw body bytes. It binds the body, timestamp, nonce and addressed server identity (`router.lan`, `router.local`, any non-loopback address on the router's interfaces, or the enabled DDNS hostname; a loopback address only from a loopback peer). Timestamps must fall within 30 seconds of the router's clock once ntpd reports valid time; a replayed nonce is rejected.
- **Local auth token** — `Authorization: Bearer <token>`, where the token is the contents of `/run/startwrt/rpc.authcookie` (regenerated at daemon start, mode `0640`, `root:root`). `startwrt-cli` sends it only to loopback hosts.

Keyed CLI calls use the shared encrypted transport with `~/.startwrt/id.key.pem`; fresh hello signing precedes transport deadlines. Local-token calls and calls without an initialized key use a client-lifetime unpersisted proof identity on the same encrypted transport; local tokens remain loopback-only and grant their existing authority. A malformed key or rejected encrypted admission does not fall back to plaintext. The CLI's `system update` consumes its progress through `rpcstream`; `system logs-follow` retains its ordinary GUID response.

Endpoints registered with `authenticated: false` metadata answer without either. Enrolled keys persist in `/etc/startwrt/auth.db`, which sysupgrade keeps, and stay valid until revoked by `auth.logout`, `auth.key.remove`, or a password change, or until 24 hours after their `loggedIn` time, however recently they were used. The microSD wizard's Keep settings reflash does not carry them over. An expired key is rejected as unauthorized (code 34) on its next request. Before ntpd reports valid time the check judges age alone; afterwards a `loggedIn` more than 5 minutes in the future also counts as expired. The sweep that unenrolls expired keys runs hourly and waits for ntpd to report valid time.

### `auth.login`

The call must prove the key it enrolls through encrypted admission or a compatibility request signature. A valid local auth token rejects the call as unnecessary. Before first-time setup sets a password, every login fails with Uninitialized (code 40).

```rust
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoginParams {
    password: String,
    /// DER64 or PEM-encoded Ed25519 public key to enroll
    pubkey: AnyVerifyingKey,
    /// Enroll in memory only. Unsupported (InvalidRequest).
    #[serde(default)]
    ephemeral: bool,
}
// Response: null
// Rate-limited: 3 attempts per 20 seconds per signed server identity.
```

### `auth.logout`

Revokes the key that signed the request and closes the streams it opened. An
unsigned local-token request is rejected as unnecessary.

```rust
// Request: {} (empty object)
// Response: null
```

### `auth.key.add`

Enrolls a key without a password or the login rate limit. The login page shows
`startwrt-cli auth key add` with the browser's key and user agent when login is
rate limited.

```rust
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddKeyParams {
    /// DER64 or PEM-encoded key to enroll
    key: AnyVerifyingKey,
    /// Shown in `auth.key.list`
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    user_agent: Option<String>,
}
// Response: null
```

### `auth.key.list`

```rust
// Request: {}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct KeyList {
    /// The key that signed this request
    current: Option<String>,
    /// Enrolled keys by DER64 SPKI: { name, loggedIn, lastActive, userAgent }.
    /// `lastActive` is persisted at most hourly.
    keys: BTreeMap<String, Session>,
}
```

### `auth.key.remove`

```rust
#[derive(Deserialize)]
struct RemoveKeyParams {
    /// DER64 or PEM-encoded keys to revoke
    keys: Vec<AnyVerifyingKey>,
}
// Response: null
```

### `auth.set-password`

Once the new hash is written, revokes every enrolled key except the one that
signed the request, and closes the streams they opened. A local-token request
revokes every key. A failed write revokes none. Fails with Uninitialized
(code 40) before first-time setup.

```rust
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResetPasswordParams {
    old_password: String,  // wire: `oldPassword`
    new_password: String,  // wire: `newPassword`
}
// Response: null
```

### `auth.verify-password`

Verifies the admin password without enrolling a key (used internally by the
CLI before prompting for a new one).

```rust
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VerifyPasswordParams {
    password: String,
}
// Response: null (IncorrectPassword, code 7, on a wrong password;
// Uninitialized, code 40, before first-time setup)
```

### `auth.check-initialized`

No auth required — the UI calls this before login to decide whether to show
first-time setup.

```rust
// Request: {}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CheckInitializedRes {
    initialized: bool,
}
// Backend: true when root has a password hash in /etc/shadow
```

### `auth.set-initial-password`

First-time setup: no auth required. Rejected once a password is already set.
Enrolls nothing. Bootstrap possession works on ordinary HTTP through the shared encrypted transport; device-key login remains over HTTPS.

```rust
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetInitialPasswordParams {
    /// Minimum 12 characters, as for auth.set-password.
    password: PasswordType, // string within admitted RPC, or legacy EncryptedWire
    /// IANA timezone name, e.g. "America/New_York". An unknown name, or any name
    /// on a router not yet adopted (§ 19), is skipped.
    timezone: Option<String>,
}
// Response: null
// Backend: decrypts the password, writes the root hash to /etc/shadow, revokes
// every enrolled key, applies the timezone (except in guest mode, § 19), disables
// the captive portal across all dnsmasq instances. Subnet-triggered reconciliation
// cannot undo this cleanup.
```

---

## 2. System

### `system.info`

No auth required.

```rust
// Request: {}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SystemInfoResponse {
    version: String,
    git_hash: String,  // firmware build stamp (full git hash, "-modified" suffix on dirty builds);
                       // the UI compares this against its baked-in config.json gitHash to detect
                       // a stale cached bundle and prompt/perform a reload
    language: String,
    date: String,  // ISO 8601
    theme: String,  // "dark" | "light" | "system"
    remote_access: String,  // wire: `remoteAccess`; "never" (default) | "behind-nat" | "always"
    timezone: String,  // IANA timezone name (e.g. "America/New_York")
    image_install: bool,  // wire: `imageInstall`; true only on a StartWRT firmware image
}
```

### `system.newer-versions`

No auth required. Queries the Start9 registry for OS versions newer than the running firmware.
A package install (§ 19) gets an empty list.
Registry URL defaults to `https://startwrt-registry.start9.com` (no trailing slash) and can be
overridden via UCI: `startwrt.system.registry`.

```rust
// Request: {}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct VersionInfo {
    version: String,
    release_notes: String,  // Markdown; wire: `releaseNotes`
}
// Response: Vec<VersionInfo>
```

### `system.update`

Initiate an OTA firmware update. Downloads the asset from the registry,
verifies BLAKE3 hash + Ed25519 signatures, then runs `sysupgrade`.
A typed response stream (the web UI) receives `FullProgress` items and a null final
result, or the update's error; `progress` is then null. Other callers receive a GUID
for WebSocket progress streaming. Canceling observation does not cancel an accepted
update, and revoking the requesting key ends observation. Refused on a package
install (§ 19).

A local update and a firmware upload over the management tunnel (§20) share one
lock. A second `system.update` returns `InvalidRequest`; a tunnel upload returns
HTTP 409. The lock covers preflight, writing and verifying `/tmp/startwrt-update.bin`,
and handing it to `sysupgrade`. A request that starts no update or an update that
fails releases it. A `sysupgrade` that exits 0, or loses ubusd (exit 246) while
the daemon is being stopped for the flash, has handed off. The lock stays held until
the daemon exits.

A mirror that cannot be reached within 30 seconds, or does not answer within 60, is
skipped for the asset's next URL. A download that stops sending for 60 seconds fails.

```rust
// Request:
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateSystemParams {
    /// Registry URL. Defaults to UCI `startwrt.system.registry`, then
    /// `https://startwrt-registry.start9.com`.
    registry: Option<String>,
    target_version: Option<String>, // wire: `targetVersion` (default: latest)
    /// On a main router: once it has booted the target and stayed up 3 minutes,
    /// update its access points to it one at a time (`access-point.update`).
    update_access_points: bool, // wire: `updateAccessPoints` (default: false)
}

// Response:
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateSystemRes {
    target: Option<String>,   // Version being installed
    progress: Option<String>, // GUID for /rpc/v2/{guid}; null on a response stream
}
```

#### Progress

Stream items, and the legacy `/rpc/v2/{guid}` WebSocket's JSON frames, are `FullProgress`:

```typescript
type FullProgress = {
  overall: Progress
  phases: NamedProgress[]
}
type NamedProgress = { name: string; progress: Progress }
type Progress = null | boolean | { done: number; total: number | null; units: string | null }
// null = NotStarted, true = Complete(success), false = Complete(failure)
// Phases: "Downloading firmware", "Verifying integrity", "Applying update"
```

### `system.restart`

```rust
// Request: {}
// Response: null
// Backend: runs `reboot` internally
```

### `system.factory-reset`

```rust
// Request: {}
// Response: null
// Backend: runs `firstboot -y` (wipes the overlay), then reboots after a short
// delay so the response can reach the client
// Errors: InvalidRequest on a package install (§ 19)
```

### `system.set-preferences`

```rust
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetPreferencesReq {
    language: Option<String>,  // "en_US" | "es_ES" | "de_DE" | "fr_FR" | "pl_PL"
    theme: Option<String>,  // "dark" | "light" | "system"
    remote_access: Option<String>,  // wire: `remoteAccess`; "never" (default) | "behind-nat" | "always"
}
// Response: null
// A value outside its set is rejected with InvalidValue.
```

### `system.apply-remote-access`

Internal endpoint, **not called from the frontend**. `startwrt-cli` runs it in
its own process (it is not registered with `with_call_remote`), so the hook
never reaches the daemon. Fired by the
`/etc/hotplug.d/iface/99-startwrt-remote-access` hook (in `backend/hotplug/`)
on `ifup`, `ifupdate`, and `ifdown` of `wan` or `wan6`.

```rust
// Request: {}
// Response: null
// Backend: re-applies the remote-access preference to the firewall against the
// current WAN IPs, reloads the firewall, and kills WAN-side dropbear (SSH)
// sessions from sources the mode no longer admits, so they don't survive a rule
// change via conntrack ESTABLISHED state
```

### `system.set-timezone`

Auth required. First-time setup passes its timezone to
`auth.set-initial-password` instead.

```rust
#[derive(Deserialize)]
struct SetTimezoneParams {
    timezone: String,   // IANA timezone name (e.g. "America/New_York")
}
// Response: null
// Backend: resolves the POSIX TZ string from the device's authoritative LuCI
//          zoneinfo table (`ubus call luci getTimezones`); errors if the name is
//          unknown. Sets UCI system.@system[0].zonename (IANA, verbatim) and
//          system.@system[0].timezone (POSIX), reloads system service (writes
//          /etc/TZ), restarts crond and applies the current Wi-Fi blackout.
//          An unchanged zone skips writes and reloads after those effects are
//          confirmed. An incomplete save retries them on the next save,
//          including when the enabled radios could not be observed outside a
//          blackout window. "UTC" is accepted as a special case.
```

### `system.get-timezones`

No auth required — backs the settings timezone dropdown.

```rust
// Request: {}
// Response: Vec<String>   // IANA names the device can resolve, "UTC" first then
//                         // the sorted LuCI zoneinfo table keys. No data is
//                         // maintained in our tree; sourced from ubus luci.getTimezones.
```

### `system.logs`

Non-streaming endpoint for CLI usage. Returns all current log entries.

```rust
// Request: {}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LogEntry {
    timestamp: String,
    message: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LogsResponse {
    entries: Vec<LogEntry>,
}
// Response: LogsResponse
// Backend: runs `logread`, parses syslog lines
```

### `system.logs-follow`

Live-streaming endpoint for the web UI. Not exposed to the CLI.

```rust
// Request: {}

#[derive(Serialize)]
struct FollowLogsRes {
    guid: Option<Guid>, // null on a response stream
}
// Response: FollowLogsRes
```

A typed response stream (the web UI) receives each `LogEntry` as a stream item and
ends when `logread` exits or the requesting key is revoked. Without one:

1. Client opens a WebSocket to `/rpc/v2/{guid}` within 30 seconds; the GUID is single-use
2. Server spawns `logread -f` (dumps historical entries then follows new ones)
3. Each line is parsed into `LogEntry` and sent as a JSON text frame
4. Connection closes when either side disconnects, or when the key that requested it is revoked; child process is killed on drop
5. Each message is a single `LogEntry` JSON object (not wrapped in `LogsResponse`)
6. Unparseable lines are silently dropped (same as the RPC endpoint)

---

## 3. WAN

### `wan.ipv4-get`

Returns WAN IPv4 configuration, the actual assigned IP, and whether the WAN port has link.

```rust
// Request: {}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum WanIpv4Mode {
    Dhcp,
    Static,
    Pppoe,
}

#[derive(Serialize)]
struct WanIpv4Response {
    mode: WanIpv4Mode,
    /// Actual assigned IP (from ubus/runtime), regardless of mode
    assigned_ip: Option<String>,
    /// Whether the WAN port has link (from ubus `network.device` status). A failed read reports link.
    carrier: bool,
    /// Static/PPPoE config fields (populated when relevant)
    address: Option<String>,
    netmask: Option<String>,
    gateway: Option<String>,
    /// PPPoE-specific
    username: Option<String>,
    password: Option<String>,
    device: Option<String>,
}
```

### `wan.ipv4-set`

```rust
#[derive(Deserialize)]
struct WanIpv4SetRequest {
    mode: WanIpv4Mode,
    /// Required when mode = Static
    address: Option<String>,
    netmask: Option<String>,
    gateway: Option<String>,
    /// Required when mode = Pppoe
    username: Option<String>,
    password: Option<String>,
    device: Option<String>,
}
// Response: null
// Backend: updates UCI network.wan, restarts network; preserves the route metric.
//   The default metric ranks equal-prefix WAN routes behind profile routes.
```

### `wan.ipv6-get`

```rust
// Request: {}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum WanIpv6Mode {
    Disabled,
    Slaac,
    Dhcpv6,
    Static,
    #[serde(rename = "6rd")]
    SixRd,
}

#[derive(Serialize)]
struct WanIpv6Response {
    /// A wan6 proto startwrt doesn't manage (e.g. a hand-configured `6in4`)
    /// is reported as Disabled, not an error; the config is left untouched.
    /// A disabled wan6 still reports the settings it keeps.
    mode: WanIpv6Mode,
    /// Static mode
    address: Option<String>,
    prefix: Option<String>,    // e.g. "/64"
    gateway: Option<String>,
    /// Static mode: LAN prefix pool for sub-delegation, e.g. "2001:db8::/48"
    lan_prefix: Option<String>,
    /// 6RD mode (RFC 5969 parameters from the ISP)
    ip6prefix: Option<String>,
    ip6prefixlen: Option<String>,
    ip4prefixlen: Option<String>,
    border_relay: Option<String>,
    /// Runtime: assigned WAN IPv6 address. GUA-preferred — when the WAN has a
    /// global address it is reported here (the only scope reachable for inbound
    /// forwarding); falls back to the first address on a ULA-only WAN.
    assigned_ipv6: Option<String>,
}
```

### `wan.ipv6-set`

```rust
#[derive(Deserialize)]
struct WanIpv6SetRequest {
    mode: WanIpv6Mode,
    address: Option<String>,
    /// SLAAC/DHCPv6: requested delegation length, e.g. "/60"; unset or empty requests auto
    prefix: Option<String>,
    gateway: Option<String>,
    /// Static mode: LAN prefix pool, e.g. "2001:db8::/48"
    lan_prefix: Option<String>,
    /// 6RD mode
    ip6prefix: Option<String>,
    ip6prefixlen: Option<String>,
    ip4prefixlen: Option<String>,
    border_relay: Option<String>,
}
// Response: null
// Backend: updates UCI network.wan6, restarts network, then restarts odhcpd.
// Disabled sets `auto 0` on wan6, keeping its other options; any other mode clears it.
```

### `wan.mac-get`

```rust
// Request: {}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum MacStrategy {
    Router,
    Custom,
}

#[derive(Serialize)]
struct WanMacResponse {
    strategy: MacStrategy,
    /// Current effective MAC address
    mac: String,
    /// The WAN device's current MAC from `ip link` (the custom MAC while one is applied)
    default_mac: String,
}
```

### `wan.mac-set`

```rust
#[derive(Deserialize)]
struct WanMacSetRequest {
    strategy: MacStrategy,
    /// Required when strategy = Custom
    mac: Option<String>,
}
// Response: null
// Backend: sets (custom) or clears (router) `macaddr` on the `config device`
// section named by `network.wan`'s device, creating it if needed; restarts network
```

### `wan.dns-get`

```rust
// Request: {}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum DnsMode {
    Isp,
    Custom,
}

#[derive(Serialize)]
struct WanDnsResponse {
    mode: DnsMode,
    /// Populated when mode = Custom
    servers: Vec<DnsServer>,
}
```

### `wan.dns-set`

```rust
#[derive(Deserialize)]
struct WanDnsSetRequest {
    mode: DnsMode,
    /// Required when mode = Custom. Each entry specifies address and protocol.
    servers: Option<Vec<DnsServer>>,
}
// Response: null
// Backend: stores custom servers in the `startwrt` config (`system_dns`
// section), sets `peerdns` on wan/wan6 (0 for Custom, 1 for Isp), rewrites
// per-profile DNS forwarding (dnsmasq + firewall DNAT), regenerates the
// SmartDNS config, then runs the full reload_system() (network + smartdns +
// firewall + dnsmasq)
```

### `wan.ddns-get`

```rust
// Request: {}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum DdnsProvider {
    Dyndns,
    Noip,
    Cloudflare,
    Duckdns,
    Freedns,
}

#[derive(Serialize)]
struct WanDdnsResponse {
    enabled: bool,
    provider: DdnsProvider,
    /// The hostname registered with the provider
    hostname: Option<String>,
    /// Provider-specific fields
    username: Option<String>,
    password: Option<String>,
    token: Option<String>,
    /// Cloudflare only: the zone's root domain (null for configs saved
    /// before the zone was stored)
    zone: Option<String>,
}
```

A UCI section with an unknown `service_name` (e.g. `start9`, whose service
never launched) reads back as the disabled default (`enabled: false`,
`provider: dyndns`, all fields null). The legacy `freedns.afraid.org` reads back
as `freedns`.

### `wan.ddns-set`

```rust
#[derive(Deserialize)]
struct WanDdnsSetRequest {
    enabled: bool,
    provider: DdnsProvider,
    /// Provider-specific fields (which are required depends on provider)
    hostname: Option<String>,
    username: Option<String>,
    password: Option<String>,
    token: Option<String>,
    zone: Option<String>,
}
// Response: null
// Backend: updates UCI ddns config, restarts/stops ddns service
```

For Cloudflare, `zone` is required and must be the domain registered with
Cloudflare (e.g. `example.com`), and `hostname` must be that zone itself
(apex record) or a name under it; anything else is rejected with
`InvalidRequest`. The backend translates to the shape ddns-scripts'
cloudflare script expects: `username 'Bearer'`, `domain 'host@zone'`
(`'@zone'` for the apex), and `use_api_check '1'` so proxied (orange-cloud)
records compare against the record's real content instead of the proxy IP.
Every provider's section also gets `interface 'wan'`, binding it to hotplug
so updates fire immediately on WAN reconnect.

---

## 4. LAN

### `lan.ipv4-get`

```rust
// Request: {}

#[derive(Serialize)]
struct LanIpv4Response {
    /// Full router IP, e.g. "192.168.0.1"
    address: String,
    /// Always /24 (255.255.255.0), but include for completeness
    netmask: String,
}
```

### `lan.ipv4-set`

```rust
#[derive(Deserialize)]
struct LanIpv4SetRequest {
    address: String,
    /// When true, forcibly delete VPN peers that would break due to the change.
    #[serde(default)]
    force: bool,
}
// Response: null
// Backend: updates UCI network.lan ipaddr (netmask /24) — and every profile's
// addresses on a /16 block change — then clears DHCP leases, cycles only the LAN
// interface (plus every profile interface on a block change) with ifdown/ifup,
// reloads the firewall and dnsmasq, refreshes captive discovery, restarts Wi-Fi,
// and drops carrier on the affected wired LAN ports. Readiness checks use each
// interface's configured device, including VLAN devices.
// Inbound VPN peers the change would break fail the call with
//   ErrorKind::VpnPeersWouldBreak unless force is set.
// Validation: the Subnet rules under profiles, for the LAN and, on a block
//   change, every profile it moves. The LAN address must fall inside an
//   RFC 1918 block at one of the selectable /16 boundaries:
//     10.0.0.0/8     — second octet 0..=255
//     172.16.0.0/12  — second octet 16..=31
//     192.168.0.0/16 — second octet == 168
//   (3rd/4th octets unconstrained.) A re-set of the current address always passes.
```

### `lan.ipv6-get`

```rust
// Request: {}

#[derive(Serialize)]
struct LanIpv6Response {
    slaac: bool,
    dhcpv6: bool,
    /// LAN prefix length in effect: the configured length, lengthened to the
    /// delegated prefix when shorter.
    prefix: u8,
    /// Current IPv6 address (if assigned)
    ip6addr: Option<String>,
    /// Length of the global prefix the ISP delegated, read from netifd's
    /// wan6 status; null without one.
    delegated_prefix: Option<u8>,
}
```

### `lan.ipv6-set`

```rust
#[derive(Deserialize)]
struct LanIpv6SetRequest {
    slaac: bool,
    dhcpv6: bool,
    /// Absent keeps the configured prefix length (64 when none is set).
    #[serde(default)]
    prefix: Option<u8>,
}
// Response: null
// With SLAAC enabled, `prefix` outside 48..=64, or shorter than the live
// delegated prefix, is rejected (`InvalidRequest`), matching the UI validator.
// Backend: updates UCI dhcp + network for the LAN and every profile, reloads
// odhcpd to withdraw the old prefix, and restarts network.
// Disabling SLAAC while any *enabled* IPv6 published-port rule exists is
// rejected (`PublishedPortsUseIpv6`): it would strand every pp_*_v6 pinhole on
// an address no device will hold. The UI locks the toggle for the same reason;
// this backend check is the authoritative one.
```

---

## 5. Ethernet

### `ethernet.get`

```rust
// Request: {}

#[derive(Serialize, Deserialize)]
struct Port<Id = ProfileId> {
    /// Security profile assigned to this port, if any. Always `None` on a trunk.
    profile: Option<Id>,
    /// Trunk: the port carries every profile as a tagged VLAN, for a managed
    /// switch that assigns its own ports to profiles, a StartWRT access point
    /// (§20), or both. Its only untagged traffic is the access-point backhaul.
    /// Defaults to `false` when omitted in a request.
    trunk: bool,
}

#[derive(Serialize)]
struct Ethernet {
    /// Whether WAN has a DHCPv6 interface
    wan_ipv6: bool,
    /// Which port is the WAN uplink, if any
    wan_port: Option<String>,
    /// Map of physical port name → port config
    ports: BTreeMap<String, Port>,
}

#[derive(Serialize)]
struct UsbPortStatus {
    /// A network device is plugged into the port
    present: bool,
    /// A network device in the port has link
    active: bool,
}

#[derive(Serialize)]
struct EthernetInfo {
    #[serde(flatten)]
    ethernet: Ethernet,
    /// The USB ports among `ports`
    usb_ports: BTreeMap<String, UsbPortStatus>,
}
// Response: EthernetInfo
// Backend: a USB port is a `usb_eth<N>` veth on the LAN bridge, recorded in
// `startwrt.usb_eth<N>` (`config usb_port`, `option path`) the first time an
// Ethernet-type USB network device is plugged into that physical USB port. A
// hub's ports are physical ports of their own. The daemon follows
// `ip monitor link` and joins the device to the port's own `br-usb_eth<N>`
// bridge, whose other member is the veth's peer. A new port takes the lowest
// unused number.
```

### `ethernet.set`

```rust
// Request: Ethernet fields are flattened in alongside the preview flag.
#[derive(Deserialize)]
struct EthernetSetRequest {
    #[serde(flatten)]
    ethernet: Ethernet,            // { wan_ipv6, wan_port, ports: BTreeMap<String, Port<ProfileIdOpt>> }
    /// Apply nothing; report the devices leaving a profile they keep settings for.
    #[serde(default)]
    preview: bool,
}

// A device with a reservation or published port for the profile it leaves.
// Shared (snake_case) with wifi.set's result.
#[derive(Serialize)]
struct DeviceLeavingProfile {
    mac: String,
    name: Option<String>,
    /// The profile it leaves.
    profile: String,
}

// Response:
#[derive(Serialize)]
struct EthernetSetResult {
    /// Filled by a preview only.
    leaving_profile: Vec<DeviceLeavingProfile>,
}
// Backend: detects ports changing profile and finds their devices via the
// bridge FDB. A preview runs the save's configuration validation without
// applying the layout and returns the devices that have a reservation or
// published port for a port's old profile. Both apply again when the device
// returns to that profile. A save writes the bridge-VLAN/WAN update, then
// reloads network + firewall. A successful preview does not rule out a write
// error.
// A recorded USB port the request omits keeps its profile; a USB port as
// `wan_port` fails with InvalidValue.
//
// Trunks: a port with `trunk: true` joins every profile's bridge VLAN tagged,
// including Admin's, and a profile created later joins it too. Carrying the
// inherited Admin VLAN tagged does not delegate a port. Unassigned ports keep
// that tagging; an explicit profile assignment makes the port untagged. On a
// bridge without VLAN filtering every port is Admin's, and assigning one to
// Admin writes no bridge VLAN.
// A trunk turns on bridge VLAN filtering even when Admin is the only profile.
// A port becoming a trunk is not a profile change (its devices keep the VLAN
// the switch gives them); a trunk returning to a profile is, and the preview
// places each device behind it in the VLAN the switch tagged it with.
// A trunk also carries the access-point backhaul (§20) untagged: a VLAN of no
// profile, IPv6 link-local only. The router records its tag as the `backhaul`
// interface's device (`<bridge>.<vlan>`), using the highest available tag when
// allocating it. The backhaul goes with the last trunk. Older configs without
// a delegation record infer trunks from profile VLAN membership alone.
// Errors: `InvalidTrunkPort` (1027) for a trunk with a profile, on the WAN
// port, or on a USB port.
```

Note: `ProfileId` and `ProfileIdOpt` are shared types defined at the top of the contract.

### `ethernet.remove-usb-port`

```rust
#[derive(Deserialize)]
struct RemoveUsbPortRequest {
    /// The port's name among `usb_ports`
    port: String,
}
// Response: null
// Backend: fails with InvalidValue while a network device is plugged into the
// port, NotFound for an unrecorded port. Otherwise takes the port off the LAN
// bridge and its VLAN, deletes `startwrt.usb_eth<N>` and the port's veth and
// bridge, then reloads network + firewall.
```

### `ethernet.edit`

CLI editor flow — opens the current Ethernet config in `$EDITOR`, then calls
`ethernet.set`. Not called by
the web UI.

```rust
// Request: {}
// Response: null
```

---

## 6. Devices

### `devices.list`

```rust
// Request: {}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum DeviceStatus {
    Online,
    Offline,
}

#[derive(Serialize)]
struct Device {
    mac: Option<String>,
    /// Fully-resolved display name: UCI static name → live DHCP hostname →
    /// live mDNS name → remembered hostname (name cache) → derived label
    /// (OS from the DHCP fingerprint, e.g. `Windows device (b2c3d4)`, else
    /// vendor from the MAC's OUI, e.g. `Apple device (b2c3d4)`) →
    /// `device-<mac>` placeholder. Always set.
    name: String,
    /// The name assigned in the router (the UCI static name); `None` when
    /// `name` is resolved from elsewhere. What the rename form edits.
    custom_name: Option<String>,
    /// Raw DHCP lease hostname ("*" when unset).
    hostname: Option<String>,
    status: DeviceStatus,
    /// "Ethernet", "Wi-Fi 2.4GHz", "Wi-Fi 5GHz", etc.
    connection: Option<String>,
    /// The reservation DHCP applies, otherwise the live address.
    ipv4: Option<String>,
    ipv6: Option<String>,
    /// `ipv4` is a reservation DHCP applies.
    ipv4_static: bool,
    /// Every IPv4 reservation, at most one per profile. Empty for a VPN peer.
    ipv4_reservations: Vec<Ipv4Reservation>,
    /// The router's address on the device's profile, with its prefix length
    /// (`192.168.2.1/24`). `None` for a VPN peer or an unplaced device.
    profile_network: Option<String>,
    /// Whether this device may auto-create port forwards via PCP/UPnP on the
    /// profile it is on (default off; toggled via `devices.set-auto-forward`).
    /// False on a profile whose WAN Access is None, and always for VPN peers
    /// (no MAC to authorize).
    allow_auto_port_forward: bool,
    /// External ports or ranges (`443`, `5000-5009`) the router refused to
    /// open for this device for lack of that permission in the last half hour.
    /// A PCP request counts only when it arrived on the device's own LAN
    /// segment. Empty while the permission is on, and for VPN peers.
    auto_port_forward_requests: Vec<String>,
    /// Whether this device may publish DNS records into the router's resolver
    /// from the profile it is on (`devices.set-dns-injection`;
    /// `vpn-server.peer-set-dns-injection` for a VPN peer).
    allow_dns_injection: bool,
    /// Whether the router refused this device's DNS records for lack of that
    /// permission in the last half hour.
    dns_injection_requested: bool,
    /// Whether the router forwards this device's IPv6 router advertisements
    /// to the rest of the profile it is on
    /// (`devices.set-router-advertisements`). Always false for VPN peers.
    allow_router_advertisements: bool,
    security_profile: Option<String>,
    /// Live throughput (MB/s, 1 decimal), computed from conntrack byte deltas
    /// between polls (`wg show` byte deltas for a VPN peer). Only set for online
    /// devices with a previous sample.
    speed: Option<SpeedData>,
    /// Total data used in the current nlbwmon period (GB, 1 decimal, rx+tx); for
    /// a VPN peer, its cumulative `wg show` rx+tx since the interface came up
    data_usage: Option<f64>,
}

#[derive(Serialize)]
struct Ipv4Reservation {
    ipv4: String,
    /// The profile whose subnet holds it; `None` when no profile's does.
    profile: Option<String>,
    /// DHCP gives it to the device on the profile it is on: the reservation in
    /// that profile's subnet, or for a device on no known profile, its only one.
    active: bool,
}

#[derive(Serialize)]
struct SpeedData {
    up: f64,
    down: f64,
}
// Response: Vec<Device>
// Backend: reads DHCP hosts, the neighbor table, the bridge FDB, hostapd
// clients, DHCP leases, nlbwmon, conntrack, `wg show`, a
// persistent identity cache (/etc/startwrt/device_names.json) that remembers
// DHCP/mDNS-advertised hostnames and DHCP fingerprints per MAC, live DHCP
// fingerprints captured by a dnsmasq dhcp-script hook
// (/var/run/dnsmasq/dhcp.fingerprints), and an embedded IEEE OUI registry
// snapshot — the last two label devices that never advertise a name. The
// backend resolves the full name fallback chain server-side and returns a
// single `name`.
```

### `devices.update`

```rust
#[derive(Deserialize)]
struct DeviceUpdateReq {
    /// `AA:BB:CC:DD:EE:FF`.
    mac: String,
    /// Absent leaves the assigned name untouched; empty clears it. Otherwise
    /// a hostname label — letters, digits, and hyphens, no leading or
    /// trailing hyphen, at most 63 characters — since dnsmasq serves it.
    #[serde(default)]
    name: Option<String>,
    /// On: `ipv4` becomes the reservation in the profile whose subnet holds
    /// it, replacing the one there. Off: the reservation `ipv4` names is
    /// deleted; with `ipv4` empty, the one in the profile the device is on.
    ipv4_static: bool,
    /// Dotted-quad, or empty.
    ipv4: String,
    /// Reservations to delete, by address.
    #[serde(default)]
    remove_ipv4_reservations: Vec<String>,
}
// Every field lands in the config dnsmasq reads, which it refuses to start on
// if malformed, so each is validated: a bad one is rejected with
// `InvalidValue` and nothing is written.
// A changed reservation must be a host address, other than the router's, in
// the subnet of the profile the device is on (from the neighbor table, the
// bridge, and its lease); for a device on no known profile, in some profile's
// subnet. It must not be another device's reservation, since dnsmasq does not
// start with one address on two hosts. An unchanged reservation is accepted as
// stored.
// Deleting a reservation an enabled published port forwards to is refused with
// `InvalidValue`; replacing it within its profile moves the port to the new
// address.
// Response: null
// Backend: the device's settings and first reservation live on its first DHCP
// host section, each further reservation on its own section carrying the
// device's name, so every section has an address while any reservation
// remains. Reloads dnsmasq, and the firewall when a port moved.
// No IPv6 fields: devices choose their own IPv6 addresses (SLAAC), so there is
// no user-facing IPv6 reservation. A legacy `hostid` (written by older releases,
// read by `published-ports.reconcile` as a fallback) is left untouched.
```

### `devices.set-auto-forward`

```rust
#[derive(Deserialize)]
struct SetAutoForwardRequest {
    mac: String,
    allow: bool,
}
// Response: null
// Backend: stores the interface of the profile the device is on as `_allow_pcp`
// on its DHCP host section, creating one if needed, and invalidates the
// port-control authorization cache so the change applies immediately; allowing
// also clears the device's `auto_port_forward_requests`. The profile the device
// is on is the one whose VLAN the bridge forwarding table holds its MAC on once
// each of its neighbor, unexpired lease and reserved addresses on the other
// profiles has been solicited, else the one holding all its reservations;
// allowing fails for a device on no profile, on several, or on a profile whose
// WAN Access is None. Default is off: a device can create forwards via PCP/UPnP
// only from the profile its grant names, from an address in that profile's
// subnet, and never from a profile whose WAN Access is None.
// A change also closes the forwards the device already holds, rather than
// leaving them open until their leases lapse (up to a week).
```

### `devices.set-dns-injection`

```rust
#[derive(Deserialize)]
struct SetDnsInjectionReq {
    mac: String,
    allow: bool,
}
// Response: null
// Backend: stores the interface of the profile the device is on as
// `_allow_dns_inject` on its DHCP host section, creating one if needed
// (allowing fails as for `devices.set-auto-forward`, WAN Access aside), and
// applies the change immediately.
// The device publishes only from addresses on that profile. `allow: false`
// also drops the records the device has published.
```

### `devices.set-router-advertisements`

```rust
#[derive(Deserialize)]
struct SetRouterAdvertisementsReq {
    mac: String,
    allow: bool,
}
// Response: null
// Backend: stores the interface of the profile the device is on as `_allow_ra`
// on its DHCP host section, creating one if needed (allowing fails as for
// `devices.set-auto-forward`, WAN Access aside), renders the allowed MACs into
// the LAN guard's `ra_allow` set and each with its profile's VLAN into
// `ra_allow_pvid` and `ra_allow_vid`
// (/usr/share/nftables.d/ruleset-pre/11-startwrt-lan-ra-allow.nft), and reloads
// the firewall on every call, including one that changes nothing, so repeating
// a request whose reload failed applies it. A failed reload is an error even
// though the setting is saved. Default is off: the guard drops router
// advertisements switched between bridge ports from any other source MAC, and
// an allowed MAC's arriving on another VLAN.
```

### `devices.forget`

```rust
#[derive(Deserialize)]
struct DeviceMacReq {
    mac: String,
}
// Response: null
// Backend: removes the DHCP host for the MAC and its remembered name, closes
// any automatic (PCP/UPnP) forwards the device holds — forgetting it drops the
// `_allow_pcp` grant with the host section, so those forwards would otherwise
// outlive the authorization that created them — removes it from the LAN
// guard's router-advertisement allow list, flushes
// matching neighbor/ARP entries (`ip neigh del`), and rewrites every dnsmasq
// lease file (the base file plus per-profile /tmp/dhcp.leases.dns_*) with each
// instance holding the lease stopped by name, so the in-memory lease can't
// resurrect the entry, then reloads dnsmasq. A still-connected device reappears
// on its next network activity. If the allow-list reload fails, the rest still
// happens and the call returns the error; forgetting again retries it.
```

### `devices.data-usage`

```rust
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum DataUsagePeriod {
    Week,
    Month,
    #[serde(rename = "3months")]
    ThreeMonths,
}

#[derive(Deserialize)]
struct DataUsageReq {
    mac: String,
    period: DataUsagePeriod,
}

#[derive(Serialize)]
struct DataUsagePoint {
    /// Unix timestamp (seconds) at UTC midnight of the day this point covers
    timestamp: u64,
    /// Bytes uploaded that day
    upload: u64,
    /// Bytes downloaded that day
    download: u64,
}
// Response: Vec<DataUsagePoint>, daily granularity, oldest first.
// Days the device had no traffic (or the archive is missing) are zero-filled.
// Backend: fans out `nlbw -c json -g mac -t YYYY-MM-DD` over the requested window.
```

---

## 7. Published Ports

### `published-ports.list`

Returns all port forwarding rules with enriched device info and status.

```rust
// Request: {}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum PublishedPortStatus {
    Active,
    /// One protocol works but the other can't: the device has no IPv4 ("IPv4
    /// unavailable") or no IPv6 ("IPv6 unavailable") address, or the IPv6
    /// forward is stranded on an old prefix ("IPv6 address out of date").
    Partial,
    /// Device offline, or not in the device list ("Device not found")
    Paused,
    /// The port forwards into a profile the device is not on ("Applies when
    /// the device is on the <profile> profile"). Its profile is that of its
    /// IPv4 target's subnet, else of its rule's zone.
    Inactive,
    /// No usable address ("No addresses available"), or (IPv6-only) the forward
    /// is stranded on an old delegated prefix ("IPv6 address out of date" — the
    /// device's current GUA is in a different /64; normally repaired by the
    /// ipv6_tracker-triggered reconcile, or the wan6 hotplug's).
    Error,
    Disabled,
}

#[derive(Serialize)]
struct PublishedPort {
    id: String,
    enabled: bool,
    label: String,
    device_mac: String,
    /// Internal port or range, e.g. "8123" or "27015-27030"
    ports: String,
    protocol: Protocol,
    ipv4: bool,
    ipv6: bool,
    /// External port for IPv4 (if different from internal)
    ipv4_public_port: Option<String>,
    /// "any" or CIDR like "203.0.113.0/24"
    source: String,
    /// The user confirmed capturing a WAN port already in use (see
    /// `published-ports.set`); round-tripped so later saves don't re-prompt.
    override_wan_ports: bool,
    // --- Enriched by backend ---
    status: PublishedPortStatus,
    status_reason: Option<String>,
    device_name: Option<String>,
    /// The address the IPv4 forward targets, else the device's.
    device_ipv4: Option<String>,
    /// The address the IPv6 rule's election picks on the port's profile; with
    /// no prefix assigned, the device's.
    device_ipv6: Option<String>,
}
// Response: Vec<PublishedPort>
// Backend: reads firewall redirects + rules, resolves device info from DHCP/ARP
```

### `published-ports.set`

Replaces the full list of published ports.

```rust
#[derive(Deserialize)]
struct PublishedPortInput {
    id: String,
    enabled: bool,
    label: String,
    device_mac: String,
    ports: String,
    protocol: Protocol,
    ipv4: bool,
    ipv6: bool,
    ipv4_public_port: Option<String>,
    source: String,
    /// Confirms forwarding a WAN port already used by a router service or
    /// hostname route. Round-tripped through `list` so confirmation is asked
    /// once per port.
    #[serde(default)]
    override_wan_ports: bool,
}

#[derive(Deserialize)]
struct PublishedPortsSetRequest {
    ports: Vec<PublishedPortInput>,
}

#[derive(Serialize)]
struct WanPortCollision {
    id: String,
    label: String,
    /// The colliding router-service port spec(s), e.g. ["443", "22"].
    router_service_ports: Vec<String>,
    /// Colliding ports held by hostname routes.
    hostname_route_ports: Vec<SniPortUse>,
}

#[derive(Serialize)]
struct SniPortUse {
    ports: String,
    /// The routed hostnames on the port, deduped and sorted.
    hostnames: Vec<String>,
    /// Display names (or MACs) of the devices the routes deliver to.
    devices: Vec<String>,
}

#[derive(Serialize)]
struct PublishedPortsSetResult {
    pending_wan_port_collisions: Vec<WanPortCollision>,
}
// Backend: rebuilds firewall redirect+rule sections (dropping automatic forwards
// that overlap an enabled manual port), resolves device IPs, reserves an enabled
// IPv4 port's target in its profile when the device has no reservation there
// (a target another device has reserved is refused with `InvalidValue`, unless
// the port already forwarded there), then reloads the firewall (restarting it
// only if the reload fails) and, if a reservation was added, dnsmasq
```

The request is applied **unless** an enabled IPv4 forward without
`override_wan_ports` would capture a port already in use on the WAN — a live input-chain ACCEPT rule: Remote Access (80/443/22, including
"When behind NAT" mode whenever the WAN address is private) or the VPN
server's listen port. nftables applies prerouting DNAT before the routing
decision, so such a forward silently diverts those router services to the
device (issue #3451). In that case nothing is applied and
`pending_wan_port_collisions` names the offending ports; the UI shows a
confirmation dialog and re-saves with `override_wan_ports: true` on the named
ports. An empty list in the response means the request was applied.
A colliding port whose WAN-input rule is an SNI-demux admit rule is reported
under `hostname_route_ports` instead of `router_service_ports`, with the routed
hostnames and owning devices filled in from the live demux — the real holder is a device's
hostname routes, and the dialog names them rather than blaming the router.
The split is informational only: the override works identically and removes
the displaced hostname routes when the manual rule is saved.
Detection is transport-aware (Remote Access is TCP, WireGuard is UDP — a
UDP-only forward on 443 collides with nothing) and skipped in configs-only
mode (the CLI editor confirms implicitly).
The automatic (PCP/UPnP) path refuses the same collision outright — a
protocol client can't be asked.

Validation (errors with `MissingDeviceAddress`, rejecting the whole request):

- An enabled `ipv4` port whose device has no resolvable IPv4 address.
- An enabled `ipv6` port when the router has no global IPv6 prefix delegated.
- An enabled `ipv6` port whose device has no GUA — it is offline, or has only a
  ULA or link-local address — unless the port already has an IPv6 rule for the
  same `id` and `device_mac`. A new IPv6 port, one newly switched to IPv6, or
  one moved to another device needs the device online with a GUA.
- An enabled `ipv6` port with no address for its rule (below) and no IPv6 rule
  for the same `id` and `device_mac`, e.g. a device holding only a GUA of a
  prefix the router no longer assigns.

An `ipv4` port keeps the profile of the address it forwards to: a stored port
for the same `id` and `device_mac` targets the device's reservation in that
profile, or its stored address when there is none, whichever profile the device
is on. A new port, one newly switched to IPv4, or one moved to another device
targets the device's reservation on the profile it is on, else its live
address. The forward's zone follows its target.

An `ipv6` port's rule pins the tracker-elected stable GUA the device holds on
the bridge of the rule's zone, within a prefix currently assigned to that
bridge; with none (e.g. saved mid-prefix-rotation), a usable address a neighbor
entry on that bridge holds within one of its prefixes, and the tracker's
reconcile retargets the rule within seconds of the device acquiring an in-prefix
address. A router with no assigned prefix uses the resolved address as-is. With
neither (the device has no GUA), the rule keeps the `dest_ip` its existing rule
for the same `id` and `device_mac` held, as an fw4 rule keeps its address while
the host is away, and keeps that rule's `dest` zone when the device's zone
cannot be resolved either; this holds for disabled ports and in configs-only
mode too. A disabled port, or any port in configs-only mode (neither is
validated), with no such rule and no address writes no IPv6 rule and reads back
with `ipv6: false`. There is no DHCP `hostid` pinning (devices choose their own
IPv6 addresses; odhcpd also misparses colon-separated hostids) — `reconcile`
keeps the rule current instead. Legacy hostids written by older releases are
left in place and still serve as a last-resort reconcile fallback.

### `published-ports.auto-list`

Automatic port uses created by authorized LAN devices themselves via PCP or
UPnP IGD (the server half of StartOS's gateway autoconfiguration). Read-only from
the UI: the requesting device creates, renews, and withdraws them; unrenewed
forwards expire on the lifetime the protocol granted the client (the daemon
sweeps leases every minute). Distinct from manual published ports — they never
appear in `published-ports.list`, and `published-ports.set` leaves them alone
_except_ that a manual rule claiming an auto-held external port wins: `set`
removes the overlapping auto forward.

Besides plain forwards, the list includes **SNI hostname routes** (label
`"SNI"`, `hostname` set): TLS routes on a shared external port, demultiplexed
by ClientHello SNI so several devices/hostnames share one port. These live in
daemon memory (not UCI), always carry a lease (≤1h, device-renewed), and do
not survive a daemon restart — the device re-asserts them. A demuxed port
reads as router-reserved to manual and plain-auto forwards. Ports the router
answers on itself refuse hostname routes — except 443, where Remote Access
coexists with the demux: while routes share the port, connections naming no
routed hostname (e.g. browsing the router by IP, which sends no SNI) are piped
to the router's own UI, admitted from exactly the sources the Remote Access
mode allows (any in "always"; RFC1918 in "behind-nat" behind NAT; none in
"never"). A route is granted only once its listener is actually bound
(`NO_RESOURCES` / UPnP fault 501 otherwise), so a granted route can never
leave the port open with nothing serving it.

```rust
// Request: {}

#[derive(Serialize)]
struct AutomaticPortUse {
    /// Stable per automatic port use.
    id: String,
    /// "PCP", "UPnP", or "SNI" for a hostname route.
    kind: String,
    /// May be empty on an SNI row whose target address matches no known device.
    device_mac: String,
    device_name: Option<String>,
    /// Forward target address on the LAN.
    internal_ip: Option<String>,
    /// Internal port or range, e.g. "8443" or "1000-1009".
    ports: String,
    /// External (WAN) port or range.
    public_ports: String,
    /// Seconds until the lease expires if the device stops renewing it. None
    /// right after a daemon restart, before the first grace lease is granted.
    expires_secs: Option<u64>,
    /// TLS-SNI hostname for an SNI route; None for plain forwards.
    hostname: Option<String>,
}
// Response: Vec<AutomaticPortUse>
// Backend: reads automatic firewall redirects plus the SNI demux's live
// routes; names enriched from DHCP host entries and the persistent
// device-name cache.
```

### `published-ports.wan-changed`

```rust
// Request: {}
// Response: null
```

Internal endpoint, **not called from the frontend**; its `startwrt-cli` caller
authenticates with the local auth token. Fired by the
`/etc/hotplug.d/iface/99-startwrt-port-control` hook on `wan` `ifup`/
`ifupdate`: forwards to the daemon, which re-keys live SNI hostname routes
onto the (possibly changed) WAN IPv4 — their listeners bind the WAN address
itself — and re-scopes the HTTP→HTTPS redirect's port-80 WAN admission rule
(`HTTP to HTTPS redirect`, present while WAN TCP 443 is published) to that
address. The daemon's sweep re-checks once a minute as a backstop. No-op in
configs-only mode.

### `published-ports.reconcile`

```rust
// Request: {}
// Response: null
```

Internal endpoint, **not called from the frontend**; its `startwrt-cli` caller
authenticates with the local auth token. Fired two
ways: by the `/etc/hotplug.d/iface/99-startwrt-published-ports` hook on `wan6`
`ifup`/`ifupdate` (i.e. when the ISP-delegated IPv6 prefix changes) — the CLI
forwards the call to the daemon (`with_call_remote`), where the `ipv6_tracker`'s
live history lives — and by the `ipv6_tracker`'s own debounce whenever a
rule-relevant device's live address set or election changes. Recomputes the
`dest_ip` of every `pp_*_v6` forward: the tracker-elected stable GUA the device
(the rule's MAC on the bridge of its zone) currently holds within a prefix
assigned to that bridge, otherwise `bridge_prefix ++ suffix` recombined with
that bridge's first assigned /64 — the suffix from that bridge's tracker history
when the elected address is EUI-64, else a legacy stored `hostid` (suppressed
when history proves the device does not use EUI-64). A forward with neither
source is left untouched. Reloads the firewall only if something changed. No-ops
when the router currently has no global prefix (a flap to "none" never wipes
rules).

### `published-ports.sync-hairpin`

```rust
// Request: {}
// Response: null
```

Internal endpoint, **not called from the frontend**. Re-derives every hairpin
projection from the firewall config and the router's current WAN IPv4
addresses (`ubus call network.interface.wan status`) — the `reflection_zone`
list on each published-port and automatic-forward redirect, and the LAN-side
copies of each IPv6 published-port rule — and writes the config only if
something changed. A profile's WAN Whitelist and Blacklist entries are read
against those addresses (for an IPv6 rule, against the device's own address),
so the result depends on the live WAN state. It does not reload the firewall:
the WAN-schedule crontab runs it between its `uci commit` and its
`/etc/init.d/firewall reload`, where the blackout REJECT the edge just wrote
must also take that profile's hairpin away, and the `wan` hotplug hook
(`99-startwrt-published-ports`) runs it on `ifup`/`ifupdate` followed by its
own reload. Runs in the CLI process against `/etc/config` (no
`with_call_remote`).

---

## 8. Outbound VPN (WireGuard Clients)

### `vpn-client.list`

```rust
// Request: {}

#[derive(Serialize)]
struct OutboundVpn {
    /// WireGuard interface name (e.g. "wg_proton")
    id: String,
    label: String,
    /// "Internet" or another VPN's label (for chaining)
    target: String,
    enabled: bool,
    /// Which security profiles route through this VPN
    used_by: Vec<String>,
    /// True when the WG config supplied at least one IPv6 `Address`. Non-admin
    /// profiles pointed at an outbound VPN with `supports_ipv6 == false` get
    /// IPv6 disabled (RA/DHCPv6) to avoid leaking around the tunnel. The admin
    /// (LAN-owning) profile is exempt: its RA/DHCPv6 are owned solely by the
    /// LAN IPv6 settings, and a v4-only VPN outbound fails IPv6 closed via the
    /// kill-switch route instead (LAN devices keep local ULA IPv6).
    supports_ipv6: bool,
    /// The MTU the user set (the vpn_client section's `mtu`), else null.
    mtu: Option<u16>,
    /// The largest MTU whose packets fit through what this VPN connects via:
    /// the MTU of the VPN it connects via, or of the WAN (its `mtu`, else 1492
    /// for PPPoE and 1500 otherwise), less 60 bytes for an IPv4 server or 80
    /// for an IPv6 one, at most 1500. A hostname server connecting over the
    /// WAN counts as IPv6 while the WAN carries IPv6; a chained one not yet
    /// looked up counts as IPv4 when its target has an IPv4 address.
    default_mtu: u16,
    /// Resolvers reached through the tunnel (the interface's `list dns`).
    dns: Vec<IpAddr>,
    status: OutboundVpnStatus,
    /// Seconds since the tunnel's latest handshake, measured on the router.
    /// null when it has never completed one.
    last_handshake_secs: Option<u64>,
}

#[serde(rename_all = "kebab-case")]
enum OutboundVpnStatus {
    Disabled,
    /// A handshake completed within the last 180 seconds.
    Connected,
    /// Nothing has sent through the tunnel since its session lapsed.
    Idle,
    /// Sends go unanswered: the peer never answered a second handshake
    /// initiation, or the router sent after the session lapsed within the last
    /// 120 seconds. Also an enabled tunnel with no peer endpoint.
    NotResponding,
}
// Response: Vec<OutboundVpn>
```

### `vpn-client.create`

```rust
#[derive(Deserialize)]
struct OutboundVpnCreateRequest {
    label: String,
    target: String,
    /// Raw WireGuard .conf file contents
    config: String,
    /// Replaces the .conf's `DNS =` servers. null/absent keeps them.
    #[serde(default)]
    dns: Option<Vec<IpAddr>>,
}

#[derive(Serialize)]
struct OutboundVpnCreateResponse {
    /// The assigned interface ID
    id: String,
}
// Backend: parses WireGuard config, creates UCI interface+peer, bounces the WG
// interface, and reloads network.
// An uncommented `MTU` in the .conf (1280–1500) below `default_mtu` becomes
// the VPN's own MTU; a commented `#MTU` is ignored. The dedicated vpn_<X> egress zone also gets
// `option mtu_fix 1` (TCP MSS clamp) as a backstop against too-high MTU.
// The address entries of the .conf's `DNS =` line (or `dns`, when given)
// become `list dns`; search-domain entries are dropped.
//
// DNS for a profile routed through the VPN, first match wins: the profile's
// custom servers, then the VPN's `list dns`, then the system custom servers —
// then 1.1.1.1 and 2606:4700:4700::1111 (`dns_source = "fallback"`) —
// all reached through the tunnel and failing closed with it (dnsmasq
// `server <ip>@<iface>` for the VPN's own servers, a per-profile SmartDNS group
// with `-interface <iface>` upstreams otherwise).
//
// Validation (InvalidValue on failure): the config MUST be a WireGuard .conf —
// it requires `[Interface]` + `[Peer]` headers, a valid PrivateKey/PublicKey
// (base64 32-byte), at least one interface `Address`, and a peer `Endpoint`.
// OpenVPN configs (no INI headers) are rejected with an OpenVPN-specific
// message. The web UI mirrors this with an async file-content check before
// submit, but the backend is the authoritative gate.
//
// `target` must be "Internet" or an existing VPN's label (else InvalidValue),
// must not close a chain cycle (VpnChainCycle), and must not name a VPN that
// is disabled (VpnDisabled) — a disabled interface is never registered with
// netifd, so its chain table holds only the `unreachable` defaults and this
// VPN could never connect. `vpn-client.set-enabled` holds the
// other half of that invariant, refusing to disable a VPN that something
// already chains through.
//
// A chained VPN (target ≠ "Internet") additionally needs a target tunnel with
// an address of the endpoint's family whose peer AllowedIPs cover the endpoint
// (InvalidValue).
//
// A chained VPN's hostname Endpoint moves to the vpn_client section's
// `server`, and the router looks it up in plain DNS through the target's
// tunnel alone, carrying the target's chain mark (Network on failure). It asks
// those of the servers a profile routed through the target would use that the
// target carries, and takes an IPv4 address the target carries over an IPv6 one. The address becomes the peer's `endpoint_host`.
// Retargeting to "Internet" moves the hostname back. While a chained tunnel
// sends without a handshake for 180 seconds, the daemon looks the name up
// again, with at least 120 elapsed seconds between attempts. A new address
// rewrites the endpoint and MTUs and restarts the tunnel; routing is unchanged.
// A bracketed IPv6 Endpoint is stored without its brackets.
//
// Routing: each VPN's vpn_client section holds a `chain_id` N (1–255, kept
// once assigned). Deletion retires N for the rest of this router boot, even
// across daemon restarts. Saved managed WireGuard marks also reserve their N.
// Rules `vcm_<iface>`/`vcm6_<iface>` (priority 90) send
// firewall mark N<<24 (mask 0xff000000) to table 6000+N, which holds a
// default through the VPN's tunnel (`vct_`, and `vct6_` when the tunnel has an
// IPv6 address) above `unreachable` defaults on loopback at metric 2048
// (`vctb_`, `vctb6_`). A chained VPN's interface gets its target's mark as
// WireGuard `fwmark`, and `nohostroute '1'`. If no parent table routes a
// reserved mark, two terminal rejects per family stop the lookup before WAN.
// Each reject keeps the mark blocked while netifd replaces the other.
// `vcm6_out_<iface>` selects the same IPv6 table for DNS sockets bound to
// the tunnel. The migration replaces `vcr_`/`vcrb_` routes with parent rules
// before starting `network`.
//
// MTU: a saved MTU caps the path budget. The interface MTU is recalculated on
// create, update, a WAN IPv4 or IPv6 change, endpoint refresh, and at boot.
// An edit or endpoint refresh cannot make an additional VPN's path budget
// fall below 1280 (InvalidValue). Existing paths below the minimum remain
// editable, and their interface MTU and `default_mtu` stay at 1280.
```

### `vpn-client.update`

```rust
#[derive(Deserialize)]
struct OutboundVpnUpdateRequest {
    id: String,
    label: String,
    target: String,
    /// The VPN's own MTU (1280–1500). null/absent uses `default_mtu`. The web
    /// edit form always submits the field's current value.
    #[serde(default)]
    mtu: Option<u16>,
    /// Replaces the interface's `list dns`. null/absent keeps it.
    #[serde(default)]
    dns: Option<Vec<IpAddr>>,
}
// Response: null
// Backend: updates label+target metadata and the interface `mtu` and `dns`
// options. Bounces the WG interface when its MTU changed or it was retargeted; a DNS
// change rewrites the DNS forwarding of the profiles routed through it.
//
// Validation: same `target` rules as vpn-client.create, except the disabled
// and chained-endpoint checks run ONLY when `target` differs from the stored
// one — mirroring guard_subnet_collision, so an unrelated edit (label, MTU)
// isn't blocked by a broken chain already present in the config. The cycle
// check runs after a rename is carried into dependents' targets.
```

### `vpn-client.delete`

```rust
#[derive(Deserialize)]
struct OutboundVpnDeleteRequest {
    id: String,
}
// Response: null
// Backend: removes UCI interface+peer sections and reloads network. Fails with
// VpnHasDependents while another VPN chains through it; profiles routed through
// it revert to `wan`.
```

### `vpn-client.set-enabled`

```rust
#[derive(Deserialize)]
struct OutboundVpnSetEnabledRequest {
    id: String,
    enabled: bool,
}
// Response: null
// Backend: sets/clears UCI disabled flag, brings the WG interface up/down, and
// reloads network. Disabling fails with VpnHasDependents while another VPN
// chains through it, and reverts profiles routed through it to `wan`.
```

---

## 9. Inbound VPN (WireGuard Servers)

> These endpoints already exist. Included for completeness.

### `vpn-server.list`

```rust
// Request: {}

#[derive(Serialize)]
struct VpnServer {
    profile: String,
    label: String,
    enabled: bool,
    listen_port: u16,
    endpoint: String,
    public_key: String,
    server_address: String,
    peers: Vec<VpnServerPeer>,
}

#[derive(Serialize)]
struct VpnServerPeer {
    name: String,
    ip: Option<String>,
    public_key: Option<String>,
    preshared_key: Option<String>,
    /// Route all traffic (LAN + WAN) through tunnel. Default/absent = split tunnel (LAN only).
    route_all: Option<bool>,
    /// May publish DNS records into the router's resolver. Default/absent = denied.
    allow_dns_injection: Option<bool>,
}

#[derive(Serialize)]
struct VpnServers {
    servers: Vec<VpnServer>,
}
```

### `vpn-server.set`

```rust
#[derive(Deserialize)]
struct SetArgs {
    profile: String,
    config: VpnServerConfig,
}

#[derive(Deserialize)]
struct VpnServerConfig {
    label: String,
    enabled: bool,
    listen_port: u16,
    endpoint: String,
    private_key: Option<String>,
}
// Response: null. InvalidValue for a listen_port 0 or one another WireGuard interface listens
// on or another inbound VPN server is configured with, an access point's management tunnel
// included.
```

### `vpn-server.delete`

```rust
#[derive(Deserialize)]
struct DeleteArgs {
    profile: String,
}
// Response: null
```

### `vpn-server.peer-add`

```rust
#[derive(Deserialize)]
struct PeerAddArgs {
    profile: String,
    peer: VpnServerPeer,  // the vpn-server.list peer shape
}

#[derive(Serialize)]
struct PeerAddResponse {
    /// WireGuard client config; `PrivateKey = <PRIVATE_KEY>` when the request supplied `public_key`
    client_config: String,
    public_key: String,
    ip: String,
}
```

### `vpn-server.peer-delete`

```rust
#[derive(Deserialize)]
struct PeerDeleteArgs {
    profile: String,
    public_key: String,
}
// Response: null
```

### `vpn-server.peer-rename`

Changes only the peer's display name. The key, address, and WireGuard session are untouched.
Fails with `NotFound` if the server or the peer does not exist.

```rust
#[derive(Deserialize)]
struct PeerRenameArgs {
    profile: String,
    public_key: String,
    /// Validated like `peer-add`'s `name`.
    name: String,
}
// Response: null
```

### `vpn-server.peer-set-dns-injection`

```rust
#[derive(Deserialize)]
struct PeerSetDnsInjectionArgs {
    profile: String,
    public_key: String,
    allow: bool,
}
// Response: null
// Backend: stores `_allow_dns_inject` on the peer's `wireguard_wg_<profile>`
// section and applies the change immediately. A peer's signed updates are
// refused without it. `allow: false` also drops the records the peer has
// published.
```

---

## 10. WiFi

> These endpoints already exist. Included for completeness.

### `wifi.get`

```rust
// Request: {}

#[derive(Serialize)]
struct WifiRadio {
    band: String,       // "2g", "5g"
    channel: String,    // "auto", "1", "36", etc.
    /// Channel width in MHz, from the radio's htmode. Null when the mode sets
    /// none (NOHT); null on `set` keeps the current width.
    width: Option<u32>,
    enabled: bool,
    broadcast: bool,
}

#[derive(Serialize)]
struct Password {
    label: String,
    profile: Option<ProfileId>,
    password: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Wifi {
    ssid: String,
    broadcast_separately: bool,
    /// ISO 3166-1 alpha-2 regulatory country, written to every radio. `null`
    /// (the factory state) leaves the radios on the world domain.
    country: Option<String>,
    radios: HashMap<String, WifiRadio>,
    passwords: Vec<Password>,
}
// Response: Wifi
// A router whose wireless config declares no radio has no radios, no passwords
// and an empty `ssid`. A radio without an access point is `CorruptedWifi`.
```

### `wifi.set`

```rust
// Request: Wifi fields (camelCase) flattened in, plus a preview flag.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WifiSetRequest {
    #[serde(flatten)]
    wifi: Wifi<ProfileIdOpt>,               // wifi.get's response shape
    /// Apply nothing; report the devices leaving a profile they keep settings for.
    #[serde(default)]
    preview: bool,
}

// Response:
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WifiSetResult {
    /// Filled by a preview only. Entries are the shared snake_case
    /// `DeviceLeavingProfile` (see ethernet.set).
    leaving_profile: Vec<DeviceLeavingProfile>,  // `leavingProfile`
}
// A router without a radio refuses every request, preview included, with
// `InvalidRequest` before anything is written.
// Backend: a profile losing its last WiFi password is "vacated"; its WiFi devices
// (matched by current profile, since per-SSID mapping isn't available) move off
// that subnet. A preview runs the save's configuration validation without
// applying the settings and returns those with a reservation or published port
// for the vacated profile. Both apply again when the device returns to that
// profile. Saving can still fail while writing the configuration or reloading
// Wi-Fi.
// A `country` the regulatory database does not define is rejected with
// `InvalidValue` before anything is written; codes are upper-case, as in the
// database, so `us` is rejected. `null` clears it and returns the radios to the
// world domain.
// A radio whose band, channel or width changes, or that is being enabled, is
// rejected with `InvalidValue` unless `wifi.regulatory` lists the channel in its
// band with that width, or with any width when the radio has none (`autoWidths`
// for "auto"), or when the radio's PHY mode cannot express the width (HT stops
// at 40 MHz).
// A call that changes `country` instead rejects any width above 80 MHz; once the
// new country is in force, it moves a radio off a channel that country forbids
// to "auto" and narrows a width its channel cannot carry, as the daemon does at
// boot. Country changes apply even when a blackout defers the Wi-Fi reload.
```

### `wifi.blackout-get`

```rust
// Request: {}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BlackoutWindow {
    start_time: String,  // "HH:MM"; wire: `startTime`
    end_time: String,    // "HH:MM"; wire: `endTime`
    /// [Sun, Mon, Tue, Wed, Thu, Fri, Sat]
    days: [bool; 7],
}
// Response: Vec<BlackoutWindow>
```

A window may cross midnight: when `endTime < startTime` (e.g. `22:00`–`06:00`) it runs
from `startTime` on each selected day until `endTime` the _following_ day, and the
backend shifts the closing cron edge forward one day. Equal `startTime`/`endTime`
denotes a full 24-hour window on the selected days and is allowed. On `*-set`, windows
that overlap on the weekly timeline (wrap-aware) are rejected with `InvalidValue`, as is
a schedule that covers the entire week with no gap (the deconflicted crontab projection
would have zero edges — disable WiFi directly instead). The same wrap, overlap, and
full-week semantics apply to the profile `profiles.schedule-get` /
`profiles.schedule-set` windows.

### `wifi.blackout-set`

```rust
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BlackoutSetRequest {
    windows: Vec<BlackoutWindow>,
    /// Authorize turning Wi-Fi off now when a window covers the current time.
    #[serde(default)]
    confirm_immediate_blackout: bool,  // serialized as `confirmImmediateBlackout`
}

// Response:
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BlackoutSetResult {
    /// True (and nothing applied) when a window covers the router's current
    /// time and the caller hasn't confirmed. False once applied.
    pending_immediate_blackout: bool,  // `pendingImmediateBlackout`
}
// Backend: without confirmation it validates, applies nothing, and reports
// whether the windows cover the current time in the router's timezone; with
// confirmation it saves them and applies the blackout state at once — Wi-Fi
// down inside a window, up outside every window (a radio disabled in its own
// settings stays down). Every Wi-Fi reload, boot, and timezone change applies
// that state again, and cron runs `wifi.blackout-apply` at each window boundary.
```

### `wifi.blackout-apply`

Internal endpoint, **not called from the frontend**. Applies the blackout state
for the current time, exactly as `wifi.blackout-set` does after saving. The
blackout crontab runs it at every window boundary.

```rust
// Request: {}
// Response: null
```

### `wifi.edit`

CLI editor flow — opens the current WiFi config in `$EDITOR`, then calls
`wifi.set`. Not called by the
web UI.

```rust
// Request: {}
// Response: null
```

### `wifi.generate-password`

```rust
// Request: {}
// Response: String — a random 16-character alphanumeric password
```

### `wifi.regulatory`

```rust
// Request: {}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WifiRegulatory {
    /// ISO 3166-1 alpha-2 codes the firmware's regulatory database defines —
    /// the values `wifi.set` accepts for `country`.
    countries: Vec<String>,
    /// What an access point may use under the country currently in force,
    /// keyed by band ("2g", "5g"). Re-read after a `wifi.set` that changes
    /// `country`.
    bands: HashMap<String, BandChannels>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BandChannels {
    channels: Vec<ApChannel>,
    /// Widths automatic channel selection can serve without radar-detection
    /// channels.
    auto_widths: Vec<u32>,  // `autoWidths`
}

#[derive(Serialize)]
struct ApChannel {
    channel: u32,
    /// Widths in MHz (20, 40, 80, 160) whose every bonded 20 MHz channel is
    /// usable, using OpenWrt's bonding for the primary channel.
    widths: Vec<u32>,
}
// Response: WifiRegulatory
// Backend: reads `iw phy <phy> channels` for every radio. A channel is usable
// unless disabled or No IR; a width also needs the kernel's width flag on its
// channels. Under the US and its territories, mt76 disables 5250-5730 MHz on an
// MT7916 and keeps its 6 GHz channels No IR (the AW7916-NPD's FCC grant).
```

---

## 11. Security Profiles

> These endpoints already exist. Included for completeness.

### `profiles.list`

```rust
// Request: {}
// Response: Vec<ProfileId>
```

### `profiles.get`

```rust
// Request: ProfileIdOpt

#[derive(Serialize, Deserialize)]
enum LanAccess<Id> {
    #[serde(rename = "ALL")]
    All,
    #[serde(rename = "SAME_PROFILE")]
    SameProfile,
    /// Explicit list of allowed profiles — wire: `{ "other_profiles": [...] }`
    #[serde(rename = "other_profiles")]
    OtherProfiles(BTreeSet<Id>),
}

#[derive(Serialize, Deserialize)]
enum WanAccess {
    #[serde(rename = "ALL")]
    All,
    #[serde(rename = "NONE")]
    None,
    /// wire: `{ "whitelist": [...] }`
    #[serde(rename = "whitelist")]
    Whitelist(Vec<String>),
    /// wire: `{ "blacklist": [...] }`
    #[serde(rename = "blacklist")]
    Blacklist(Vec<String>),
}

/// `id: ProfileId` is flattened into the first three fields.
#[derive(Serialize)]
struct Profile<ProfileId> {
    fullname: String,
    interface: String,
    vlan_tag: u16,
    gateway_ip: String,
    /// "wan" for default WAN, or outbound VPN interface name
    outbound: String,
    lan_access: LanAccess<ProfileId>,
    wan_access: WanAccess,
    access_to_new_profiles: bool,
    owns_lan: bool,
    /// Always present in responses — an empty array when unset, never null
    #[serde(default)]
    dns_override: Vec<DnsServer>,
    /// "system", "custom", "vpn", or "fallback" (a VPN-routed profile
    /// resolving through the tunnel with 1.1.1.1 and its IPv6 address)
    dns_source: String,
}
// Response: Profile<ProfileId>
```

`lan_access` returns the stored mode (`startwrt.<profile>.lan_access` and
`lan_access_list`); the profile-to-profile forwardings in `firewall` are derived
from it. `other_profiles` omits whitelisted profiles that no longer exist.

### `profiles.create`

```rust
/// `id: ProfileIdOpt` is flattened into the first three fields.
#[derive(Deserialize)]
struct Profile<ProfileIdOpt> {
    fullname: Option<String>,
    interface: Option<String>,
    vlan_tag: Option<u16>,
    gateway_ip: String,
    outbound: String,
    lan_access: LanAccess<ProfileIdOpt>,
    wan_access: WanAccess,
    access_to_new_profiles: bool,
    owns_lan: bool,
    #[serde(default)]
    dns_override: Vec<DnsServer>,
    /// "system", "custom", or "vpn"
    #[serde(default)]
    dns_source: String,
}
// Response: ProfileId
// Errors: `ReservedVlanTag` (1028) for a vlan_tag of 0 or 4095 and above,
//   `DuplicateVlanTag` for one another profile holds, Admin's included.
// Validation: the Subnet rules below. outbound must be "wan" or an outbound VPN that vpn-client.list reports as
//   enabled: an unknown interface (or one that is a VPN server rather than a
//   client) is ErrorKind::NotFound, a disabled one ErrorKind::VpnDisabled.
//   A disabled VPN's tunnel never comes up, so routing a profile through it
//   would blackhole that profile.
```

### Subnet rules

Every write that adds or moves a profile or LAN gateway (`profiles.create`,
`profiles.set`, `lan.ipv4-set`) is checked against the configuration it is
about to save. Each added or moved `/24`:

- stays inside the LAN network block; the LAN itself must be an RFC 1918
  selection (`InvalidRequest`);
- holds no other profile's `/24` and no access point management tunnel's `/24` (`SubnetCollision`);
- leaves no DHCP reservation in the `/24` it moved off (`DhcpStaticHostsInSubnet`).

Subnets the write leaves unchanged always pass, so an already conflicting
configuration stays editable.

A `/24` may overlap a WAN IPv4 network; `profiles.wan-overlaps` reports it. With
standard profile routes and the default WAN metric, equal or wider WAN networks
do not displace a profile's route. More-specific WAN routes retain precedence
and can prevent devices in their range from reaching the router. An explicit
WAN metric is preserved and can change equal-prefix precedence.

On create and set, `lan_access: "ALL"` stores `access_to_new_profiles: true`,
`"SAME_PROFILE"` stores `false`, and `other_profiles` preserves the supplied flag.
An empty `other_profiles` with the flag false is stored as `"SAME_PROFILE"`.
Creating a profile adds it to every `other_profiles` list whose flag is true;
deleting one removes it from every list.

### `profiles.set`

```rust
// Request: the same flattened profile shape as profiles.create — all three id
// fields optional (they identify the profile to update, with profiles.get's
// lookup semantics) — plus a force flag.
#[derive(Deserialize)]
struct ProfileSetRequest {
    #[serde(flatten)]
    profile: Profile<ProfileIdOpt>,
    /// When true, forcibly delete VPN peers that would break due to the change.
    #[serde(default)]
    force: bool,
}
// Response: ProfileId
// Validation: same checks as profiles.create; a LAN owner's change that moves
//   the network block applies the Subnet rules to every profile it moves.
// LAN ownership comes from the resolved interface; owns_lan is ignored on update.
// VPN peer protection also uses the resolved interface for fullname-only lookups.
// Inbound VPN peers the new subnet would break fail the call with
//   ErrorKind::VpnPeersWouldBreak unless force is set.
```

### `profiles.delete`

```rust
// Request: ProfileIdOpt fields are flattened in alongside the preview flag.
#[derive(Deserialize)]
struct ProfileDeleteRequest {
    #[serde(flatten)]
    id: ProfileIdOpt,
    /// Delete nothing; report what deleting the profile deletes.
    #[serde(default)]
    preview: bool,
}

// Response: the reservations and published ports deleted with the profile.
#[derive(Serialize)]
struct ProfileDeleteResult {
    reservations: Vec<DeletedReservation>,       // { mac, name: Option<String>, ipv4 }
    published_ports: Vec<DeletedPublishedPort>,  // { id, label, mac, name: Option<String> }
}
// Backend: deletes the reservations in the profile's subnet and the published
// ports forwarding into it, IPv4 redirect and IPv6 rule, along with the
// profile's zone, interface, DHCP server and points of entry. A device's
// reservations in other profiles and its settings stay.
```

### `profiles.edit`

CLI editor flow — opens the matched profile (or, with `create: true`, a fresh
template) in `$EDITOR`, then calls `profiles.set` / `profiles.create`. Not
called by the web UI.

```rust
#[derive(Deserialize)]
struct EditArgs {
    get: ProfileIdOpt,  // CLI: --fullname / --interface / --vlan-tag
    create: bool,       // CLI: --create
}
// Response: ProfileId
```

### `profiles.schedule-get`

```rust
#[derive(Deserialize)]
struct ScheduleGetParams {
    interface: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ScheduleWindow {
    start_time: String,  // "HH:MM"; wire: `startTime`
    end_time: String,    // "HH:MM"; wire: `endTime`
    /// [Sun, Mon, Tue, Wed, Thu, Fri, Sat]
    days: [bool; 7],
}
// Response: Vec<ScheduleWindow>
// Backend: reads the profile's wan_schedule list from UCI; errors with
// MissingProfile for an unknown interface
```

### `profiles.schedule-set`

```rust
#[derive(Deserialize)]
struct ScheduleWindows {
    interface: String,
    windows: Vec<ScheduleWindow>,
}
// Response: null
// Backend: persists the windows to the profile's UCI wan_schedule, then
// regenerates the crontab projection and firewall rules. Same wrap/overlap/
// full-week validation as wifi.blackout-set (equal startTime/endTime = full
// 24-hour window; InvalidValue on overlap or gapless full-week coverage).
```

### `profiles.wan-overlaps`

```rust
// Request: {}
// Response: Vec<WanOverlap>, empty while the WAN has no IPv4 address

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WanOverlap {
    profile: String,      // fullname
    interface: String,
    subnet: String,       // the profile's /24, e.g. "192.168.0.0/24"
    wan_network: String,  // the overlapping WAN network, e.g. "192.168.0.0/24"
}
// Backend: every profile whose /24 overlaps a live or static WAN IPv4 network.
```

---

## 12. SSH Keys

### `ssh-keys.list`

```rust
// Request: {}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SshKeyResponse {
    /// e.g. "ssh-ed25519", "ssh-rsa"
    algorithm: String,
    /// MD5 fingerprint of the public key (unique identifier)
    fingerprint: String,
    /// Comment/hostname portion
    hostname: String,
}
// Response: Vec<SshKeyResponse>
// Backend: reads /etc/dropbear/authorized_keys, parses with openssh_keys crate
```

### `ssh-keys.add`

```rust
#[derive(Deserialize)]
struct SshKeyAddParams {
    /// Full SSH public key line (e.g. "ssh-ed25519 AAAA... user@host")
    key: String,
}
// Response: SshKeyResponse (the newly added key)
// Backend: validates with openssh_keys, checks for duplicates via fingerprint,
//          appends to /etc/dropbear/authorized_keys, creates /etc/dropbear if needed
```

### `ssh-keys.delete`

```rust
#[derive(Deserialize)]
struct SshKeyDeleteParams {
    /// MD5 fingerprint of the key to remove
    fingerprint: String,
}
// Response: null
// Backend: removes line matching fingerprint from /etc/dropbear/authorized_keys
```

---

## 13. Setup

### `setup.status`

No auth required — polled by the setup wizard.

```rust
// Request: {}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SetupStatusRes {
    /// True when a StartWRT firmware image booted from removable media (setup
    /// wizard mode); wire: `setupMode`
    setup_mode: bool,
    disk: DiskState,
    /// A package install the user hasn't opted into (guest mode): after login the
    /// UI routes to the opt-in screen (§ 19). Here rather than on `adopt.status`
    /// because routing needs it before a session exists. Turns false once
    /// `adopt.apply` has finished applying.
    guest: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DiskState {
    /// An eMMC device was found; wire: `emmcFound`
    emmc_found: bool,
    /// The eMMC has existing firmware (rootfs partition present); wire: `hasFirmware`
    has_firmware: bool,
}
```

### `setup.flash`

Public setup command requiring a typed response stream, refused outside setup mode. `FlashParams` carries `mode`, `password: PasswordType` and optional `timezone`; unwrapped passwords require completed encrypted admission. Initial success is null, items are `SetupEvent` progress, and the final null confirms the actual provisioning result. Progress counters are not completion.

The daemon's exclusion gate is shared with legacy `POST /api/setup/flash`. Accepted work retains that gate through worker completion; observation cancellation or transport loss never aborts firmware writes. No observer retries the command automatically. The non-Send operation reuses start-core's `make_send` runtime owner. Legacy NDJSON adapts the same operation result into Complete/Error events; typed RPC carries its outcome in the terminal instead. Legacy HTTP still requires JWE for passwords and retains the public-key endpoint. Unwrapped HTTP inputs return an NDJSON error before work starts.

### `setup.get-pubkey`

No auth required. Returns the public half of an ephemeral P-256 key the daemon
generates each time it starts. `/api/setup/flash` and legacy HTTP first-password clients encrypt the admin password to it. New first-password and flash clients send a string inside admitted RPC; the shared password decoder rejects unwrapped input without a completed encrypted session.

```rust
// Request: {}
// Response: public JWK, e.g. { "kty": "EC", "crv": "P-256", "x": "…", "y": "…" }

/// Legacy password envelope from start-core.
struct EncryptedWire {
    /// JWE JSON serialization: alg ECDH-ES, enc A128CBC-HS256
    encrypted: Value,
}
```

---

## 14. Activity

### `activity.list`

```rust
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActivityListParams {
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Serialize)]
struct ActivityEntry {
    id: i64,
    timestamp: String,
    category: String,   // e.g. "auth", "wan", "backup"
    action: String,     // e.g. "login", "dns-updated"
    success: bool,
    summary: String,
    /// Omitted from the JSON when absent
    error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ActivityListResponse {
    entries: Vec<ActivityEntry>,
    total: usize,
}
// Backend: reads the SQLite activity log (/var/lib/startwrt/activity.db),
// newest first
```

### `activity.delete`

```rust
#[derive(Deserialize)]
struct ActivityDeleteParams {
    id: i64,
}
// Response: null (NotFound if no such entry)
```

### `activity.clear`

```rust
// Request: {}
// Response: null
// Backend: deletes all activity entries
```

---

## 15. Backup

### `backup.create`

```rust
#[derive(Deserialize)]
struct BackupCreateParams {
    password: String,  // the current admin password; IncorrectPassword (7) otherwise
}

#[derive(Serialize)]
struct BackupCreateRes {
    /// Download the backup via GET /rest/rpc/{guid}
    guid: String,
    filename: String,  // "backup-<hostname>-<YYYY-MM-DD>.swbk"
}
// Backend: checks the password against /etc/shadow, runs
// `sysupgrade --create-backup -`, encrypts the archive, and registers a
// one-shot download continuation at /rest/rpc/{guid}
```

An encrypted backup is one file:

```
"STARTWRT-BACKUP" | version (u8 = 1) | header length (u32 BE) | header JSON
| nonce (12 bytes) | AES-256-GCM ciphertext of the .tar.gz | tag (16 bytes)
```

The header JSON holds StartOS's `unencrypted-metadata.json` fields:
`passwordHash`, an Argon2id hash of the admin password, and `wrappedKey`, a
random 32-byte key wrapped under that password by start-core's
`wrap_backup_key`. That key encrypts the archive, authenticating every byte
before the nonce.

### `backup.restore`

```rust
#[derive(Deserialize)]
struct BackupRestoreParams {
    password: Option<String>,  // the admin password when the backup was created
}

#[derive(Serialize)]
struct BackupRestoreRes {
    /// POST the backup to /rest/rpc/{guid} (64 MiB body limit)
    upload: String,
}
// Backend: the upload continuation decrypts an encrypted backup, failing with
// IncorrectPassword before anything changes, and takes a plain .tar.gz from an
// earlier release as is. It validates the archive (`tar -tzf`), applies it
// with `sysupgrade --restore-backup`, keeps the router's own system log
// preceded by any older history the backup carried, then reboots after a
// short delay
```

---

## 16. Diagnostics

### `diagnostics.create`

```rust
// Request: {}

#[derive(Serialize)]
struct DiagnosticsCreateRes {
    /// Download the log via GET /rest/rpc/{guid}
    guid: String,
    filename: String,  // "diagnostics-startwrt-<YYYY-MM-DD>.log.gz"
}
// Backend: gzips a system summary (version, board, kernel, uptime, boot ID,
// eMMC wear), the persistent system log (`/var/log/messages.old` then
// `/var/log/messages`, or `logread` when neither exists) and the activity
// log, and registers a one-shot download continuation at /rest/rpc/{guid}
```

---

## 17. DNS Injection

### `dns.injected-list`

The DNS records permitted devices have published into the router's resolver
(see `devices.set-dns-injection` and `vpn-server.peer-set-dns-injection`).
Read-only: the device re-asserts or withdraws its own records, and the router
drops a record whose owner loses the address it published from.

```rust
// Request: {}

#[derive(Serialize)]
struct InjectedDnsRecord {
    name: String,
    /// "A", "AAAA", "CNAME", or "TXT".
    rtype: String,
    value: String,
    ttl: u32,
    /// The injecting device's address, when known.
    source: Option<String>,
    /// Owning LAN device MAC (uppercase); absent for a WireGuard peer.
    owner_mac: Option<String>,
    /// Owning inbound-VPN peer public key; absent for a LAN device.
    owner_peer: Option<String>,
    /// Display name of the owning LAN device, when one is known.
    device_name: Option<String>,
    /// Profile interface whose subnet the record was injected from.
    profile: Option<String>,
}
// Response: Vec<InjectedDnsRecord>
// Backend: the daemon's in-memory record store. Empty after a restart until
// devices re-assert.
```

## 18. Configuration Check

### `config.check`

Finds configuration, typically written by hand or in LuCI, that a page of the UI cannot
represent. The UI shows a page with findings in place of its form, with a link to LuCI. A
finding marked `notice` is shown above the form instead.

```rust
// Request: {}

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
enum ConfigView {
    // Settings, which holds the recovery tools, is never one.
    Wan, PublishedPorts, Outbound, Lan, Devices, Profiles, Ethernet, Wifi, Inbound,
}

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
enum ConfigProblem {
    Syntax,       // the file does not parse
    Value,        // a value that does not parse as the option's type
    Missing,      // a required option is absent
    Unsupported,  // a value that parses but that the page cannot show or keep
    Unnamed,      // a section without a name where the page needs one
    Absent,       // a section the page requires is absent
    Extra,        // a section beyond the one the page shows in its place
    Unmanaged,    // a value beyond the one the page manages, left as written
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ConfigFinding {
    views: Vec<ConfigView>,
    config: String,                // file name under /etc/config
    line: Option<u32>,             // one-based
    section: Option<String>,
    section_type: Option<String>,
    option: Option<String>,
    found: Option<String>,
    problem: ConfigProblem,
    notice: bool,                  // shown beside the page's settings rather than in their place
    detail: Option<String>,        // the parser's explanation, in English
}

struct ConfigCheck {
    findings: Vec<ConfigFinding>,
}
// Response: ConfigCheck
// Backend: ctrl/src/config_check.rs; reads ddns, dhcp, firewall, network, startwrt, wireless.
```

---

## 19. Adopt (package installs)

The opt-in for a StartWRT package installed on stock OpenWrt. A router where
apk lists the package, that is not a StartWRT firmware image and has not been
adopted, is in **guest mode**:
the postinst has moved LuCI to loopback :8080 (`startwrt-cli prepare`), and the
daemon serves the UI on `http://router.lan/`, proxies every other Host to LuCI,
and runs none of the boot reconcilers. In guest mode every RPC other than
`auth.*`, `setup.status`, `adopt.status`, `adopt.apply`, `system.info` and
`system.get-timezones` fails with `InvalidRequest`. Both methods require a
session (the router's root password), and a StartWRT firmware image refuses both
with `InvalidRequest`. Neither has a CLI subcommand of its own: `startwrt-cli
adopt [--dry-run] [--resolve-conflicts]` runs the same adopt in its own process,
then restarts the daemon. Guest mode keeps LuCI on plain HTTP; adoption turns on
the HTTP→HTTPS redirect. A LAN on a VLAN of `br-lan` stays there, and the Admin
profile records that VLAN's ID. When filtering starts on an unfiltered bridge,
unassigned ports keep carrying the tagged Admin VLAN without being delegated.
Correcting that record on an already adopted router preserves existing VPN
routing tables and issued peer addresses. Saved access-point ports assigned to
Admin follow the corrected tag before the migration commits it. The backhaul
migration tags Admin on its delegated ports and moves a backhaul that used the
corrected Admin tag. Other native VLANs stay put. Explicit tagged Admin Wi-Fi
passwords move with the mappings they select; default passwords and
unrelated, shared or ambiguous bindings stay unchanged. Live
netifd reloads the bindings before the corrected Admin tag is saved, without
forcing radios on. For the LuCI proxy, the package enforces uhttpd's RFC1918
filter against the original connection addresses.

### `adopt.status`

A dry run of adoption against the current `/etc/config` with every remediable
conflict resolved — so it lists exactly what `apply { resolveConflicts: true }`
would do: what it would change (remedies included), what it warns about, and
every **conflict** — a requirement the router's configuration contradicts.
Before a package install's first adopt, `changes` also lists what adopting changes beyond the
configuration edits: the firewall includes it links in, and how StartWRT then runs
the router (`backend/ctrl/src/adopt/effects.rs`). Unmanaged WAN admin access and
LAN-to-WAN forwarding conflict on both first adoption and repair. Stock WAN
forwarding requires an Admin profile that allows unrestricted access through the
WAN zone; a saved Admin profile with any other WAN policy gets its WAN rules and
routing without rewriting LAN-to-LAN permissions. The projection keeps an active
WAN blackout ahead of the profile's destination rules, and `changes` names the WAN
access it applies. Reservation names StartWRT cannot use, a DHCP event script,
forward rules that a port forward bypasses, different LAN IPv6 announcement
options and a user-owned `/etc/smartdns/smartdns.conf` are conflicts on first
adoption only.
Confirming the `smartdns` conflict saves the file with the snapshot. A first
adopt on a router whose root account has no password lists a `password`
conflict with no remedy. Nothing is written.

```rust
// Request: {}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AdoptStatusRes {
    mode: String,              // "apk" | "" (unstamped)
    adopted: bool,
    guest: bool,               // daemon is serving the opt-in screen
    current_lan: Option<Ipv4Addr>, // LAN address now (None: the `lan` interface has none / is missing)
    lan: Option<Ipv4Addr>,     // LAN address after apply; ≠ current_lan only when a remedy readdresses it
    changes: Vec<AdoptChange>, // { file, what }: a config file, or the area a change outside one touches
    warnings: Vec<String>,
    conflicts: Vec<Conflict>,
    /// A conflict has no `remedy`: `apply` refuses even with `resolveConflicts`.
    blocked: bool,
    plan: String,              // binds the preview to its UCI inputs and any SmartDNS file it would replace
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Conflict {
    file: String,        // "network" | "dhcp" | … | "password" | "smartdns"
    found: String,       // what the router has
    requirement: String, // what StartWRT needs, and why
    /// What `apply { resolveConflicts: true }` replaces it with; `None` = fix by hand.
    remedy: Option<String>,
}
```

### `adopt.apply`

The opt-in; one apply runs at a time. Asserts the requirement set
(`backend/ctrl/src/adopt/assert.rs`), links the firewall includes and reloads the
services whose config changed. Required reloads that fail leave the reload marker
in place and do not record the opt-in. An occupied include path StartWRT doesn't
own blocks adoption before configuration is written. A first adopt also brings the stock-config
snapshot taken at install up to date (every saved file but `uhttpd` and `luci`),
applies the migrations a removed install's record leaves pending (reloading
network, firewall, dnsmasq and odhcpd when any applied), establishes the Admin
profile and its DNS forwarding with checked firewall and dnsmasq reloads, and
records the opt-in (`startwrt.install.adopted`) last. Before any reload, first
adoption seeds a missing `dns_lan` lease file with compatible IPv4 leases from
the old LAN's running dnsmasq instance when its lease file is readable and the
LAN address stays the same. After the configuration is written, the first
apply's outcome goes to Activity. The daemon then runs the boot reconcilers
it skipped and leaves guest mode — `setup.status.guest`
turns false — **without restarting**, so the response arrives. A client that
loses its connection mid-apply reads the outcome from `setup.status`.

```rust
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdoptApplyReq {
    /// The user's confirmation to replace every listed conflict with its `remedy`.
    /// Without it, any conflict fails the call and nothing is written.
    #[serde(default)]
    resolve_conflicts: bool,
    /// The `plan` of the `adopt.status` preview the user confirmed.
    plan: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AdoptApplyRes {
    /// The LAN address afterwards. Differs from `status.currentLan` only when
    /// a conflict was resolved by readdressing (to 192.168.0.1/24) — the
    /// client's next request must go to the new address.
    lan: Option<Ipv4Addr>,
    changes: Vec<AdoptChange>,
    warnings: Vec<String>,
}
// Errors: InvalidRequest listing the unresolved conflicts (resolveConflicts
// false, or a conflict with no remedy); InvalidRequest when the plan apply
// computes, on every write attempt, differs from `plan` — the client previews
// again. A different preflight input invalidates the plan even if the change
// descriptions are the same. A refused preflight applies no configuration edits.
```

---

## 20. Access Points

Router **role**, the main router's **access-point registry**, adoption, and the sync payload an
access point applies. A StartWRT router can be configured as a StartWRT-AP (the role is a setting,
not a different product). An access point is thin: it routes nothing and holds nothing the main
router has not pushed. It hangs off a tagged trunk from the main router and is managed over one
WireGuard management tunnel. The trunk is the managed-switch trunk (`ethernet.set` with
`trunk: true`, §6), so an access point can sit on it directly or behind a managed switch. Adoption
and the tunnel run over the trunk's untagged backhaul VLAN. On firmware and managed-package
upgrades, the first backhaul goes on saved Delegate ports without another native VLAN.
Existing profile tags stay in place. The final backhaul step replays the prerequisites for its
install mode before advancing the migration count, even when a bench count skipped them.
Unrelated OpenWrt network and firewall sections with the reserved backhaul names are not
overwritten. The main router restores backhaul listen rules from provisioned tunnels.
Removing the backhaul clears firewall-only ends left by interrupted adoption and keeps
provisioned tunnels.

Not yet supported, planned as later additions: renaming an adopted access point (its name is
fixed at adoption; `access-point.set-ports` and the registry key off it), and trunk ports on an
access point (each of its access ports carries one profile VLAN untagged, or none).

The access point fails closed. It serves (radios up, access ports linked) only while its tunnel
has held for 10 s, the main router has announced its current generation since contact resumed,
the access point has applied it, and its firmware reads the payload format. It goes dark as soon
as its tunnel has been quiet for 45 s or the format is unreadable, and when it has stayed behind
the announced generation for 45 s. Dark is written into its UCI (every radio `disabled`, every
access port's device `enabled '0'`), and an init step before netifd writes an access point dark at
every boot, so nothing serves before the daemon has confirmed contact. The main router does not gate
the trunk: it passes every profile VLAN whether or not an access point is in contact, as it does
for a switch alone. Its 5 s liveness loop records which access points are in contact and through
which trunk port, found from the bridge FDB on the backhaul VLAN. Each end echoes the other's tunnel address every 5 s, so "quiet" means the peer is gone,
not that WireGuard's keepalive scheduling fell silent on one side. A failed serving transition is
unconfirmed: it must reconcile even when the desired state returns to its last published value.

**Config sync.** Every 5 s the main router rebuilds each access point's payload from its own
Wi-Fi settings (SSID, country, every password with the VLAN of its profile, whether each band is
on and broadcasts, and whether its Wi-Fi blackout schedule is in a window), its profiles, the
port assignments set with `access-point.set-ports`. An access point's radios keep their own band
and use automatic channel selection without DFS channels. A digest of all payloads decides whether the generation advances
(`/etc/startwrt/sync.json`), so a
change anywhere reaches every live access point within seconds with no hook in the code that
made it. A generation below one an access point applied, as after restoring a backup, advances
past it. An access point behind the current generation is pushed to over the tunnel. A push whose
request fails is confirmed by the access point's next status report if it applied the payload
anyway; otherwise it is reported as failed and retried after 30 s. An access point that is dark
reopens only once it has applied the main router's current generation. Status calls and pushes run
with the registry unlocked, so a slow access point never holds up `adopt`, `set-ports` or `unpair`.

**Tunnel API.** An adopted access point serves JSON-RPC at `http://<its tunnel address>:8720/rpc`
and answers only the main router's tunnel address. Methods: `apply` (params: a `SyncSnapshot`; refuses a
`format` newer than its firmware reads and a generation older than the applied one, treats the
same generation as done while its cached payload is valid, and records a newer generation whose settings
match that payload without rewriting anything; a payload applied while dark is written dark. A mutation
invalidates the cached payload before writing configuration and restores it after a successful reload.
An incomplete apply reports `needsSync`, accepts a full apply at the last committed generation, and
counts as behind for the serving gate), `status` (params `{ mainGeneration, mainFormat }`; returns
`TunnelStatus { generation, needsSync, tunnelLive, dark, inventory, clients, version, format, needsUpdate,
update, platform, interruptions }`, where
`clients` lists every device the access point's bridge learned on a port other than its uplink as
`{ mac, via, vlan }`. The bridge port determines the connection type. A Wi-Fi port reports its band
when known and `Wi-Fi` otherwise; an Ethernet port reports its name. The main router also reads raw
Wi-Fi port names in older reports and cached observations as `Wi-Fi`.
`format` is the newest payload format the access point reads, `update` its own firmware state
(`queued` for a replaceable order awaiting an image, `updating` if the update lock is held with
an order pending or an image in progress, `failed` on failure), `platform` its board, and `interruptions`
`{ instance, items: [{ seq, endedSecsAgo, durationSecs, cause }] }` the last 32 ended interruptions
from the current daemon and adoption. `cause` is `restart`, `softwareRestart`, `lostMainRouter`,
`notApplied` or `needsUpdate`. An adopted unit's first interval after a reboot starts at boot; after
a daemon restart it starts at daemon startup. Activity commits received reports with their cursor
and records one entry per observed `needsUpdate` episode, keyed by adoption. `needsUpdate` reports
incompatibility; `dark` reports the confirmed serving state. A failed Activity transaction leaves
its checkpoints unchanged even when the registry advances. `AccessPoint.interruptionsSeen` is the
registry's checkpoint of received interruption reports),
`release` (the main router has forgotten this access point), `update` (params `{ targetVersion, asset }`,
the image's signed registry metadata: refused unless its signatures check; the image follows as
`PUT /firmware` on the same port, is written to `/tmp`, checked against the asset's commitment and
flashed with `sysupgrade`; a failure shows in `status`. While an earlier image can still be
written or flashed, an order returns `InvalidRequest` and an image returns HTTP 409).
The access point reads its inventory
from the kernel: ports from `/sys/class/net` with link state, radios from its wireless config's
`path` resolved to a phy and the bands `iw phy` lists, so a stale `wifi-device` with no phy is
absent. The main router keeps the clients in the registry and, while that access point is in contact, the device list shows such a device as, for
example, `Wi-Fi 2.4GHz (garage)` or `Ethernet (garage)` instead of Ethernet on the main router's trunk
port. The main router answers NTP and DNS on its end of every tunnel and forwards nothing for an access
point: its firmware arrives through the tunnel `update`.

**Fleet updates.** Every payload carries `format`, the main router's `SYNC_FORMAT`. The format
advances when older firmware cannot apply a payload with the same policy. An access point told of a
newer format, by `status` or `apply`, writes `/etc/startwrt/needs-update`
(outside the sysupgrade keep list, so new firmware starts without it), refuses the payload and goes
dark with its tunnel up; the main router marks it `needsUpdate` and stops pushing to it. Older firmware
that reads the format keeps serving. `access-point.update` queues access points (`AccessPoint.update`
`{ target, state: "queued" | "updating" | "failed", message }`) and a single sequence works through
them, starting once the main router has been up 3 minutes (`stage` reports `downloading`, `sending`, `installing` and
`restarting` as it goes): a fresh turn waits up to 10 minutes for contact and a `status` reply.
The main router fetches its own version from its update source, using the access point's board and
source version from that reply. Image bytes are kept once per board and version per sequence and
checked against the selected commitment; a download fails after 60 seconds without data. The main
router sends the tunnel `update` and the image, then polls `status` until it reports that version
or newer and is serving (up to 15 minutes) before starting the next. A failure the access point
reports before rebooting marks that one failed and moves on, and unpairing one during its update
moves on too. If it restarts on an older version or fails to return to service, the sequence fails
that turn and the turns still queued in one registry write. The queue records an in-flight turn
before sending, and reconciles it after a main-router restart before starting another. An access
point that has only accepted an order can take a replacement order and image after the restart.
If the main router cannot fetch a replacement, it still checks the previous turn's outcome.
An upload attempt can outlive a failed delivery response. When the main router never started the
upload, an access point reporting its order queued, or no order, is skipped. Otherwise it keeps
the turn until the outcome is known or the return deadline expires.
The request of an update with `updateAccessPoints` is kept until the access points behind it are queued.

**Reaching an access point.** An adopted access point has no address on any profile network, and
its firewall admits only the management tunnel and adoption traffic on the backhaul. The main router
has no forwarding into the tunnel zone, so nothing but the main router itself reaches an access
point's RPC server or web interface. Admins can jump through the main router
(`ssh -J root@<main router> root@<mgmtAddress>`) using the main router's login. The AP stores its
main router's password verifier and authorized public keys. An AP disables password and key login
until it receives the login; completed release or re-adoption clears the former router's login.

**Fresh and reset routers.** A firmware image with no password yet runs the candidate listener on its WAN
port, opening UDP 8719 from link-local addresses there, so one that hears a main router joins it
instead of becoming one; its setup page says so and shows the adoption code
(`access-point.adoption.code`, answered without a session while uninitialized). Once the router
has a password it stops listening, removes that rule and announces as a main router instead; a
main router with a password removes a leftover rule when the daemon starts. A package install
runs the candidate listener only in the access point role, and in guest mode (§ 19) starts none of
the access point services.
Re-adopting a name whose entry is still in the registry and out of contact takes over that saved
configuration's port assignments; removing the entry (`access-point.unpair`) revokes it. An access point becomes a main
router again only through a factory reset: its configs have no WAN, no addresses and no DHCP.

### `access-point.get-role`

```rust
// Request: {}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RoleMarker {
    role: RouterRole,              // "main" | "accessPoint"
    mainEndpoint: Option<String>, // access point: the main router's link-local endpoint, "<addr>%<iface>"
    mainKey: Option<String>,      // access point: the main router's WireGuard public key pinned at adoption
    mainAddress: Option<String>,  // access point: the main router's address inside the management tunnel
    name: Option<String>,         // access point: the name the main router adopted it under
    uplink: Option<String>,       // access point: the port that carries the trunk
    generation: u64,              // access point: the sync generation applied last (0 = none)
}
// Response: RoleMarker  (a router with no marker reads as "main")
```

### `access-point.set-role`

```rust
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetRoleRequest { role: String } // "main" | "access-point" (case and hyphens ignored)
// Response: null
// Backend: writes /etc/startwrt/role.json (0600) with the role alone; the current role is a
//          no-op. An access point set this way waits to be adopted; adoption fills in the rest.
//          Refused (InvalidRequest): "accessPoint" on a router that has a password, and "main"
//          on an access point that was ever adopted (one with an uplink or main key on record),
//          which only a factory reset makes a main router again.
```

### `access-point.list`

```rust
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccessPoint {
    name: String,               // admin label (unique)
    publicKey: String,          // the access point's WireGuard public key (base64), pinned at adoption
    mgmtAddress: String,        // its address inside the management tunnel
    generationApplied: u64,     // config generation last acked (0 = never)
    lastSeen: i64,              // unix seconds of last contact (0 = never)
    endpoint: Option<String>,   // where its tunnel last handshaked from, as `wg` prints it
    port: Option<String>,       // the main router's trunk port its tunnel comes through, while live
    live: bool,                 // its tunnel is receiving traffic
    ports: BTreeMap<String, Option<u16>>, // access port -> profile VLAN untagged, or null for off
    inventory: Option<Inventory>,          // what it reported last
    clients: Vec<ClientInfo>,              // its devices, as it reported them last
    version: String,                       // its firmware, as it reported it last
    needsUpdate: bool,                     // it cannot read the main router's payload format; dark until updated
    dark: Option<bool>,                    // it reported its radios off and access ports cut; null before it reported
    update: Option<ApUpdate>,              // its firmware update, queued until back on the new version
    interruptionsSeen: Option<InterruptionMark>, // { instance, seq }: the last interruption its activity log records
}
struct ApUpdate { target: String, state: String, message: Option<String>, stage: Option<String> }
// state: "queued" | "updating" | "failed"; stage: "downloading" | "sending" | "installing" | "restarting"
// Downloading during recovery retains the pending turn's "updating" state.
struct ClientInfo { mac: String, via: String, vlan: Option<u16> }
struct Inventory { ports: Vec<PortInfo>, radios: Vec<RadioInfo> }
struct PortInfo { name: String, uplink: bool, link: bool }
struct RadioInfo { name: String, phy: String, bands: Vec<String> } // "2g" | "5g" | "6g"
struct AccessPointListing {
    ...AccessPoint,             // flattened
    behind: bool,               // older firmware than the main router (semver, prereleases included) or needsUpdate; what `update` accepts
    newer: bool,                // newer firmware than the main router
}
// Response: Vec<AccessPointListing>. `behind` and `newer` are computed on read, never persisted.
// Main router only (InvalidRequest on an access point). `endpoint`, `port`, `live` and
// `lastSeen` are written by the daemon's liveness loop, at most once a minute while
// nothing changes.
```

### `access-point.unpair`

```rust
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UnpairRequest { name: String }
// Response: null. Main router only (NotFound if the name is not adopted). Tells the access point
// over the tunnel that it is released (UDP 8720 at its tunnel address, 2 s wait; an access
// point that does not answer stays dark with its tunnel down), then
// removes the registry entry and the main router's end of the management tunnel (interface, peer,
// accept rule). The released
// access point drops its tunnel, its stored payload and every Wi-Fi key and profile network
// the main router pushed, keeps its base layout dark, and answers the next main router on its
// backhaul VLAN as a candidate. An adopted access point whose tunnel is down answers as a
// candidate too, with `adoptedKey`, its tunnel's public key: the main router holding that key
// does not list it, and any other main router, or this one once it has removed the entry, can
// adopt it again.
```

### `access-point.status`

```rust
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatusResponse {
    role: RouterRole,
    mainEndpoint: Option<String>,
    uplink: Option<String>,
    generation: u64,
    tunnelLive: Option<bool>,   // access point: its tunnel is receiving traffic
    dark: Option<bool>,         // access point: Wi-Fi down and access ports cut
    accessPoints: Vec<AccessPoint>,
}
// Response: StatusResponse
```

### `access-point.set-ports`

```rust
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetPortsRequest {
    name: String,
    ports: Vec<String>,  // "<port>=<vlan>" or "<port>=off"
}
// Response: null. Main router only. NotFound for an unknown name; InvalidRequest for a VLAN no
// profile carries, a port the access point has not reported, or its uplink. Replaces the
// access point's assignments; the next sync tick carries them. Deleting a profile turns its
// ports off.
```

### `access-point.update`

```rust
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateRequest {
    names: Vec<String>,  // CLI: --name, repeatable; empty = every access point behind the main router
}
// Response: Vec<String>, the names queued. Main router only. NotFound for an unknown name;
// InvalidRequest for a named access point that is not behind the main router (older firmware, or
// `needsUpdate`). One already queued or updating stays as it is; a failed one is queued again.
// Updates run one at a time to the main router's own version (Fleet updates, above).
```

### The sync payload

```rust
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SyncSnapshot {
    generation: u64,                       // monotonic; an older one is refused
    format: u32,                           // the main router's SYNC_FORMAT; a newer one than the AP reads is refused
    ssid: String,
    broadcastSeparately: bool,             // 5 GHz radios broadcast "<ssid>-5G"
    country: Option<String>,               // regulatory country; unset = world
    profiles: Vec<ProfileSpec>,            // { fullname, interface, vlanTag }
    passwords: Vec<PasswordSpec>,          // { label, key, vlanTag }
    ports: BTreeMap<String, Option<u16>>,  // access port -> profile VLAN untagged, or null for off; never a VLAN missing from profiles
    bands: BTreeMap<String, BandPolicy>,   // "2g" | "5g" | "6g" -> { enabled, hidden }; an absent band stays off
    blackout: bool,                        // the main router's Wi-Fi blackout is in a window: every radio off
    raGrants: Vec<RaGrant>,                // { vlan, mac }: exemptions from router-advertisement filtering on the named VLAN
    login: Option<AdminLogin>,             // { rootHash, sshKeys }; absent disables password and key login
    zonename: Option<String>,              // the main router's IANA time zone ("UTC" when unset)
}
// Built by the main router and pushed through the tunnel API's `apply`; not a public RPC. The
// access point caches the network settings and zone (/etc/startwrt/ap-payload.json, 0600, kept across sysupgrade) and
// rewrites network (the uplink tagged on every profile VLAN and untagged on the backhaul VLAN,
// an address-less interface per profile, access ports), wireless (SSID, per-password dynamic
// VLAN, wifi-vlan per profile, radios in the payload's country, each band's radios on and
// broadcasting as the payload says) and firewall (no LAN or WAN zone), then reloads network,
// firewall, dnsmasq and wifi. While dark it writes the same with every radio disabled and every
// access port's device disabled; resuming writes the stored payload back. A port assigned no
// profile stays disabled. `login` replaces root's hash in /etc/shadow and the keys in
// /etc/dropbear/authorized_keys; `zonename` sets the runtime zone. Failures are not acknowledged.
// Neither setting alone rewrites network or Wi-Fi.
```

Format 4 identifies Admin by the profile bound to `lan`, not a fixed VLAN. The default Wi-Fi
password follows that profile's tag. Format 3 requires applying the admin login and time zone.
Format 2 scopes router-advertisement grants to a profile VLAN. The AP renders its guard from
committed settings after restart; legacy MAC-only grants do not exempt any VLAN.

### `access-point.adoption.candidates`

```rust
// Params: none. Main router only.
// Response:
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Candidate {
    address: String,        // link-local address with interface, e.g. "fe80::1%br-lan.4094"
    interface: String,
    accessPointKey: String,   // the candidate's WireGuard public key (base64), as it presents it
    version: String,
    hasSticker: bool,       // true: the secret is its sticker Wi-Fi password; false: a code
    model: String,          // its board model, e.g. "spacemit k1-x deb1 board"; "" if unknown
    lanMac: String,         // its first wired LAN port's MAC address, uppercase; "" if unknown
    lastSeenSecs: u64,
}
// Vec<Candidate>. Routers waiting to be adopted that answered the main router's link-local
// announcement from UDP 8719 on the backhaul VLAN of a trunk port within the last 30 s, at most
// 32 at once. `model` and `lanMac` are
// what each router reports, unverified, to tell two waiting routers apart.
```

### `access-point.adoption.adopt`

```rust
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdoptParams {
    address: String,                     // as `candidates` lists it
    name: String,                        // registry name: 1 to 11 lowercase letters, digits and
                                         // dashes; an existing entry of that name is replaced
                                         // unless its access point is in contact
    secret: String,                      // sticker Wi-Fi password, or the code its page shows
}
// Response:
struct AdoptResponse { name: String, accessPointKey: String, interface: String } // "ap_<name>", dashes as underscores
// Main router only. Runs the adoption exchange with the candidate over link-local UDP 8719:
// hello -> offer -> confirm -> accept -> done. The offer carries the candidate's key and
// challenge and no proof. The main router proves first, in confirm: a keyed hash under the
// secret over both challenges, both WireGuard keys and the tunnel it dictates. The candidate
// answers accept, its own proof over the same, only once that verifies. The main router then
// records the access point and provisions its end of the management tunnel (listening on the
// backhaul zone, answering NTP), and only after that sends done; the candidate switches on done,
// so a failure on the main router's side leaves it a candidate rather than adopted by a main
// router that has no record of it. A host posing as a main router therefore gets nothing
// derived from the secret, and each wrong guess costs it a candidate attempt; a host posing as a
// candidate sees the main router's proof only when the admin picks it and types a secret. Both
// proofs cross the wire, so whoever records a real adoption can test guesses against them
// offline: the exchange is as strong as the secret.
// The main router needs readable Wi-Fi settings with a configured radio and country. Adoption
// returns InvalidRequest if the radio or country is absent; read errors abort before the exchange.
// The tunnel takes the lowest free 10.42.<n>.0/24 (main router .1, access point .2)
// that no profile, LAN, tunnel or WAN network overlaps, and the first listen port from 51900 no
// WireGuard interface or inbound VPN server holds; re-adopting a name already in the registry
// keeps that tunnel's addresses and port. A failure provisioning the tunnel leaves the registry
// as it was. The access point puts its uplink into its bridge, drops its
// WAN and LAN addressing, and dials the main router through the backhaul VLAN while listening on
// UDP 51899 for the main router's own handshakes, with its default route, resolver and time source
// inside the tunnel. A released access point is adopted again the same way, on its backhaul.
// Errors: InvalidRequest (a name outside the rule or a conflicting firewall section),
// InterfaceNameConflict (the tunnel name is already in use by another network), Duplicate (the
// name's access point is in contact or the candidate's key is already adopted),
// IncorrectPassword ("Wrong adoption code. 4 attempts left.", or "Wrong sticker Wi-Fi password. …"),
// RateLimited (5 failures -> 60 s cooldown,
// on either side; the fifth failure's message also says the secret was wrong), Timeout (no answer in 5 s).
```

### `access-point.adoption.code`

```rust
// Params: none.
// Response:
struct CodeResponse {
    waiting: bool,        // this router is listening for a main router on its uplink port
    hasSticker: bool,     // the sticker Wi-Fi password is the secret; no code is shown
    code: Option<String>, // 16-character adoption code for a board with no readable sticker password;
                          // retained through re-adoption and upgrades until factory reset
    heardMain: bool,      // a main router announced itself on that port
    link: bool,           // a cable with a link is in that port
    internet: bool,       // the router has a default route
}
// What a fresh or reset router's setup page shows. Answered without a session;
// `waiting` is false once the router has a password or has been adopted.
```

---

## HTTP Routes

Every RPC method above uses JSON-RPC 2.0 through **`/rpc/v2`** for keyed browser/CLI sessions, or **`POST /rpc/v1`** for anonymous and compatibility callers.
The daemon (`backend/ctrl/src/bins/daemon.rs`) also serves:

| Route                                              | Method                                  | Auth                                                                                                                                     | Purpose                                                                                                                |
| -------------------------------------------------- | --------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------- |
| `/rpc/v2`                                          | WebSocket GET / HTTP/2 extended CONNECT | Signed-DH admission + live authorization (see § 1)                                                                                       | Encrypted JSON-RPC for keyed browser and CLI calls                                                                     |
| `/rpc/v1`                                          | POST                                    | Request signature or local token (see § 1)                                                                                               | JSON-RPC 2.0 compatibility/anonymous endpoint                                                                          |
| `/rest/rpc/{guid}`                                 | GET/POST                                | GUID capability (one-shot)                                                                                                               | RPC continuation: binary download (backup, diagnostics) / upload (restore); 64 MiB body limit                          |
| `/rpc/v2/{guid}`                                   | WebSocket                               | Single-use GUID capability + fresh signed-DH hello for that GUID from any identity valid for the server's names; no clock or nonce check | Encrypted legacy streaming: update progress (`system.update`), live logs (`system.logs-follow`)                        |
| `/ws/rpc/{guid}`                                   | WebSocket                               | Same single-use GUID capability                                                                                                          | Plaintext legacy streaming                                                                                             |
| `/api/setup/flash`                                 | POST                                    | None (setup wizard)                                                                                                                      | Streams NDJSON `SetupEvent` progress while flashing the eMMC; one flash at a time                                      |
| `/static/local-root-ca.crt`                        | GET                                     | None                                                                                                                                     | Root CA certificate download                                                                                           |
| `/static/local-root-ca.mobileconfig`               | GET                                     | None                                                                                                                                     | Root CA as an Apple configuration profile                                                                              |
| `/cgi-bin/*`, `/luci-static/*`, `/ubus`, `/ubus/*` | any                                     | LuCI's own; HTTPS only, except in guest mode (§ 19)                                                                                      | Reverse proxy to uhttpd (LuCI) on localhost:8080; `/luci` redirects to `/cgi-bin/luci`                                 |
| everything else                                    | any                                     | None                                                                                                                                     | Embedded web UI. In guest mode (§ 19) only for Host `router.lan`; every other Host is proxied to LuCI at the same path |

---

## Endpoint Summary

| RPC Method                          | Category        | Notes                       |
| ----------------------------------- | --------------- | --------------------------- |
| `auth.login`                        | Auth            | Rate-limited                |
| `auth.logout`                       | Auth            |                             |
| `auth.key.add`                      | Auth            |                             |
| `auth.key.list`                     | Auth            |                             |
| `auth.key.remove`                   | Auth            |                             |
| `auth.verify-password`              | Auth            |                             |
| `auth.set-password`                 | Auth            |                             |
| `auth.check-initialized`            | Auth            | No auth                     |
| `auth.set-initial-password`         | Auth            | No auth                     |
| `system.info`                       | System          | No auth                     |
| `system.newer-versions`             | System          | No auth                     |
| `system.update`                     | System          |                             |
| `system.restart`                    | System          |                             |
| `system.factory-reset`              | System          |                             |
| `system.set-preferences`            | System          |                             |
| `system.apply-remote-access`        | System          | Internal, hotplug           |
| `system.set-timezone`               | System          |                             |
| `system.get-timezones`              | System          | No auth                     |
| `system.logs`                       | System          |                             |
| `system.logs-follow`                | System          |                             |
| `setup.status`                      | Setup           | No auth                     |
| `setup.flash`                       | Setup           | Public typed stream         |
| `setup.get-pubkey`                  | Setup           | No auth                     |
| `wan.ipv4-get`                      | WAN             |                             |
| `wan.ipv4-set`                      | WAN             |                             |
| `wan.ipv6-get`                      | WAN             |                             |
| `wan.ipv6-set`                      | WAN             |                             |
| `wan.mac-get`                       | WAN             |                             |
| `wan.mac-set`                       | WAN             |                             |
| `wan.dns-get`                       | WAN             |                             |
| `wan.dns-set`                       | WAN             |                             |
| `wan.ddns-get`                      | WAN             |                             |
| `wan.ddns-set`                      | WAN             |                             |
| `lan.ipv4-get`                      | LAN             |                             |
| `lan.ipv4-set`                      | LAN             |                             |
| `lan.ipv6-get`                      | LAN             |                             |
| `lan.ipv6-set`                      | LAN             |                             |
| `ethernet.get`                      | Ethernet        |                             |
| `ethernet.set`                      | Ethernet        |                             |
| `ethernet.remove-usb-port`          | Ethernet        |                             |
| `ethernet.edit`                     | Ethernet        | CLI editor                  |
| `devices.list`                      | Devices         |                             |
| `devices.update`                    | Devices         |                             |
| `devices.set-auto-forward`          | Devices         |                             |
| `devices.set-dns-injection`         | Devices         |                             |
| `devices.set-router-advertisements` | Devices         |                             |
| `devices.forget`                    | Devices         |                             |
| `devices.data-usage`                | Devices         |                             |
| `published-ports.list`              | Published Ports |                             |
| `published-ports.set`               | Published Ports |                             |
| `published-ports.auto-list`         | Published Ports | Automatic PCP/UPnP forwards |
| `published-ports.reconcile`         | Published Ports | Internal, hotplug           |
| `published-ports.wan-changed`       | Published Ports | Internal, hotplug           |
| `published-ports.sync-hairpin`      | Published Ports | Internal, WAN-schedule cron |
| `vpn-client.list`                   | Outbound VPN    |                             |
| `vpn-client.create`                 | Outbound VPN    |                             |
| `vpn-client.update`                 | Outbound VPN    |                             |
| `vpn-client.delete`                 | Outbound VPN    |                             |
| `vpn-client.set-enabled`            | Outbound VPN    |                             |
| `vpn-server.list`                   | Inbound VPN     |                             |
| `vpn-server.set`                    | Inbound VPN     |                             |
| `vpn-server.delete`                 | Inbound VPN     |                             |
| `vpn-server.peer-add`               | Inbound VPN     |                             |
| `vpn-server.peer-delete`            | Inbound VPN     |                             |
| `vpn-server.peer-rename`            | Inbound VPN     |                             |
| `vpn-server.peer-set-dns-injection` | Inbound VPN     |                             |
| `wifi.get`                          | WiFi            |                             |
| `wifi.set`                          | WiFi            |                             |
| `wifi.edit`                         | WiFi            | CLI editor                  |
| `wifi.blackout-get`                 | WiFi            |                             |
| `wifi.blackout-set`                 | WiFi            |                             |
| `wifi.blackout-apply`               | WiFi            | Internal, blackout cron     |
| `wifi.generate-password`            | WiFi            |                             |
| `wifi.regulatory`                   | WiFi            |                             |
| `profiles.list`                     | Profiles        |                             |
| `profiles.get`                      | Profiles        |                             |
| `profiles.create`                   | Profiles        |                             |
| `profiles.set`                      | Profiles        |                             |
| `profiles.delete`                   | Profiles        |                             |
| `profiles.edit`                     | Profiles        | CLI editor                  |
| `profiles.schedule-get`             | Profiles        |                             |
| `profiles.schedule-set`             | Profiles        |                             |
| `ssh-keys.list`                     | SSH Keys        |                             |
| `ssh-keys.add`                      | SSH Keys        |                             |
| `ssh-keys.delete`                   | SSH Keys        |                             |
| `activity.list`                     | Activity        |                             |
| `activity.delete`                   | Activity        |                             |
| `activity.clear`                    | Activity        |                             |
| `backup.create`                     | Backup          |                             |
| `backup.restore`                    | Backup          |                             |
| `diagnostics.create`                | Diagnostics     |                             |
| `dns.injected-list`                 | DNS Injection   |                             |
| `config.check`                      | Config Check    |                             |
| `adopt.status`                      | Adopt           | Dry run                     |
| `adopt.apply`                       | Adopt           | The opt-in                  |
| `access-point.get-role`             | Access Points   |                             |
| `access-point.set-role`             | Access Points   |                             |
| `access-point.status`               | Access Points   |                             |
| `access-point.list`                 | Access Points   | Main router only            |
| `access-point.set-ports`            | Access Points   | Main router only            |
| `access-point.unpair`               | Access Points   | Main router only            |
| `access-point.update`               | Access Points   | Main router only            |
| `access-point.adoption.candidates`  | Access Points   | Main router only            |
| `access-point.adoption.adopt`       | Access Points   | Main router only            |
| `access-point.adoption.code`        | Access Points   | No auth while uninitialized |

**Totals:** 97 RPC methods across 20 categories, plus the HTTP/WebSocket routes
table above and the deprecated generic endpoints below.

---

## Deprecated Endpoints

The following generic endpoints should be removed from the frontend once all smart endpoints are implemented:

| Endpoint   | Replaced by                                                                       |
| ---------- | --------------------------------------------------------------------------------- |
| `uci.get`  | All `*.get` endpoints above                                                       |
| `uci.set`  | All `*.set` endpoints above                                                       |
| `uci.edit` | The `*.edit` CLI editors above (editor over `uci.get` + `uci.set`)                |
| `exec`     | Absorbed into smart endpoints internally                                          |
| `file.get` | `ssh-keys.list`                                                                   |
| `file.set` | `ssh-keys.add`, `ssh-keys.delete`                                                 |
| `dir.get`  | Absorbed into smart endpoints internally (directory stat/listing; CLI/debug only) |
