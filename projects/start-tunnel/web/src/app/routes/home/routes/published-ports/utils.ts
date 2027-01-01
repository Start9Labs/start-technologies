import type { Signal } from '@angular/core'
import type { T } from '@start9labs/start-core'

export interface MappedDevice {
  readonly ip: string
  readonly name: string
  // Absent when the subnet has no IPv6 prefix.
  readonly ipv6?: string | null
}

export function parseForwardKey(key: string): {
  address: string
  transport: T.Transport
} {
  const separator = key.indexOf('@')
  return separator < 0
    ? { address: key, transport: ['tcp', 'udp'] }
    : {
        address: key.slice(separator + 1),
        transport: [key.slice(0, separator) as T.Transport[number]],
      }
}

function forwardTransport(
  forward: T.Tunnel.PortForward,
  declared: T.Transport,
): T.Transport {
  return forward.kind === 'sni' ? ['tcp'] : declared
}

export function portEightyForwarded(
  forwards: T.Tunnel.PortForwards,
  ip: string,
): boolean {
  return Object.entries(forwards).some(([key, forward]) => {
    const { address, transport } = parseForwardKey(key)
    if (!forwardTransport(forward, transport).includes('tcp')) return false
    const separator = address.lastIndexOf(':')
    if (address.slice(0, separator) !== ip) return false
    const start = Number(address.slice(separator + 1))
    const count = forward.kind === 'dnat' ? forward.count : 1
    return start <= 80 && 80 <= start + count - 1
  })
}

export type IpVersion = 'ipv4' | 'ipv6'

export interface MappedForward {
  readonly source: string
  readonly transport: T.Transport
  // For a v4 forward this is the WAN IP; for a v6 pinhole it's the client's GUA.
  readonly externalip: string
  // Start port of the forward; `externalport`/`internalport` stay the raw start
  // (they rebuild the operation source key), while `count` gives the span.
  readonly externalport: string
  readonly device: MappedDevice
  readonly internalport: string
  readonly count: number
  readonly label: T.Tunnel.SniBackend['label']
  readonly enabled: T.Tunnel.SniBackend['enabled']
  readonly auto: T.Tunnel.SniBackend['auto']
  readonly sni: string | null
  readonly hostname: string | null
  // The device IP of an SNI pool backend; null for a DNAT forward or pinhole.
  readonly backend: string | null
  // v4 (DNAT/SNI on the WAN IP) vs v6 (a firewall pinhole on the client's GUA).
  readonly ipVersion: IpVersion
}

export interface PublishedPortsData {
  readonly ips: Signal<readonly string[]>
  readonly devices: Signal<readonly MappedDevice[]>
}

export function mapForwards(
  portForwards: T.Tunnel.PortForwards,
  devices: readonly MappedDevice[],
): MappedForward[] {
  return Object.entries(portForwards).flatMap(([source, forward]) =>
    forward.kind === 'sni'
      ? [
          ...Object.entries(forward.routes).flatMap(([hostname, pool]) =>
            poolRows(source, pool, hostname),
          ),
          // The hostname-less fallback: catch-all rows on the shared port,
          // reachable by a bare IP or any SNI that matches no named route.
          ...poolRows(source, forward.fallback, null),
        ]
      : [
          toRow(
            source,
            forward.target,
            forward.label,
            forward.enabled,
            forward.auto,
            null,
            null,
            forward.count,
          ),
        ],
  )

  function poolRows(
    source: string,
    pool: T.Tunnel.SniPool,
    hostname: string | null,
  ): MappedForward[] {
    return Object.entries(pool).map(([ip, backend]) =>
      toRow(
        source,
        `${ip}:${backend.port}`,
        backend.label,
        backend.enabled,
        backend.auto,
        hostname,
        ip,
        1,
      ),
    )
  }

  function toRow(
    source: string,
    target: string,
    label: string | null,
    enabled: boolean,
    auto: boolean,
    hostname: string | null,
    backend: string | null,
    count: number,
  ): MappedForward {
    const { address, transport } = parseForwardKey(source)
    const [externalip, externalport] = address.split(':')
    const [targetip, internalport] = target.split(':')

    return {
      source,
      transport: forwardTransport(portForwards[source]!, transport),
      externalip: externalip!,
      externalport: externalport!,
      // Fall back to the raw target IP when it isn't a named device (e.g. a
      // manual SNI route to a non-client) so the row still renders rather than
      // crashing the whole table on an undefined device.
      device: devices.find(d => d.ip === targetip) ?? {
        ip: targetip!,
        name: targetip!,
        ipv6: null,
      },
      internalport: internalport!,
      count,
      label,
      enabled,
      auto,
      sni: hostname,
      hostname,
      backend,
      ipVersion: 'ipv4',
    }
  }
}

export function mapPinholes(
  pinholes: T.Tunnel.Pinholes6,
  devices: readonly MappedDevice[],
): MappedForward[] {
  return Object.entries(pinholes).map(([key, ph]) => {
    const { address, transport } = parseForwardKey(key)
    const match = address.match(/^\[(.+)\]:(\d+)$/)
    const gua = match?.[1] ?? key
    const externalport = match?.[2] ?? ''
    const internalport =
      ph.internalPort != null ? String(ph.internalPort) : externalport

    return {
      source: key,
      transport,
      externalip: gua,
      externalport,
      device: devices.find(d => d.ipv6 === gua) ?? {
        ip: gua,
        name: gua,
        ipv6: gua,
      },
      internalport,
      count: ph.count,
      label: ph.label,
      enabled: ph.enabled,
      auto: ph.auto,
      sni: null,
      hostname: null,
      backend: null,
      ipVersion: 'ipv6',
    }
  })
}
