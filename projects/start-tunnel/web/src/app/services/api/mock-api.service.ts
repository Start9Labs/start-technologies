import { Injectable } from '@angular/core'
import { defer, Observable, startWith, Subject, switchMap } from 'rxjs'
import { Api, ApiClient, ApiService } from './api.service'
import { DatabaseUpdate, pauseFor } from '@start9labs/shared'
import {
  createRpcClient,
  RpcHandlers,
  T,
  tableTransport,
} from '@start9labs/start-core'
import {
  AddOperation,
  applyOperation,
  Dump,
  Operation,
  PatchOp,
  RemoveOperation,
  ReplaceOperation,
  Revision,
} from 'patch-db-client'
import { mockTunnelData, TunnelData } from '../patch-db/data-model'
import { parseForwardKey } from '../../routes/home/routes/published-ports/utils'

@Injectable({
  providedIn: 'root',
})
export class MockApiService extends ApiService {
  private readonly mockWsSource$ = new Subject<Revision>()
  private snapshot: Dump<TunnelData> = { id: 1, value: mockTunnelData }
  private readonly handlers: RpcHandlers<Api> = {
    'auth.login': async params => {
      await pauseFor(1000)
      return null
    },
    'auth.logout': async () => {
      await pauseFor(1000)
      return null
    },
    'auth.set-password': async params => {
      await pauseFor(1000)
      return null
    },
    'subnet.set-dns': async params => {
      await pauseFor(1000)

      const dns: T.Tunnel.DnsConfig =
        params.mode === 'device'
          ? { type: 'device', ip: params.deviceIp! }
          : params.mode === 'custom'
            ? { type: 'custom', servers: params.servers }
            : { type: 'default' }

      const patch: ReplaceOperation<T.Tunnel.DnsConfig>[] = [
        {
          op: PatchOp.REPLACE,
          path: `/wg/subnets/${replaceSlashes(params.subnet)}/dns`,
          value: dns,
        },
      ]
      this.mockRevision(patch)

      return null
    },
    'subnet.set-wan': async params => {
      await pauseFor(1000)

      const patch: ReplaceOperation<string | null>[] = [
        {
          op: PatchOp.REPLACE,
          path: `/wg/subnets/${replaceSlashes(params.subnet)}/wanIp`,
          value: params.wanIp ?? null,
        },
      ]
      this.mockRevision(patch)

      return null
    },
    'subnet.remove': async params => {
      await pauseFor(1000)

      const patch: RemoveOperation[] = [
        {
          op: PatchOp.REMOVE,
          path: `/wg/subnets/${replaceSlashes(params.subnet)}`,
        },
      ]
      this.mockRevision(patch)

      return null
    },
    'device.remove': async params => {
      await pauseFor(1000)

      const patch: RemoveOperation[] = [
        {
          op: PatchOp.REMOVE,
          path: `/wg/subnets/${replaceSlashes(params.subnet)}/clients/${params.ip}`,
        },
      ]
      this.mockRevision(patch)

      return null
    },
    'device.show-config': async ({ endpoint }) => mockConfig(endpoint),
    'device.rotate-keys': async ({ endpoint }) => mockConfig(endpoint),
    'device.set-dns-injection': async params => {
      await pauseFor(1000)

      const patch: ReplaceOperation<boolean>[] = [
        {
          op: PatchOp.REPLACE,
          path: `/wg/subnets/${replaceSlashes(params.subnet)}/clients/${params.ip}/allowDnsInjection`,
          value: params.enabled,
        },
      ]
      this.mockRevision(patch)

      return null
    },
    'device.set-auto-port-forward': async params => {
      await pauseFor(1000)

      const patch: ReplaceOperation<boolean>[] = [
        {
          op: PatchOp.REPLACE,
          path: `/wg/subnets/${replaceSlashes(params.subnet)}/clients/${params.ip}/allowAutoPortForward`,
          value: params.enabled,
        },
      ]
      this.mockRevision(patch)

      return null
    },
    'device.set-wan': async params => {
      await pauseFor(1000)

      const patch: ReplaceOperation<string | null>[] = [
        {
          op: PatchOp.REPLACE,
          path: `/wg/subnets/${replaceSlashes(params.subnet)}/clients/${params.ip}/wanIp`,
          value: params.wanIp ?? null,
        },
      ]
      this.mockRevision(patch)

      return null
    },
    'device.set-kind': async params => {
      await pauseFor(1000)

      const base = `/wg/subnets/${replaceSlashes(params.subnet)}/clients/${params.ip}`
      const auto = params.kind === 'server'
      const patch: ReplaceOperation<string | boolean>[] = [
        { op: PatchOp.REPLACE, path: `${base}/kind`, value: params.kind },
        { op: PatchOp.REPLACE, path: `${base}/allowDnsInjection`, value: auto },
        {
          op: PatchOp.REPLACE,
          path: `${base}/allowAutoPortForward`,
          value: auto,
        },
      ]
      this.mockRevision(patch)

      return null
    },
    'dns.add': async params => {
      await pauseFor(1000)

      const name = dnsName(params.name)
      const type = params.type.toUpperCase()
      const value = dnsValue(type, params.value)
      const records = this.snapshot.value.wg.subnets[params.subnet]?.dnsRecords
      if (
        records?.some(
          r =>
            dnsName(r.name) === name &&
            r.type === type &&
            dnsValue(type, r.value) === value,
        )
      ) {
        throw new Error(
          `${params.name} already has a ${type} record with value ${params.value}`,
        )
      }

      const patch: AddOperation<T.Tunnel.DnsRecordEntry>[] = [
        {
          op: PatchOp.ADD,
          path: `/wg/subnets/${replaceSlashes(params.subnet)}/dnsRecords/-`,
          value: { name, type, value, ttl: params.ttl ?? 300, source: null },
        },
      ]
      this.mockRevision(patch)

      return null
    },
    'dns.remove': async params => {
      await pauseFor(1000)

      const records = this.snapshot.value.wg.subnets[params.subnet]?.dnsRecords
      if (!records) return null

      const name = dnsName(params.name)
      const type = params.type?.toUpperCase()
      const remaining = records.filter(
        r => dnsName(r.name) !== name || (type && r.type !== type),
      )
      if (remaining.length !== records.length) {
        this.mockRevision([
          {
            op: PatchOp.REPLACE,
            path: `/wg/subnets/${replaceSlashes(params.subnet)}/dnsRecords`,
            value: remaining,
          },
        ])
      }

      return null
    },
    'port-forward.add': async params => {
      await pauseFor(1000)

      // The external IP is fixed server-side to the target device's WAN.
      const source = `${this.deviceWan(params.target)}:${params.externalPort}`
      const existing = this.snapshot.value.portForwards[source]

      if (params.sni?.length) {
        const routes: { [hostname: string]: T.Tunnel.SniRoute } =
          existing?.kind === 'sni' ? { ...existing.routes } : {}

        for (const hostname of params.sni ?? []) {
          routes[hostname] = {
            target: params.target,
            label: params.label || null,
            enabled: true,
            auto: false,
          }
        }

        const value: T.Tunnel.PortForward = {
          kind: 'sni',
          routes,
          fallback: null,
        }
        this.mockRevision([
          {
            op: existing ? PatchOp.REPLACE : PatchOp.ADD,
            path: `/portForwards/${source}`,
            value,
          },
        ])
      } else {
        const value: T.Tunnel.PortForward = {
          kind: 'dnat',
          target: params.target,
          label: params.label || null,
          enabled: true,
          count: params.count ?? 1,
          auto: false,
        }
        this.mockRevision([
          {
            op: existing ? PatchOp.REPLACE : PatchOp.ADD,
            path: `/portForwards/${source}`,
            value,
          },
        ])
      }

      return null
    },
    'port-forward.update-label': async params => {
      await pauseFor(1000)

      const entry = this.snapshot.value.portForwards[params.source]
      if (!entry) return null

      if (params.hostname && entry.kind === 'sni') {
        if (!entry.routes[params.hostname]) return null
        this.mockRevision([
          {
            op: PatchOp.REPLACE,
            path: `/portForwards/${params.source}/routes/${params.hostname}/label`,
            value: params.label,
          },
        ])
      } else if (entry.kind === 'dnat') {
        this.mockRevision([
          {
            op: PatchOp.REPLACE,
            path: `/portForwards/${params.source}/label`,
            value: params.label,
          },
        ])
      }

      return null
    },
    'port-forward.set-enabled': async params => {
      await pauseFor(1000)

      const entry = this.snapshot.value.portForwards[params.source]
      if (!entry) return null

      if (params.hostname && entry.kind === 'sni') {
        if (!entry.routes[params.hostname]) return null
        this.mockRevision([
          {
            op: PatchOp.REPLACE,
            path: `/portForwards/${params.source}/routes/${params.hostname}/enabled`,
            value: params.enabled,
          },
        ])
      } else if (entry.kind === 'dnat') {
        this.mockRevision([
          {
            op: PatchOp.REPLACE,
            path: `/portForwards/${params.source}/enabled`,
            value: params.enabled,
          },
        ])
      }

      return null
    },
    'port-forward.remove': async params => {
      await pauseFor(1000)

      const entry = this.snapshot.value.portForwards[params.source]
      if (!entry) return null

      const path = `/portForwards/${params.source}`
      const { hostname } = params
      this.mockRevision([
        {
          op: PatchOp.REMOVE,
          path:
            hostname &&
            entry.kind === 'sni' &&
            Object.keys(entry.routes).some(route => route !== hostname)
              ? `${path}/routes/${hostname}`
              : path,
        },
      ])

      return null
    },
    'pinhole.add': async params => {
      await pauseFor(1000)

      const [existing] = this.pinholeKeys(params)
      if (existing) {
        throw new Error(
          `A pinhole at ${existing} already exists; remove it before adding it again`,
        )
      }
      const key = `[${params.gua}]:${params.externalPort}`
      const value: T.Tunnel.Pinhole = {
        label: params.label || null,
        enabled: true,
        count: params.count ?? 1,
        internalPort: params.internalPort ?? null,
        auto: false,
      }
      this.mockRevision([{ op: PatchOp.ADD, path: `/pinholes6/${key}`, value }])

      return null
    },
    'pinhole.update-label': async params => {
      await pauseFor(1000)

      for (const key of this.pinholeKeys(params)) {
        this.mockRevision([
          {
            op: PatchOp.REPLACE,
            path: `/pinholes6/${key}/label`,
            value: params.label,
          },
        ])
      }

      return null
    },
    'pinhole.set-enabled': async params => {
      await pauseFor(1000)

      for (const key of this.pinholeKeys(params)) {
        this.mockRevision([
          {
            op: PatchOp.REPLACE,
            path: `/pinholes6/${key}/enabled`,
            value: params.enabled,
          },
        ])
      }

      return null
    },
    'pinhole.remove': async params => {
      await pauseFor(1000)

      for (const key of this.pinholeKeys(params)) {
        this.mockRevision([{ op: PatchOp.REMOVE, path: `/pinholes6/${key}` }])
      }

      return null
    },
    'http-redirect.set-enabled': async params => {
      await pauseFor(1000)

      const disabled = new Set(this.snapshot.value.httpRedirects.disabled)
      if (params.enabled) {
        disabled.delete(params.ip)
      } else {
        disabled.add(params.ip)
      }

      const patch: ReplaceOperation<string[]>[] = [
        {
          op: PatchOp.REPLACE,
          path: `/httpRedirects/disabled`,
          value: [...disabled],
        },
      ]
      this.mockRevision(patch)

      return null
    },
    'subnet.set-ipv6': async params => {
      await pauseFor(1000)

      const patch: ReplaceOperation<string | null>[] = [
        {
          op: PatchOp.REPLACE,
          path: `/wg/subnets/${replaceSlashes(params.subnet)}/ipv6`,
          value: params.prefix ?? null,
        },
      ]
      this.mockRevision(patch)

      return null
    },
    restart: async () => {
      await pauseFor(1000)
      return null
    },
    'update.check': async () => {
      await pauseFor(1000)
      return {
        status: 'update-available',
        installed: '1.5.0',
        candidate: '1.5.1',
      }
    },
    'update.apply': async () => {
      await pauseFor(2000)
      return {
        status: 'updating',
        installed: '1.5.0',
        candidate: '1.5.1',
      }
    },
    'subnet.add': async params =>
      params.subnet in this.snapshot.value.wg.subnets
        ? this.editSubnet(params)
        : this.addSubnet(params),
    'device.add': async params =>
      params.ip != null &&
      params.ip in
        (this.snapshot.value.wg.subnets[params.subnet]?.clients ?? {})
        ? this.editDevice(params as T.Tunnel.AddDeviceParams)
        : this.addDevice(params as T.Tunnel.AddDeviceParams),
  }
  readonly rpc = createRpcClient<ApiClient>(tableTransport<Api>(this.handlers))

