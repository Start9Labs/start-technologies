import { NonNullableFormBuilder, ValidatorFn, Validators } from '@angular/forms'

import { TranslatedErrors } from 'src/app/i18n/validation-errors'
import { OutboundVpn } from 'src/app/services/api/api.service'
import { FormRawValue } from 'src/app/services/form.service'
import { dnsListForm } from 'src/app/utils/dns'
import { CustomValidators } from 'src/app/utils/validators'
import { readWireGuardDraft } from './wireguard-config'

export const OUTBOUND_VALIDATION_ERRORS = {
  required: 'Required',
  tuiFormat: 'Please upload a .conf file',
  tuiSize: 'The file is too large',
  unreadableFile: 'StartWRT cannot read this file.',
  duplicateName: 'A VPN with this label already exists',
  interfaceNameLength: 'Label is too long (max ~12 characters)',
  min: 'MTU must be at least 1280',
  max: 'MTU must be at most 1500',
  notWireguard: 'This doesn’t look like a WireGuard config',
  looksLikeOpenvpn: 'OpenVPN configs aren’t supported — only WireGuard',
} satisfies TranslatedErrors

const wireguardConfig: ValidatorFn = ({ value }) => {
  const text = value as string
  if (!text.trim()) return { required: true }
  if (readWireGuardDraft(text)) return null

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
    // Null uses the tunnel's default MTU.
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
    config: ['', wireguardConfig],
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
