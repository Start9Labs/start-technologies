import { DnsTransport } from 'src/app/services/api/api.service'

export interface DnsEndpoint {
  readonly address: string
  readonly name?: string
  readonly path?: string
}

export type DnsFamily = 'ipv4' | 'ipv6'

export interface DnsProvider {
  readonly label: string
  /** The domain that the provider's DNSCrypt certificates are published under. */
  readonly dnscrypt?: string
  readonly endpoints: Partial<
    Record<DnsTransport, Record<DnsFamily, readonly DnsEndpoint[]>>
  >
}

const servers = (
  name: string | undefined,
  ipv4: string[],
  ipv6: string[],
  path?: string,
): Record<DnsFamily, readonly DnsEndpoint[]> => ({
  ipv4: ipv4.map(address => ({ address, name, path })),
  ipv6: ipv6.map(address => ({ address, name, path })),
})

const CLOUDFLARE: [string[], string[]] = [
  ['1.1.1.1', '1.0.0.1'],
  ['2606:4700:4700::1111', '2606:4700:4700::1001'],
]
const GOOGLE: [string[], string[]] = [
  ['8.8.8.8', '8.8.4.4'],
  ['2001:4860:4860::8888', '2001:4860:4860::8844'],
]
const QUAD9: [string[], string[]] = [
  ['9.9.9.9', '149.112.112.112'],
  ['2620:fe::fe', '2620:fe::9'],
]
const OPENDNS: [string[], string[]] = [
  ['208.67.222.222', '208.67.220.220'],
  ['2620:119:35::35', '2620:119:53::53'],
]
const ADGUARD: [string[], string[]] = [
  ['94.140.14.14', '94.140.15.15'],
  ['2a10:50c0::ad1:ff', '2a10:50c0::ad2:ff'],
]
const DNS_SB: [string[], string[]] = [
  ['185.222.222.222', '45.11.45.11'],
  ['2a09::', '2a11::'],
]
const DNS4EU: [string[], string[]] = [
  ['86.54.11.100', '86.54.11.200'],
  ['2a13:1001::86:54:11:100', '2a13:1001::86:54:11:200'],
]
const LIBREDNS: [string[], string[]] = [
  ['116.202.176.26'],
  ['2a01:4f8:1c0c:8274::1'],
]

export const CLOUDFLARE_DNS = {
  label: 'Cloudflare',
  endpoints: {
    plain: servers(undefined, ...CLOUDFLARE),
    tls: servers('cloudflare-dns.com', ...CLOUDFLARE),
    https: servers('cloudflare-dns.com', ...CLOUDFLARE),
  },
} satisfies DnsProvider

export const DNS_PROVIDERS: readonly DnsProvider[] = [
  CLOUDFLARE_DNS,
  {
    label: 'Google',
    endpoints: {
      plain: servers(undefined, ...GOOGLE),
      tls: servers('dns.google', ...GOOGLE),
      https: servers('dns.google', ...GOOGLE),
    },
  },
  {
    label: 'Quad9',
    dnscrypt: 'quad9.net',
    endpoints: {
      plain: servers(undefined, ...QUAD9),
      tls: servers('dns.quad9.net', ...QUAD9),
      https: servers('dns.quad9.net', ...QUAD9),
    },
  },
  {
    label: 'OpenDNS',
    dnscrypt: 'opendns.com',
    endpoints: {
      plain: servers(undefined, ...OPENDNS),
      tls: servers('dns.opendns.com', ...OPENDNS),
      https: servers('doh.opendns.com', ['146.112.41.2'], ['2620:119:fc::2']),
    },
  },
  {
    label: 'AdGuard DNS',
    dnscrypt: 'adguard.com',
    endpoints: {
      plain: servers(undefined, ...ADGUARD),
      tls: servers('dns.adguard-dns.com', ...ADGUARD),
      https: servers('dns.adguard-dns.com', ...ADGUARD),
    },
  },
  {
    label: 'DNS.SB',
    endpoints: {
      plain: servers(undefined, ...DNS_SB),
      tls: servers('dot.sb', ...DNS_SB),
      https: servers('doh.dns.sb', ...DNS_SB),
    },
  },
  {
    label: 'Control D',
    endpoints: {
      plain: servers(undefined, ['76.76.2.0', '76.76.10.0'], []),
      tls: servers(undefined, ['76.76.2.11', '76.76.10.11'], []),
      https: servers(
        'freedns.controld.com',
        ['76.76.2.0', '76.76.10.0'],
        [],
        '/p0',
      ),
    },
  },
  {
    label: 'DNS4EU',
    endpoints: {
      plain: servers(undefined, ...DNS4EU),
      tls: servers('unfiltered.joindns4.eu', ...DNS4EU),
      https: servers('unfiltered.joindns4.eu', ...DNS4EU),
    },
  },
  {
    label: 'Mullvad',
    endpoints: {
      tls: servers('base.dns.mullvad.net', ['194.242.2.4'], ['2a07:e340::4']),
      https: servers('base.dns.mullvad.net', ['194.242.2.4'], ['2a07:e340::4']),
    },
  },
  {
    label: 'LibreDNS',
    endpoints: {
      tls: servers('dot.libredns.gr', ...LIBREDNS),
      https: servers('doh.libredns.gr', ...LIBREDNS),
    },
  },
]

/** The provider, address family and position among that family's servers of an address. */
export function findPreset(
  address: string,
): { provider: DnsProvider; family: DnsFamily; index: number } | null {
  for (const provider of DNS_PROVIDERS) {
    for (const families of Object.values(provider.endpoints)) {
      for (const family of ['ipv4', 'ipv6'] as const) {
        const index = families[family].findIndex(e => e.address === address)
        if (index >= 0) return { provider, family, index }
      }
    }
  }
  return null
}
