import { PackageId, ServiceInterfaceId } from '../types'
import { knownProtocols } from '../interfaces/Host'
import {
  AddressInfo,
  BindInfo,
  DerivedAddressInfo,
  Host,
  Hostname,
  HostnameInfo,
  ServiceInterface,
} from '../types'
import { IpAddress, IPV6_LINK_LOCAL } from './ip'
import { once } from './once'
import { deepEqual } from './deepEqual'

export type UrlString = string
export type HostId = string

const getHostnameRegex = /^(\w+:\/\/)?([^\/\:]+)(:\d{1,3})?(\/)?/
export const getHostname = (url: string): Hostname | null => {
  const founds = url.match(getHostnameRegex)?.[2]
  if (!founds) return null
  const parts = founds.split('@')
  const last = parts[parts.length - 1] as Hostname | null
  return last
}

/**
 * The kinds of hostnames that can be filtered on.
 *
 * - `'mdns'` — mDNS / Bonjour `.local` hostnames
 * - `'domain'` — any os-managed domain name (matches both `'private-domain'` and `'public-domain'` metadata kinds)
 * - `'ip'` — shorthand for both `'ipv4'` and `'ipv6'`
 * - `'ipv4'` — IPv4 addresses only
 * - `'ipv6'` — IPv6 addresses only
 * - `'localhost'` — loopback addresses (`localhost`, `127.0.0.1`, `::1`)
 * - `'link-local'` — IPv6 link-local addresses (fe80::/10)
 * - `'bridge'` — addresses and names served only on the LXC bridge
 * - `'plugin'` — hostnames provided by a plugin package
 */
type FilterKinds =
  | 'mdns'
  | 'domain'
  | 'ip'
  | 'ipv4'
  | 'ipv6'
  | 'localhost'
  | 'link-local'
  | 'bridge'
  | 'plugin'

/**
 * Describes which hostnames to include (or exclude) when filtering a `Filled` address.
 *
 * Every field is optional — omitted fields impose no constraint. Fields set
 * together are an intersection, and `.filter()` intersects successive filters;
 * {@link Filled.matchesAny} is the union. Prefer the shorthands
 * ({@link Filled.nonLocal}, {@link Filled.public}, {@link Filled.bridge}) and
 * these declared fields over {@link Filter.predicate}.
 */
export type Filter = {
  /** Keep only hostnames with the given visibility. `'public'` = externally reachable, `'private'` = LAN-only. */
  visibility?: 'public' | 'private'
  /** Keep only hostnames of the given kind — a single kind or an array; see {@link FilterKinds}. `'ip'` expands to `['ipv4','ipv6']`, `'domain'` matches both `'private-domain'` and `'public-domain'`. */
  kind?: FilterKinds | FilterKinds[]
  /** Escape hatch for a condition the declared fields cannot express — hostnames for which this returns `false` are excluded. */
  predicate?: (h: HostnameInfo) => boolean
  /** Keep only plugin hostnames provided by this package. Implies `kind: 'plugin'`. */
  pluginId?: PackageId
  /**
   * Drops every hostname matching **any** field of the nested filter, not only
   * those matching all of them: `exclude: { kind: 'ipv4', visibility: 'public' }`
   * removes every IPv4 *and* every public address. To subtract one combination,
   * union its complements with {@link Filled.matchesAny} instead —
   * `matchesAny([{ visibility: 'private' }, { exclude: { kind: 'ipv4' } }])`.
   */
  exclude?: Filter
}

type VisibilityFilter<V extends 'public' | 'private'> = V extends 'public'
  ? (HostnameInfo & { public: true }) | VisibilityFilter<Exclude<V, 'public'>>
  : V extends 'private'
    ?
        | (HostnameInfo & { public: false })
        | VisibilityFilter<Exclude<V, 'private'>>
    : never
type KindFilter<K extends FilterKinds> = K extends 'mdns'
  ?
      | (HostnameInfo & { metadata: { kind: 'mdns' } })
      | KindFilter<Exclude<K, 'mdns'>>
  : K extends 'domain'
    ?
        | (HostnameInfo & { metadata: { kind: 'private-domain' } })
        | (HostnameInfo & { metadata: { kind: 'public-domain' } })
        | KindFilter<Exclude<K, 'domain'>>
    : K extends 'ipv4'
      ?
          | (HostnameInfo & { metadata: { kind: 'ipv4' } })
          | KindFilter<Exclude<K, 'ipv4'>>
      : K extends 'ipv6'
        ?
            | (HostnameInfo & { metadata: { kind: 'ipv6' } })
            | KindFilter<Exclude<K, 'ipv6'>>
        : K extends 'plugin'
          ?
              | (HostnameInfo & { metadata: { kind: 'plugin' } })
              | KindFilter<Exclude<K, 'plugin'>>
          : K extends 'ip'
            ? KindFilter<Exclude<K, 'ip'> | 'ipv4' | 'ipv6'>
            : never

