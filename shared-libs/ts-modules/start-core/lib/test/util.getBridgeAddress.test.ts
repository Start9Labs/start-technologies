import { Effects } from '../Effects'
import { Host } from '../osBindings'
import { BindIdRef } from '../util/filledAddress'
import { getBridgeAddress } from '../util/GetHostInfo'

const ipRow = (ssl: boolean, port: number) => ({
  ssl,
  public: false,
  hostname: '10.0.3.1',
  port,
  metadata: { kind: 'ipv4', gateway: 'lxcbr0' },
})

const nameRow = (ssl: boolean, port: number, gateways = ['lxcbr0']) => ({
  ssl,
  public: false,
  hostname: 'startos.internal',
  port,
  metadata: { kind: 'private-domain', gateways },
})

const host = {
  bindings: {
    8332: {
      enabled: true,
      options: {},
      net: { assignedPort: 8332, assignedSslPort: 54404 },
      addresses: {
        effective: [
          ipRow(false, 8332),
          ipRow(true, 54404),
          nameRow(true, 443, ['lxcbr0', 'eth0']),
          nameRow(false, 8332),
          nameRow(true, 54404),
        ],
        available: [],
      },
      interfaces: {},
    },
  },
  bindingRanges: {},
  publicDomains: {},
  privateDomains: {},
  portForwards: [],
} as unknown as Host

const effects = (h: Host | null) =>
  ({
    getHostInfo: jest.fn(async () => h),
    getOsIp: jest.fn(async () => '10.0.3.1'),
  }) as unknown as Effects

describe('getBridgeAddress', () => {
  test('names the server rather than its bridge IP', async () => {
    const at = (ref: BindIdRef, ssl: boolean) =>
      getBridgeAddress(effects(host), {
        hostId: 'rpc',
        packageId: 'bitcoind',
        ...ref,
        ssl,
      }).once()
    for (const ref of [
      { bindId: 8332 },
      { bindId: '8332' },
      { internalPort: 8332 },
    ]) {
      expect(await at(ref, false)).toBe('startos.internal:8332')
      expect(await at(ref, true)).toBe('startos.internal:54404')
    }
  })

  test('looks up declared bindings, not inherited object properties', async () => {
    const opts = { hostId: 'rpc', bindId: 'constructor', ssl: false }
    expect(await getBridgeAddress(effects(host), opts).once()).toBeNull()
    const bound = { ...host, bindings: { constructor: host.bindings[8332] } }
    expect(await getBridgeAddress(effects(bound), opts).once()).toBe(
      'startos.internal:8332',
    )
  })

  test('an absent dependency falls back to the server IP', async () => {
    const opts = { hostId: 'socks', packageId: 'tor', bindId: 9050 }
    expect(await getBridgeAddress(effects(null), opts).once()).toBeNull()
    expect(
      await getBridgeAddress(effects(null), {
        ...opts,
        fallbackPort: 9050,
      }).once(),
    ).toBe('10.0.3.1:9050')
  })
})