  override watchDb$(): Observable<DatabaseUpdate<TunnelData>> {
    return defer(() => pauseFor(1000)).pipe(
      switchMap(() =>
        this.mockWsSource$.pipe(
          startWith<DatabaseUpdate<TunnelData>>(this.snapshot),
        ),
      ),
    )
  }

  async checkEnrollment(): Promise<unknown> {
    await pauseFor(1000)
    return null
  }

  /** The WAN IP a device's traffic egresses (device override > subnet > default). */
  private deviceWan(target: string): string {
    const ip = target.split(':')[0] ?? ''
    for (const subnet of Object.values(this.snapshot.value.wg.subnets)) {
      const client = subnet.clients[ip]
      if (client) return client.wanIp ?? subnet.wanIp ?? this.defaultWan()
    }
    return this.defaultWan()
  }

  private defaultWan(): string {
    const gw = Object.values(this.snapshot.value.gateways)[0]
    return gw?.ipInfo?.subnets[0]?.split('/')[0] ?? '0.0.0.0'
  }

  private mockRevision<T>(patch: Operation<T>[]): void {
    const next = { ...this.snapshot, id: this.snapshot.id + 1 }
    for (const operation of patch) applyOperation(next, operation)
    this.snapshot = next
    this.mockWsSource$.next({ id: next.id, patch })
  }

