const DEFAULT_ROUTES = [
  { bits: 32, cidr: '0.0.0.0/0' },
  { bits: 128, cidr: '::/0' },
] as const

type AddressBits = (typeof DEFAULT_ROUTES)[number]['bits']

interface AddressRange {
  bits: AddressBits
  start: bigint
  endExclusive: bigint
}

/** Draft directives follow `vpn-client.create` section and last-value rules. */
export function readWireGuardDraft(config: string) {
  const lines = config.split('\n')
  let section: '[interface]' | '[peer]' | undefined
  let hasInterface = false
  let peerHeader = -1
  let addresses: string[] = []
  let dns: string[] = []
  let allowed: { index: number; equals: number; entries: string[] } | undefined

  for (const [index, line] of lines.entries()) {
    const text = line.trim()
    const header = text.toLowerCase()
    if (header === '[interface]' || header === '[peer]') {
      section = header
      if (header === '[interface]') hasInterface = true
      else peerHeader = index
      continue
    }
    if (text.startsWith('#')) continue

    const equals = line.indexOf('=')
    if (equals < 0) continue
    const key = line.slice(0, equals).trim().toLowerCase()
    const value = line.slice(equals + 1)
    if (section === '[interface]' && key === 'address') {
      addresses = commaList(value)
    } else if (section === '[interface]' && key === 'dns') {
      dns = commaList(value)
    } else if (section === '[peer]' && key === 'allowedips') {
      allowed = { index, equals, entries: commaList(value) }
    }
  }
  if (!hasInterface || peerHeader < 0) return null

  const allowedIps = allowed?.entries ?? []
  const families = new Set(
    addresses.map(address => ipAddress(address.split('/')[0]!)?.bits),
  )
  return {
    dnsServers: dns.filter(address => ipAddress(address) !== null),
    hasIpv4: families.has(32),
    hasIpv6: families.has(128),
    preferIpv4: families.has(32) || !families.has(128),
    routingRestriction() {
      const defaults = DEFAULT_ROUTES.filter(({ bits }) => families.has(bits))
      const ranges = allowedIps.map(cidrRange).filter(range => range !== null)
      if (defaults.every(({ bits }) => coversAll(ranges, bits))) return null

      return {
        allowedIps,
        routeAll() {
          const next = lines.slice()
          const routes = defaults.map(({ cidr }) => cidr).join(', ')
          if (allowed) {
            const { index, equals } = allowed
            const line = lines[index]!
            next[index] =
              `${line.slice(0, equals + 1)} ${routes}${carriageReturn(line)}`
          } else {
            next.splice(
              peerHeader + 1,
              0,
              `AllowedIPs = ${routes}${carriageReturn(lines[peerHeader]!)}`,
            )
          }
          return next.join('\n')
        },
      }
    },
  }
}

function carriageReturn(line: string): string {
  return line.endsWith('\r') ? '\r' : ''
}

function commaList(value: string): string[] {
  return value
    .split(',')
    .map(part => part.trim())
    .filter(Boolean)
}

function coversAll(ranges: AddressRange[], bits: AddressBits): boolean {
  const sorted = ranges
    .filter(range => range.bits === bits)
    .sort((a, b) => (a.start < b.start ? -1 : a.start > b.start ? 1 : 0))
  let next = 0n
  for (const { start, endExclusive } of sorted) {
    if (start > next) return false
    if (endExclusive > next) next = endExclusive
  }
  return next === 1n << BigInt(bits)
}

function cidrRange(entry: string): AddressRange | null {
  const match = /^([^/]+)\/(\+?\d+)$/.exec(entry)
  if (!match) return null
  const address = ipAddress(match[1]!)
  const prefix = Number(match[2])
  if (!address || prefix > address.bits) return null
  const { bits, value } = address
  const size = 1n << BigInt(bits - prefix)
  const start = value - (value % size)
  return { bits, start, endExclusive: start + size }
}

function ipAddress(
  address: string,
): { bits: AddressBits; value: bigint } | null {
  const ipv6 = address.includes(':')
  const syntax = ipv6 ? /^[0-9a-f:.]+$/i : /^\d{1,3}(?:\.\d{1,3}){3}$/
  if (!syntax.test(address)) return null

  let host: string
  try {
    host = new URL(`http://${ipv6 ? `[${address}]` : address}`).hostname
  } catch {
    return null
  }
  if (!ipv6) {
    if (host !== address) return null
    return {
      bits: 32,
      value: host.split('.').reduce((n, byte) => (n << 8n) + BigInt(byte), 0n),
    }
  }

  const [head, tail] = host.slice(1, -1).split('::')
  const left = head ? head.split(':') : []
  const right = tail ? tail.split(':') : []
  const groups = [
    ...left,
    ...Array<string>(8 - left.length - right.length).fill('0'),
    ...right,
  ]
  return {
    bits: 128,
    value: groups.reduce((n, word) => (n << 16n) + BigInt(`0x${word}`), 0n),
  }
}
