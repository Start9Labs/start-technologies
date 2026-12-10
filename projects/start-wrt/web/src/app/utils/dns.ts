import { NonNullableFormBuilder, ValidatorFn, Validators } from '@angular/forms'
import { i18nKey } from 'src/app/i18n/i18n.providers'
import { TranslatedErrors } from 'src/app/i18n/validation-errors'
import {
  DnsDnssec,
  DnsList,
  DnsListServer,
  DnsMethod,
  DnsRelayMode,
  DnsTransport,
} from 'src/app/services/api/api.service'
import { CLOUDFLARE_DNS } from 'src/app/utils/dns-presets'
import { CustomValidators } from 'src/app/utils/validators'

export const INHERIT_MODES: Record<'inherit' | 'custom', i18nKey> = {
  inherit: 'Inherit from system',
  custom: 'Custom',
}

export const DNS_METHODS: Record<DnsMethod, i18nKey> = {
  fastest: 'Fastest',
  in_order: 'In order',
  random: 'Random',
}

export const DNS_DNSSEC_MODES: Record<DnsDnssec, i18nKey> = {
  off: "Don't check",
  check: "Check, don't block",
  enforce: 'Enforce',
}

export const DNS_TRANSPORTS: Record<DnsTransport, i18nKey> = {
  plain: 'Plain',
  tls: 'DoT',
  https: 'DoH',
  dnscrypt: 'DNSCrypt',
}

export const DNS_RELAY_MODES: Record<DnsRelayMode, i18nKey> = {
  off: 'Off',
  automatic: 'Automatic',
  chosen: 'Chosen',
}

export const DNS_VALIDATION_ERRORS: TranslatedErrors = {
  required: 'Required',
  ip: 'Enter a valid IP address',
  min: 'Must be at least 100',
  max: 'Must be at most 60000',
  path: 'Must start with /',
  noServer: 'Enable at least one server',
  stamp: 'Enter a valid DNSCrypt stamp',
  relays: 'Choose at least one relay',
}

/** The host of an `address:port`, without IPv6 brackets. */
export function hostOf(address: string): string {
  return address.startsWith('[')
    ? address.slice(1, address.indexOf(']'))
    : address.split(':')[0]!
}

/** The host of a DNSCrypt server stamp, or null for anything else. */
export function dnscryptHost(stamp: string): string | null {
  if (!stamp.startsWith('sdns://')) return null
  try {
    const base64 = stamp.slice(7).replace(/-/g, '+').replace(/_/g, '/')
    const bytes = Uint8Array.from(atob(base64), c => c.charCodeAt(0))
    const length = bytes[9] ?? 0
    if (bytes[0] !== 0x01 || bytes.length < 10 + length) return null
    return (
      hostOf(new TextDecoder().decode(bytes.slice(10, 10 + length))) || null
    )
  } catch {
    return null
  }
}

const stamp: ValidatorFn = control =>
  control.parent?.value.transport !== 'dnscrypt' || dnscryptHost(control.value)
    ? null
    : { stamp: true }

const relays: ValidatorFn = control =>
  control.parent?.value.transport !== 'dnscrypt' ||
  control.parent?.value.relayMode !== 'chosen' ||
  control.value.length
    ? null
    : { relays: true }

const path: ValidatorFn = ({ value }) =>
  !value || /^\/\S*$/.test(value) ? null : { path: true }

const enabledServer: ValidatorFn = control =>
  control.parent?.value.mode !== 'custom' ||
  control.value.some((s: DnsListServer) => s.enabled)
    ? null
    : { noServer: true }

export function serverForm(
  builder: NonNullableFormBuilder,
  server: DnsListServer,
) {
  return builder.group({
    transport: [server.transport],
    address: [
      server.address,
      [Validators.required, CustomValidators.ipv4OrIpv6()],
    ],
    name: [server.name ?? ''],
    path: [server.path ?? '', path],
    stamp: [server.stamp ?? '', stamp],
    relayMode: [server.relayMode],
    relays: [server.relays, relays],
    timeoutMs: [
      server.timeoutMs,
      [Validators.required, Validators.min(100), Validators.max(60000)],
    ],
    enabled: [server.enabled],
  })
}

export type ServerForm = ReturnType<typeof serverForm>

/** A list's form. Its servers are used while `mode` is `custom`. */
export function dnsListForm<M extends string>(
  builder: NonNullableFormBuilder,
  mode: M,
) {
  return builder.group({
    mode: builder.control<M | 'custom'>(mode),
    method: ['fastest' as DnsMethod],
    dnssec: ['off' as DnsDnssec],
    servers: builder.array<ServerForm>([], enabledServer),
  })
}

export type DnsListForm<M extends string = string> = ReturnType<
  typeof dnsListForm<M>
>

/** Fills a list's form, with `custom` as its mode when the list is on. */
export function fillDnsList<M extends string>(
  builder: NonNullableFormBuilder,
  form: DnsListForm<M>,
  { enabled, method, dnssec, servers }: DnsList,
  off: M,
) {
  form.controls.servers.clear()
  servers.forEach(s => form.controls.servers.push(serverForm(builder, s)))
  form.reset({ mode: enabled ? 'custom' : off, method, dnssec })
}

/** Cloudflare's 1.1.1.1 over DoT, or its IPv6 address for a tunnel without IPv4. */
export function tunnelDefault(ipv4: boolean): DnsListServer {
  const [{ address, name }] =
    CLOUDFLARE_DNS.endpoints.tls[ipv4 ? 'ipv4' : 'ipv6']
  return {
    transport: 'tls',
    address,
    name: name ?? null,
    path: null,
    stamp: null,
    relayMode: 'off',
    relays: [],
    timeoutMs: 3000,
    enabled: true,
  }
}

/** A VPN's list: the given servers, or the tunnel's default when there are none. */
export function tunnelList(servers: DnsListServer[], ipv4: boolean): DnsList {
  return {
    enabled: true,
    method: 'fastest',
    dnssec: 'off',
    servers: servers.length ? servers : [tunnelDefault(ipv4)],
  }
}

/** Plain servers on the given addresses, as a WireGuard config's `DNS =` line names them. */
export function plainServers(addresses: string[]): DnsListServer[] {
  return addresses.map(address => ({
    transport: 'plain',
    address,
    name: null,
    path: null,
    stamp: null,
    relayMode: 'off',
    relays: [],
    timeoutMs: 2000,
    enabled: true,
  }))
}

export function toDnsList(
  value: ReturnType<DnsListForm['getRawValue']>,
): DnsList {
  return {
    enabled: value.mode === 'custom',
    method: value.method,
    dnssec: value.dnssec,
    servers: value.servers.map(s => ({
      ...s,
      address:
        (s.transport === 'dnscrypt' && dnscryptHost(s.stamp)) ||
        s.address.trim(),
      name: ['tls', 'https'].includes(s.transport)
        ? s.name.trim() || null
        : null,
      path: s.transport === 'https' ? s.path.trim() || null : null,
      stamp: s.transport === 'dnscrypt' ? s.stamp.trim() : null,
      relayMode: s.transport === 'dnscrypt' ? s.relayMode : 'off',
      relays:
        s.transport === 'dnscrypt' && s.relayMode === 'chosen' ? s.relays : [],
    })),
  }
}