type FilterReturnTy<F extends Filter> = F extends {
  visibility: infer V extends 'public' | 'private'
}
  ? VisibilityFilter<V> & FilterReturnTy<Omit<F, 'visibility'>>
  : F extends {
        kind: (infer K extends FilterKinds) | (infer K extends FilterKinds)[]
      }
    ? KindFilter<K> & FilterReturnTy<Omit<F, 'kind'>>
    : F extends {
          predicate: (h: HostnameInfo) => h is infer H extends HostnameInfo
        }
      ? H & FilterReturnTy<Omit<F, 'predicate'>>
      : F extends { exclude: infer E extends Filter } // MUST BE LAST
        ? HostnameInfo extends FilterReturnTy<E>
          ? HostnameInfo
          : Exclude<HostnameInfo, FilterReturnTy<E>>
        : HostnameInfo

const nonLocalFilter = {
  exclude: {
    kind: ['localhost', 'link-local', 'bridge'] as (
      | 'localhost'
      | 'link-local'
      | 'bridge'
    )[],
  },
} as const
const publicFilter = {
  visibility: 'public',
} as const
const bridgeFilter = {
  kind: 'bridge',
} as const
type Formats = 'hostname-info' | 'urlstring' | 'url'
type FormatReturnTy<
  F extends Filter,
  Format extends Formats,
> = Format extends 'hostname-info'
  ? FilterReturnTy<F> | FormatReturnTy<F, Exclude<Format, 'hostname-info'>>
  : Format extends 'url'
    ? URL | FormatReturnTy<F, Exclude<Format, 'url'>>
    : Format extends 'urlstring'
      ? UrlString | FormatReturnTy<F, Exclude<Format, 'urlstring'>>
      : never

/**
 * A resolved address with its hostnames already populated, plus helpers
 * for filtering, formatting, and converting hostnames to URLs.
 *
 * Filters are chainable and each call returns a new `Filled` narrowed to the
 * matching subset of hostnames:
 *
 * ```ts
 * addresses.nonLocal                         // drop loopback, link-local & bridge
 * addresses.public                           // only publicly-reachable hostnames
 * addresses.filter({ kind: 'domain' })       // only domain-name hostnames
 * addresses.filter({ visibility: 'private' }) // only LAN-reachable hostnames
 * addresses.nonLocal.filter({ kind: 'ip' })  // chainable — non-local IPs only
 * ```
 */
export type Filled<F extends Filter = {}> = {
  /** The hostnames that survived all applied filters. */
  hostnames: HostnameInfo[]

  /** Convert a single hostname into a fully-formed URL string, applying the address's scheme, username, and suffix. */
  toUrl: (h: HostnameInfo) => UrlString

  /**
   * Return every hostname in the requested format.
   *
   * - `'urlstring'` (default) — formatted URL strings
   * - `'url'`                 — `URL` objects
   * - `'hostname-info'`       — raw `HostnameInfo` objects
   */
  format: <Format extends Formats = 'urlstring'>(
    format?: Format,
  ) => FormatReturnTy<{}, Format>[]

  /**
   * Apply an arbitrary {@link Filter} and return a new `Filled` containing only
   * the hostnames that match. Filters compose: calling `.filter()` on an
   * already-filtered `Filled` intersects the constraints.
   */
  filter: <NewFilter extends Filter>(
    filter: NewFilter,
  ) => Filled<NewFilter & Filter>

  /**
   * Apply multiple filters and return hostnames that match **any** of them (union / OR).
   *
   * ```ts
   * addresses.matchesAny([{ kind: 'domain' }, { kind: 'mdns' }])
   * ```
   */
  matchesAny: <NewFilters extends Filter[]>(
    filters: [...NewFilters],
  ) => Filled<NewFilters[number] & F>

  /** Shorthand filter that excludes loopback, IPv6 link-local, and LXC bridge addresses — keeps what a client off the box can reach. */
  nonLocal: Filled<typeof nonLocalFilter & Filter>
  /** Shorthand filter that keeps only publicly-reachable hostnames (those with `public: true`). */
  public: Filled<typeof publicFilter & Filter>
  /** Shorthand filter that keeps only LXC bridge addresses and names (those only on the `lxcbr0` gateway). */
  bridge: Filled<typeof bridgeFilter & Filter>
}
export type FilledAddressInfo = AddressInfo & Filled

