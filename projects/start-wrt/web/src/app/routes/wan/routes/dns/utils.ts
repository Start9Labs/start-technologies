import { i18nKey } from 'src/app/i18n/i18n.providers'
import { WanDnsMode } from 'src/app/services/api/api.service'

export const DNS_MODES: Record<WanDnsMode, i18nKey> = {
  isp: 'Get from ISP',
  custom: 'Custom',
}
