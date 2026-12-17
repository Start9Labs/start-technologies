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

/** The public DNS answers must match the probes that reached port 443. */
export function privateAcmePass(checks: T.PrivateAcmeChecks | null): boolean {
  if (!checks) return false
  if (!checks.challenge) return true

  const { ipv4, ipv6 } = checks.dns
  const probes = Object.values(checks.challenge)
  return (
    !!(ipv4 || ipv6) &&
    (!ipv4 || probes.some(p => p.port?.openExternally && p.port.ip === ipv4)) &&
    (!ipv6 ||
      probes.some(p => p.portV6?.openExternally && p.portV6.ip === ipv6))
  )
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