  private async addSubnet(
    params: T.Tunnel.SubnetParams & T.Tunnel.AddSubnetParams,
  ) {
    await pauseFor(1000)

    const patch: AddOperation<T.Tunnel.WgSubnetConfig>[] = [
      {
        op: PatchOp.ADD,
        path: `/wg/subnets/${replaceSlashes(params.subnet)}`,
        value: {
          name: params.name,
          clients: {},
          dns: { type: 'default' },
          wanIp: null,
          ipv6: null,
          dnsRecords: [],
        },
      },
    ]
    this.mockRevision(patch)

    return null
  }
  private async editSubnet(
    params: T.Tunnel.SubnetParams & T.Tunnel.AddSubnetParams,
  ) {
    await pauseFor(1000)

    const patch: ReplaceOperation<string>[] = [
      {
        op: PatchOp.REPLACE,
        path: `/wg/subnets/${replaceSlashes(params.subnet)}/name`,
        value: params.name,
      },
    ]
    this.mockRevision(patch)

    return null
  }
  private async addDevice(params: T.Tunnel.AddDeviceParams) {
    await pauseFor(1000)

    const patch: AddOperation<T.Tunnel.WgConfig>[] = [
      {
        op: PatchOp.ADD,
        path: `/wg/subnets/${replaceSlashes(params.subnet)}/clients/${params.ip}`,
        value: {
          name: params.name,
          key: '',
          psk: '',
          kind: params.kind,
          allowDnsInjection: params.kind === 'server',
          allowAutoPortForward: params.kind === 'server',
          wanIp: null,
        },
      },
    ]
    this.mockRevision(patch)

    return null
  }
  private async editDevice(params: T.Tunnel.AddDeviceParams) {
    await pauseFor(1000)

    const patch: ReplaceOperation<string>[] = [
      {
        op: PatchOp.REPLACE,
        path: `/wg/subnets/${replaceSlashes(params.subnet)}/clients/${params.ip}/name`,
        value: params.name,
      },
    ]
    this.mockRevision(patch)

    return null
  }