/** A {@link ServiceInterface} whose `addressInfo` is a {@link Filled} address — carrying its filter, format and URL helpers. */
export type FilledServiceInterface = Omit<ServiceInterface, 'addressInfo'> & {
  addressInfo: FilledAddressInfo
}

/** A {@link BindInfo} whose exported interfaces have {@link FilledServiceInterface} addresses. */
export type FilledBindInfo = Omit<BindInfo, 'interfaces'> & {
  interfaces: { [id: ServiceInterfaceId]: FilledServiceInterface }
}

/** A {@link Host} whose single-port bindings expose {@link Filled} interface addresses. Returned by `sdk.host.get`/`getOwn`. */
export type FilledHost = Omit<Host, 'bindings'> & {
  bindings: { [internalPort: number]: FilledBindInfo }
}
const either =
  <A>(...args: ((a: A) => boolean)[]) =>
  (a: A) =>
    args.some(x => x(a))
const negate =
  <A>(fn: (a: A) => boolean) =>
  (a: A) =>
    !fn(a)
const unique = <A>(values: A[]) => Array.from(new Set(values))
/** Whether the host serves the interface at this address. */
export const addressServesInterface = (
  host: Pick<Host, 'wildcard'>,
  { subdomain }: AddressInfo,
  hostname: HostnameInfo,
): boolean => !subdomain || (host.wildcard && takesSubdomains(hostname))

function takesSubdomains(h: HostnameInfo): boolean {
  return (
    (h.metadata.kind === 'public-domain' ||
      h.metadata.kind === 'private-domain') &&
    !isBridge(h)
  )
}

/** Names that block this interface's TLS route or subdomain URL. */
export function interfaceAddressConflicts(
  host: Pick<Host, 'domainConflicts'>,
  { subdomain }: AddressInfo,
  hostname: HostnameInfo,
): string[] {
  return (hostname.ssl || subdomain) && takesSubdomains(hostname)
    ? (host.domainConflicts?.[hostname.hostname] ?? [])
    : []
}

/** The hostname served at a configured domain, including the interface's subdomain. */
export function interfaceDomainName(
  address: Pick<AddressInfo, 'subdomain'> | undefined,
  domain: string,
): string {
  return address?.subdomain ? `${address.subdomain}.${domain}` : domain
}

/** The interface's hostname at an address it serves. */
export function interfaceHostname(
  address: AddressInfo,
  hostname: HostnameInfo,
): string {
  return takesSubdomains(hostname)
    ? interfaceDomainName(address, hostname.hostname)
    : hostname.hostname
}

