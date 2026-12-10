import {
  AbstractControl,
  NonNullableFormBuilder,
  ValidationErrors,
  ValidatorFn,
  Validators,
} from '@angular/forms'
import { TranslatedErrors } from 'src/app/i18n/validation-errors'
import { FormRawValue } from 'src/app/services/form.service'
import { OutboundVpn } from 'src/app/services/api/api.service'
import { dnsListForm } from 'src/app/utils/dns'
import { CustomValidators, isValidIpv4 } from 'src/app/utils/validators'

export const OUTBOUND_VALIDATION_ERRORS = {
  required: 'Required',
  invalidExtension: 'Please upload a .conf file',
  duplicateName: 'A VPN with this label already exists',
  interfaceNameLength: 'Label is too long (max ~12 characters)',
  min: 'MTU must be at least 1280',
  max: 'MTU must be at most 1500',
  notWireguard: 'This doesn’t look like a WireGuard config',
  looksLikeOpenvpn: 'OpenVPN configs aren’t supported — only WireGuard',
} satisfies TranslatedErrors

/** The address entries of a WireGuard .conf's `DNS =` line. */
export function configDnsServers(config: string): string[] {
  const line = /^[ \t]*DNS[ \t]*=(.*)$/im.exec(config)?.[1] ?? ''
  return line
    .split(',')
    .map(s => s.trim())
    .filter(entry => isValidIpv4(entry) || entry.includes(':'))
}

/** Whether a WireGuard .conf's `Address =` lines give the tunnel an IPv4 address. */
export function configHasIpv4(config: string): boolean {
  return [...config.matchAll(/^[ \t]*Address[ \t]*=(.*)$/gim)]
    .flatMap(([, line]) => line!.split(','))
    .some(entry => isValidIpv4(entry.trim().split('/')[0]!))
}

/** Whether a WireGuard .conf's `Address =` lines give the tunnel an IPv6 address. */
export function configHasIpv6(config: string): boolean {
  return [...config.matchAll(/^[ \t]*Address[ \t]*=(.*)$/gim)]
    .flatMap(([, line]) => line!.split(','))
    .some(entry => entry.includes(':'))
}

/** The entries of every `AllowedIPs =` line in a WireGuard .conf. */
export function configAllowedIps(config: string): string[] {
  return [...config.matchAll(/^[ \t]*AllowedIPs[ \t]*=(.*)$/gim)]
    .flatMap(([, line]) => line!.split(','))
    .map(entry => entry.trim())
    .filter(Boolean)
}

/** The ranges that send every address of the tunnel's families through it. */
export function allTraffic(ipv4: boolean, ipv6: boolean): string[] {
  return [...(ipv4 ? ['0.0.0.0/0'] : []), ...(ipv6 ? ['::/0'] : [])]
}

/** Whether `allowed` leaves out part of the address space of a family that the tunnel has. */
export function restrictsTraffic(
  allowed: string[],
  ipv4: boolean,
  ipv6: boolean,
): boolean {
  return (ipv4 && !coversAll(allowed, 32)) || (ipv6 && !coversAll(allowed, 128))
}

/** The config with every `AllowedIPs =` line set to `ranges`. */
export function withAllowedIps(config: string, ranges: string[]): string {
  return config.replace(
    /^([ \t]*AllowedIPs[ \t]*=).*$/gim,
    `$1 ${ranges.join(', ')}`,
  )
}

function coversAll(entries: string[], bits: 32 | 128): boolean {
  const ranges = entries
    .map(entry => range(entry, bits))
    .filter((r): r is [bigint, bigint] => !!r)
    .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
  let next = 0n
  for (const [start, end] of ranges) {
    if (start > next) return false
    if (end + 1n > next) next = end + 1n
  }
  return next === 1n << BigInt(bits)
}

/** The first and last address of a CIDR range of the given family, or null. */
function range(entry: string, bits: 32 | 128): [bigint, bigint] | null {
  const [address = '', prefixText] = entry.split('/')
  const value = bits === 32 ? ipv4Value(address) : ipv6Value(address)
  const prefix = prefixText === undefined ? bits : Number(prefixText)
  if (
    value === null ||
    !Number.isInteger(prefix) ||
    prefix < 0 ||
    prefix > bits
  )
    return null
  const size = 1n << BigInt(bits - prefix)
  const start = value - (value % size)
  return [start, start + size - 1n]
}

function ipv4Value(address: string): bigint | null {
  if (!isValidIpv4(address)) return null
  return address
    .split('.')
    .reduce((value, octet) => (value << 8n) + BigInt(octet), 0n)
}

function ipv6Value(address: string): bigint | null {
  if (!address.includes(':')) return null
  const [head = '', tail, extra] = address.split('::')
  if (extra !== undefined) return null
  const groups = (part: string) => (part ? part.split(':') : [])
  const left = groups(head)
  const right = tail === undefined ? [] : groups(tail)
  const missing = 8 - left.length - right.length
  if (missing < 0 || (tail === undefined && missing !== 0)) return null
  const all = [...left, ...Array(missing).fill('0'), ...right]
  if (!all.every(g => /^[0-9a-f]{1,4}$/i.test(g))) return null
  return all.reduce((value, g) => (value << 16n) + BigInt(`0x${g}`), 0n)
}