  private pinholeKeys(params: T.Tunnel.RemovePinholeParamsInput): string[] {
    const selected = new Set([params.transport ?? ['tcp', 'udp']].flat())
    return Object.keys(this.snapshot.value.pinholes6).filter(key => {
      const { address, transport } = parseForwardKey(key)
      return (
        address === `[${params.gua}]:${params.externalPort}` &&
        ((selected.has('tcp') && selected.has('udp')) ||
          (selected.size === transport.length &&
            transport.every(p => selected.has(p))))
      )
    })
  }
}

function dnsName(name: string): string {
  return name.replace(/\.$/, '').toLowerCase()
}

function dnsValue(type: string, value: string): string {
  if (type === 'AAAA') {
    return new URL(`http://[${value}]/`).hostname.slice(1, -1)
  }
  return type === 'CNAME' ? dnsName(value) : value
}

function replaceSlashes(val: string) {
  return val.replace(new RegExp('/', 'g'), '~1')
}

const MOCK_CONFIG = `# StartTunnel config for Phone

[Interface]
Address = 10.59.0.3/24
PrivateKey = 4K68mdpQWdEz/FpdVuRoZYgWpQgpW63J9GFzn+iOulQ=
DNS = 10.59.0.1

[Peer]
PublicKey = MQBiYHxAj7u8paj3L4w4uav3P/9YBPbaN4gkWn90SSs=
PresharedKey = 2JIBoK+Bxe7MJzX9zV+lFjqHxLTvehLp3piEROaNJjw=
AllowedIPs = 10.59.0.0/24
Endpoint = 203.0.113.42:51820
PersistentKeepalive = 25`

async function mockConfig(endpoint?: string | null): Promise<string> {
  await pauseFor(1000)

  endpoint ??= '203.0.113.42'
  const host =
    endpoint.includes(':') && !endpoint.startsWith('[')
      ? `[${endpoint}]`
      : endpoint
  return MOCK_CONFIG.replace('203.0.113.42:51820', `${host}:51820`)
}