/** The interface's URL at an address it serves; see {@link addressServesInterface}. */
export const addressHostToUrl = (
  address: AddressInfo,
  hostname: HostnameInfo,
): UrlString => {
  const { scheme, sslScheme, username, suffix } = address
  const effectiveScheme = hostname.ssl ? sslScheme : scheme
  let host = interfaceHostname(address, hostname)
  if (hostname.metadata.kind === 'ipv6') {
    host = IPV6_LINK_LOCAL.contains(host)
      ? `[${host}%${hostname.metadata.scopeId}]`
      : `[${host}]`
  }
  let portStr = ''
  if (hostname.port !== null) {
    const excludePort =
      effectiveScheme &&
      effectiveScheme in knownProtocols &&
      hostname.port ===
        knownProtocols[effectiveScheme as keyof typeof knownProtocols]
          .defaultPort
    if (!excludePort) portStr = `:${hostname.port}`
  }
  return `${effectiveScheme ? `${effectiveScheme}://` : ''}${
    username ? `${username}@` : ''
  }${host}${portStr}${suffix}`
}

function isBridge(h: HostnameInfo): boolean {
  switch (h.metadata.kind) {
    case 'ipv4':
    case 'ipv6':
      return h.metadata.gateway === 'lxcbr0'
    case 'private-domain':
      return (
        h.metadata.gateways.length > 0 &&
        h.metadata.gateways.every(g => g === 'lxcbr0')
      )
    default:
      return false
  }
}

function filterRec(
  hostnames: HostnameInfo[],
  filter: Filter,
  invert: boolean,
): HostnameInfo[] {
  if (filter.predicate) {
    const pred = filter.predicate
    hostnames = hostnames.filter(h => invert !== pred(h))
  }
  if (filter.visibility === 'public')
    hostnames = hostnames.filter(h => invert !== h.public)
  if (filter.visibility === 'private')
    hostnames = hostnames.filter(h => invert !== !h.public)
  if (filter.kind) {
    const kind = new Set(
      Array.isArray(filter.kind) ? filter.kind : [filter.kind],
    )
    if (kind.has('ip')) {
      kind.add('ipv4')
      kind.add('ipv6')
    }
    hostnames = hostnames.filter(
      h =>
        invert !==
        ((kind.has('mdns') && h.metadata.kind === 'mdns') ||
          (kind.has('domain') &&
            (h.metadata.kind === 'private-domain' ||
              h.metadata.kind === 'public-domain')) ||
          (kind.has('ipv4') && h.metadata.kind === 'ipv4') ||
          (kind.has('ipv6') && h.metadata.kind === 'ipv6') ||
          (kind.has('localhost') &&
            ['localhost', '127.0.0.1', '::1'].includes(h.hostname)) ||
          (kind.has('link-local') &&
            h.metadata.kind === 'ipv6' &&
            IPV6_LINK_LOCAL.contains(IpAddress.parse(h.hostname))) ||
          (kind.has('bridge') && isBridge(h)) ||
          (kind.has('plugin') && h.metadata.kind === 'plugin')),
    )
  }
  if (filter.pluginId) {
    const id = filter.pluginId
    hostnames = hostnames.filter(
      h =>
        invert !==
        (h.metadata.kind === 'plugin' && h.metadata.packageId === id),
    )
  }

  if (filter.exclude) return filterRec(hostnames, filter.exclude, !invert)

  return hostnames
}

function gatewayIds(h: HostnameInfo): string[] {
  switch (h.metadata.kind) {
    case 'ipv4':
    case 'ipv6':
    case 'public-domain':
      return [h.metadata.gateway]
    case 'mdns':
    case 'private-domain':
      return h.metadata.gateways
    default:
      return []
  }
}

function insecureOverride(
  overrides: DerivedAddressInfo['insecure'],
  h: HostnameInfo,
): boolean {
  return overrides.some(
    ([hostname, port, gateway]) =>
      hostname === h.hostname &&
      port === h.port &&
      gatewayIds(h).includes(gateway),
  )
}

export function isAddressInsecure(
  addr: DerivedAddressInfo,
  h: HostnameInfo,
): boolean {
  return insecureOverride(addr.insecure ?? [], h)
}

type AddressSelections = Pick<
  DerivedAddressInfo,
  'enabled' | 'disabled' | 'lanEnabled' | 'available'
> &
  Partial<Pick<DerivedAddressInfo, 'effective'>>

/** Uses server-owned selections, with compatibility for servers lacking `effective`. */
export function isAddressEnabled(
  addr: DerivedAddressInfo,
  h: HostnameInfo,
): boolean {
  return getEnabledAddresses(addr).some(a => deepEqual(a, h))
}

/** Server-owned selections, or the legacy protocol's local projection. */
export function getEnabledAddresses(addr: AddressSelections): HostnameInfo[] {
  return (
    addr.effective ?? addr.available.filter(h => legacyAddressEnabled(addr, h))
  )
}

function legacyAddressEnabled(
  addr: AddressSelections,
  h: HostnameInfo,
): boolean {
  const overridden = (
    overrides: DerivedAddressInfo['disabled'],
    row: HostnameInfo,
  ) =>
    overrides.some(
      ([hostname, port]) =>
        hostname === row.hostname && port === (row.port ?? 0),
    )
  const mdnsCovers = (mdns: HostnameInfo, ip: HostnameInfo) =>
    mdns.metadata.kind === 'mdns' &&
    (ip.metadata.kind === 'ipv4' || ip.metadata.kind === 'ipv6') &&
    mdns.port === ip.port &&
    mdns.metadata.gateways.includes(ip.metadata.gateway)
  if (h.public && (h.metadata.kind === 'ipv4' || h.metadata.kind === 'ipv6')) {
    if (h.port === null) return true
    return addr.enabled.includes(
      h.metadata.kind === 'ipv6'
        ? `[${h.hostname}]:${h.port}`
        : `${h.hostname}:${h.port}`,
    )
  }
  if (h.metadata.kind === 'ipv4' || h.metadata.kind === 'ipv6') {
    if (overridden(addr.lanEnabled, h)) return true
    if (overridden(addr.disabled, h)) return false
    return addr.available
      .filter(mdns => mdnsCovers(mdns, h))
      .every(mdns => !overridden(addr.disabled, mdns))
  }
  if (!overridden(addr.disabled, h)) return true
  return (
    h.metadata.kind === 'mdns' &&
    !h.ssl &&
    addr.available.some(
      ip => !ip.public && mdnsCovers(h, ip) && legacyAddressEnabled(addr, ip),
    )
  )
}

/**
 * Filters out loopback, IPv6 link-local, and LXC bridge hostnames from a list.
 * Equivalent to the `nonLocal` filter on `Filled` addresses.
 */
export function filterNonLocal(hostnames: HostnameInfo[]): HostnameInfo[] {
  return filterRec(hostnames, nonLocalFilter, false)
}

const HELPER_KEYS = [
  'toUrl',
  'format',
  'filter',
  'matchesAny',
  'nonLocal',
  'public',
  'bridge',
] as const

export const filledAddress = (
  host: Host,
  addressInfo: AddressInfo,
): FilledAddressInfo => {
  const toUrl = addressHostToUrl.bind(null, addressInfo)
  const binding = host.bindings[addressInfo.internalPort]
  const hostnames = binding
    ? getEnabledAddresses(binding.addresses).filter(
        h =>
          addressServesInterface(host, addressInfo, h) &&
          !interfaceAddressConflicts(host, addressInfo, h).length,
      )
    : []

  function filledAddressFromHostnames<F extends Filter>(
    hostnames: HostnameInfo[],
  ): Filled<F> & AddressInfo {
    const getNonLocal = once(() =>
      filledAddressFromHostnames<typeof nonLocalFilter & F>(
        filterRec(hostnames, nonLocalFilter, false),
      ),
    )
    const getPublic = once(() =>
      filledAddressFromHostnames<typeof publicFilter & F>(
        filterRec(hostnames, publicFilter, false),
      ),
    )
    const getBridge = once(() =>
      filledAddressFromHostnames<typeof bridgeFilter & F>(
        filterRec(hostnames, bridgeFilter, false),
      ),
    )
    const filled = {
      ...addressInfo,
      hostnames,
      toUrl,
      format: <Format extends Formats = 'urlstring'>(format?: Format) => {
        let res: FormatReturnTy<{}, Format>[] = hostnames as any
        if (format === 'hostname-info') return res
        const urls = hostnames.map(toUrl)
        if (format === 'url') res = urls.map(u => new URL(u)) as any
        else res = urls as any
        return res
      },
      filter: <NewFilter extends Filter>(filter: NewFilter) => {
        return filledAddressFromHostnames<NewFilter & F>(
          filterRec(hostnames, filter, false),
        )
      },
      matchesAny: <NewFilters extends Filter[]>(filters: [...NewFilters]) => {
        const seen = new Set<HostnameInfo>()
        const union: HostnameInfo[] = []
        for (const f of filters) {
          for (const h of filterRec(hostnames, f, false)) {
            if (!seen.has(h)) {
              seen.add(h)
              union.push(h)
            }
          }
        }
        return filledAddressFromHostnames<NewFilters[number] & F>(union)
      },
      get nonLocal(): Filled<typeof nonLocalFilter & F> {
        return getNonLocal()
      },
      get public(): Filled<typeof publicFilter & F> {
        return getPublic()
      },
      get bridge(): Filled<typeof bridgeFilter & F> {
        return getBridge()
      },
    }

    // Non-enumerable so a filled address compares and serializes as the data
    // it wraps: the derived getters are otherwise an endless walk for deepEqual.
    for (const key of HELPER_KEYS) {
      Object.defineProperty(filled, key, { enumerable: false })
    }

    return filled
  }

  return filledAddressFromHostnames<{}>(hostnames)
}

/**
 * Enrich a raw {@link Host} so each single-port binding's exported interfaces
 * carry a {@link Filled} address, with its filter, format and URL helpers.
 * Backs the object returned by `sdk.host.get`/`getOwn`. Port-range bindings are
 * left untouched — a `RangeServiceInterface` has no per-address `AddressInfo`.
 */
export function fillHost(host: Host): FilledHost {
  const bindings = Object.fromEntries(
    Object.entries(host.bindings).map(([internalPort, bind]) => [
      internalPort,
      {
        ...bind,
        interfaces: Object.fromEntries(
          Object.entries(bind.interfaces).map(([id, iface]) => [
            id,
            { ...iface, addressInfo: filledAddress(host, iface.addressInfo) },
          ]),
        ),
      },
    ]),
  ) as FilledHost['bindings']

  return { ...host, bindings }
}
