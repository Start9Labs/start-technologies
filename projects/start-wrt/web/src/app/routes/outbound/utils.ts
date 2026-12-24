import {
  AbstractControl,
  AsyncValidatorFn,
  NonNullableFormBuilder,
  ValidationErrors,
  Validators,
} from '@angular/forms'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import { fill } from 'src/app/i18n/validation-errors'
import { FormRawValue } from 'src/app/services/form.service'
import { OutboundVpn } from 'src/app/services/api/api.service'
import { CustomValidators, isValidIpv4 } from 'src/app/utils/validators'

export const OUTBOUND_VALIDATION_ERRORS = {
  required: 'Required',
  invalidExtension: 'Please upload a .conf file',
  duplicateName: 'A VPN with this label already exists',
  interfaceNameLength: 'Label is too long (max ~12 characters)',
  min: 'MTU must be at least 1280',
  max: 'MTU must be at most 1500',
  notWireguard: 'This doesn’t look like a WireGuard .conf file',
  looksLikeOpenvpn: 'OpenVPN configs aren’t supported — only WireGuard',
  dnsList: 'Enter IP addresses separated by commas',
}

/** Splits a comma-separated DNS server field. */
export function parseDnsList(value: string): string[] {
  return value
    .split(',')
    .map(s => s.trim())
    .filter(Boolean)
}

function dnsListValidator(control: AbstractControl): ValidationErrors | null {
  const invalid = parseDnsList(control.value || '').some(
    ip =>
      CustomValidators.ipv4OrIpv6()({ value: ip } as AbstractControl) !== null,
  )
  return invalid ? { dnsList: true } : null
}

/** The address entries of a WireGuard .conf's `DNS =` line. */
export function configDnsServers(config: string): string[] {
  const line = /^[ \t]*DNS[ \t]*=(.*)$/im.exec(config)?.[1] ?? ''
  return parseDnsList(line).filter(
    entry => isValidIpv4(entry) || entry.includes(':'),
  )
}

function fileExtensionValidator(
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
 * Async validator that reads the dropped file and confirms it's a WireGuard
 * config. Gives the user instant feedback before submit; the backend
 * (`parse_wireguard_config`) remains the authoritative gate. A WireGuard .conf
 * is an INI file with `[Interface]` + `[Peer]` headers — OpenVPN has neither.
 */
function wireguardConfigValidator(): AsyncValidatorFn {
  return async (control: AbstractControl): Promise<ValidationErrors | null> => {
    const file = control.value as File | null
    if (!file) return null

    let text: string
    try {
      text = await file.text()
    } catch {
      // Unreadable file — defer to the backend rather than block on a guess.
      return null
    }

    const hasInterface = /^[ \t]*\[interface\][ \t\r]*$/im.test(text)
    const hasPeer = /^[ \t]*\[peer\][ \t\r]*$/im.test(text)
    if (hasInterface && hasPeer) return null

    // Distinguish OpenVPN (common mistake) for a more helpful message. These
    // directives don't collide with any WireGuard .conf key.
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
    dns: builder.control('', [dnsListValidator]),
  })
}

export function getAddOutboundVpnForm(
  builder: NonNullableFormBuilder,
  existingLabels: string[],
) {
  return builder.group({
    label: builder.control('', labelValidators(existingLabels)),
    config: builder.control<File | null>(null, {
      validators: [Validators.required, fileExtensionValidator(['conf'])],
      asyncValidators: [wireguardConfigValidator()],
    }),
    target: builder.control('Internet', [Validators.required]),
    dns: builder.control('', [dnsListValidator]),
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

/** What must change before a VPN can be disabled or deleted, if anything. */
export function removalBlocker(
  vpn: OutboundVpn,
  allVpns: readonly OutboundVpn[],
  i18n: i18nPipe,
): string | null {
  const dependents = allVpns
    .filter(({ target }) => target === vpn.label)
    .map(({ label }) => label)
  if (dependents.length) {
    return fill(
      i18n.transform(
        'In use: first change {vpns} to connect via something else.',
      ),
      { vpns: dependents.join(', ') },
    )
  }
  const users = vpnUsers(vpn, i18n)
  return users.length
    ? fill(
        i18n.transform('In use: first select another gateway for {users}.'),
        { users: users.join(', ') },
      )
    : null
}

/** The router and the profiles whose traffic a VPN carries. */
export function vpnUsers(vpn: OutboundVpn, i18n: i18nPipe): string[] {
  return [
    ...(vpn.used_by_router ? [i18n.transform('Router')] : []),
    ...vpn.used_by,
  ]
}