export function fileExtensionValidator(
  allowedExtensions: string[],
): (control: AbstractControl) => ValidationErrors | null {
  return (control: AbstractControl): ValidationErrors | null => {
    const file = control.value as File | null
    if (!file) return null

    const extension = file.name.split('.').pop()?.toLowerCase()
    if (!extension || !allowedExtensions.includes(extension)) {
      return { invalidExtension: { allowed: allowedExtensions.join(', ') } }
    }
    return null
  }
}

/**
 * Checks that the text is a WireGuard config, an INI file with `[Interface]` and `[Peer]`
 * headers. The backend's `parse_wireguard_config` remains the authoritative gate.
 */
const wireguardConfig: ValidatorFn = ({ value }) => {
  const text = value as string
  if (!text.trim()) return null
  const hasInterface = /^[ \t]*\[interface\][ \t\r]*$/im.test(text)
  const hasPeer = /^[ \t]*\[peer\][ \t\r]*$/im.test(text)
  if (hasInterface && hasPeer) return null
  // OpenVPN directives, which no WireGuard config uses.
  const openvpnMarkers = [
    /^[ \t]*client[ \t\r]*$/im,
    /^[ \t]*dev[ \t]+(tun|tap)/im,
    /^[ \t]*remote[ \t]+\S/im,
    /^[ \t]*proto[ \t]+(udp|tcp)/im,
    /^[ \t]*auth-user-pass/im,
    /^[ \t]*cipher[ \t]/im,
    /<ca>|<cert>|<key>|<tls-auth>|<tls-crypt>/i,
  ]
  return openvpnMarkers.some(r => r.test(text))
    ? { looksLikeOpenvpn: true }
    : { notWireguard: true }
}

const labelValidators = (existingLabels: string[]) => [
  Validators.required,
  CustomValidators.duplicateName(existingLabels),
  CustomValidators.interfaceNameLength('wg_', 15),
]

export function getOutboundVpnForm(
  builder: NonNullableFormBuilder,
  existingLabels: string[],
) {
  return builder.group({
    label: builder.control('', labelValidators(existingLabels)),
    target: builder.control('Internet', [Validators.required]),
    // Optional. null = inherit the kernel default. Bounds mirror the backend
    // (1280 is the IPv6-safe floor for flaky/obfuscated tunnels).
    mtu: builder.control<number | null>(null, [
      Validators.min(1280),
      Validators.max(1500),
    ]),
    dns: dnsListForm(builder, 'custom'),
  })
}

export function getAddOutboundVpnForm(
  builder: NonNullableFormBuilder,
  existingLabels: string[],
) {
  return builder.group({
    label: builder.control('', labelValidators(existingLabels)),
    config: builder.control('', [Validators.required, wireguardConfig]),
    target: builder.control('Internet', [Validators.required]),
    dns: dnsListForm(builder, 'custom'),
  })
}

export interface AddClientDialogData {
  targets: string[]
  existingLabels: string[]
}

export type OutboundVpnForm = FormRawValue<
  ReturnType<typeof getOutboundVpnForm>
>
export type AddOutboundVpnForm = FormRawValue<
  ReturnType<typeof getAddOutboundVpnForm>
>

/**
 * Compute which VPN labels are safe targets for a given VPN.
 * A target T is unsafe if it is disabled, or if following T's chain eventually
 * reaches selfLabel (cycle). A disabled target's interface is never registered
 * with netifd, so the chain route through it is dropped and this VPN's traffic
 * silently falls back to the WAN — one hop where the user asked for two.
 * Note the cycle walk still traverses the full unfiltered graph.
 */
export function getSafeTargets(
  selfLabel: string,
  allVpns: OutboundVpn[],
): string[] {
  return [
    'Internet',
    ...allVpns
      .filter(v => v.label !== selfLabel)
      .filter(v => v.enabled)
      .filter(v => {
        const visited = new Set<string>([selfLabel])
        let current: OutboundVpn | undefined = v
        while (current && current.target !== 'Internet') {
          if (visited.has(current.target)) return false
          visited.add(current.target)
          current = allVpns.find(x => x.label === current!.target)
        }
        return true
      })
      .map(v => v.label),
  ]
}

/** The VPN, then each VPN that it connects via. Stops at a cycle. */
export function buildChain(vpnLabel: string, allVpns: OutboundVpn[]): string[] {
  const chain = [vpnLabel]
  let current = allVpns.find(v => v.label === vpnLabel)
  while (
    current &&
    current.target !== 'Internet' &&
    !chain.includes(current.target)
  ) {
    chain.push(current.target)
    current = allVpns.find(v => v.label === current!.target)
  }
  return chain
}
