import { i18nPipe } from 'src/app/i18n/i18n.pipe'

export const WAN = 'wan'

/** The name shown for a gateway: the WAN, or an outbound VPN's label. */
export function gatewayLabel(
  gateway: string,
  vpns: readonly { id: string; label: string }[],
  i18n: i18nPipe,
): string {
  return gateway === WAN
    ? i18n.transform('WAN')
    : (vpns.find(({ id }) => id === gateway)?.label ??
        i18n.transform('Unknown'))
}
