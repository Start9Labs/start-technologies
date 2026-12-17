import { T } from '@start9labs/start-core'

export function toAuthorityName(
  url: string | null,
  addSsl = true,
): string | 'Root CA' | '-' {
  if (url) {
    return knownAuthorities.find(ca => ca.url === url)?.name || url
  } else {
    return addSsl ? 'Root CA' : '-'
  }
}

/** Whether a certificate provider is an ACME directory. */
export function isAcmeProvider(provider: T.CertProvider): boolean {
  return provider.includes('://')
}

/** A domain's certificate provider; `local` is the server's root CA. */
export function toCertProviderName(provider: T.CertProvider | null): string {
  return toAuthorityName(provider === 'local' ? null : provider)
}

/** The certificate providers a domain can choose, labelled. */
export function certProviderOptions(
  network: T.NetworkInfo,
): Record<T.CertProvider, string> {
  return Object.fromEntries([
    ['local', toAuthorityName(null)],
    ...Object.keys(network.acme).map(url => [url, toAuthorityName(url)]),
    ...Object.keys(network.importedCertificates).map(name => [name, name]),
  ])
}

export function toAuthorityUrl(name: string): string {
  return knownAuthorities.find(ca => ca.name === name)?.url || name
}

export const knownAuthorities = [
  {
    name: `Let's Encrypt`,
    url: 'https://acme-v02.api.letsencrypt.org/directory',
  },
  {
    name: `Let's Encrypt (Staging)`,
    url: 'https://acme-staging-v02.api.letsencrypt.org/directory',
  },
] as const
