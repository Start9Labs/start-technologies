import { Host, HostnameInfo, ServiceInterface } from '../osBindings'
import { Filled, filledAddress } from './filledAddress'

export type LauncherAccess = {
  accessType:
    | 'tor'
    | 'mdns'
    | 'localhost'
    | 'ipv4'
    | 'ipv6'
    | 'domain'
    | 'wan-ipv4'
  hostname: string
}

function origin(url: string | null | undefined): string {
  if (!url) return ''

  try {
    const { protocol, host } = new URL(url)
    return host ? `${protocol}//${host.toLowerCase()}` : ''
  } catch {
    return ''
  }
}

function isResolvable(
  h: HostnameInfo,
  accessType: LauncherAccess['accessType'],
) {
  if (h.metadata.kind === 'plugin')
    return h.metadata.packageId === 'tor' && accessType === 'tor'

  return accessType !== 'tor' || h.public
}

/** The URL the launch button opens. Off the server, never a loopback, link-local or bridge address. */
export function selectLaunchableAddress(
  ui: ServiceInterface,
  host: Host,
  access: LauncherAccess,
): string {
  const addresses = filledAddress(host, ui.addressInfo)
  if (!addresses.hostnames.length) return ''

  const reachable: Filled =
    access.accessType === 'localhost' ? addresses : addresses.nonLocal

  const preferredOrigin = origin(ui.preferredLauncherAddress)
  if (preferredOrigin) {
    for (const h of reachable.hostnames) {
      const url = addresses.toUrl(h)
      if (isResolvable(h, access.accessType) && origin(url) === preferredOrigin)
        return url
    }
  }

  const publicDomains = reachable.filter({
    kind: 'domain',
    visibility: 'public',
  })
  const wanIp = reachable.filter({ kind: 'ipv4', visibility: 'public' })
  const bestPublic = [publicDomains, wanIp].flatMap(h =>
    h.format('urlstring'),
  )[0]
  const privateDomains = reachable.filter({
    kind: 'domain',
    visibility: 'private',
  })
  const mdns = reachable.filter({ kind: 'mdns' })
  const bestPrivate = [privateDomains, mdns].flatMap(h =>
    h.format('urlstring'),
  )[0]

  let matching: string | undefined
  let onLan = false
  switch (access.accessType) {
    case 'ipv4':
      matching = reachable
        .filter({
          kind: 'ipv4',
          predicate: h => h.hostname === access.hostname,
        })
        .format('urlstring')[0]
      onLan = true
      break
    case 'ipv6':
      matching = reachable
        .filter({
          kind: 'ipv6',
          predicate: h => h.hostname === access.hostname,
        })
        .format('urlstring')[0]
      break
    case 'localhost':
      matching = addresses.filter({ kind: 'localhost' }).format('urlstring')[0]
      onLan = true
      break
    case 'mdns':
      matching = mdns.format('urlstring')[0]
      onLan = true
      break
    case 'domain':
      matching = publicDomains.format('urlstring')[0]
      break
    case 'tor':
      matching = addresses.filter({ pluginId: 'tor' }).format('urlstring')[0]
      break
    case 'wan-ipv4':
      matching = wanIp.format('urlstring')[0]
      break
  }

  if (matching) return matching
  if (onLan && bestPrivate) return bestPrivate
  if (bestPublic) return bestPublic
  if (bestPrivate) return bestPrivate
  return ''
}
