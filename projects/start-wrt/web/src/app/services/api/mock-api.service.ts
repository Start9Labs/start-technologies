import type { Api, RpcParamType, RpcReturnType } from './bindings'
import { inject, Injectable } from '@angular/core'
import type { RpcStreamOptions } from '@start9labs/start-core'
import { pauseFor, RPCErrorDetails, RpcError } from '@start9labs/shared'
import { GIT_HASH } from 'src/app/utils/workspace-config'
import {
  ApiService,
  ConfigCheck,
  ExecReq,
  ExecRes,
  GetFileReq,
  GetFileRes,
  GetUciReq,
  GetUciRes,
  LoginReq,
  SystemInfoRes,
  SetFileReq,
  SetUciReq,
  SetUciRes,
  VersionInfo,
  SystemUpdateReq,
  SystemUpdateStream,
  LogsFollowStream,
  SetPasswordReq,
  SetPreferencesReq,
  VpnServer,
  VpnServerDeleteArgs,
  VpnServerPeerAddArgs,
  VpnServerPeerAddResponse,
  VpnServerPeerDeleteArgs,
  VpnServerPeerRenameArgs,
  VpnServerSetArgs,
  VpnServers,
  WifiConfig,
  WifiBlackoutSetReq,
  WifiBlackoutSetResult,
  ScheduleWindow,
  ProfileId,
  ProfileDeleteParams,
  ProfileDeleteResult,
  ProfileIdOpt,
  SecurityProfile,
  ProfileCreateInput,
  ProfileUpdateInput,
  CheckInitializedRes,
  SetInitialPasswordReq,
  AdoptApplyReq,
  AdoptApplyRes,
  AdoptStatusRes,
  SetupStatusRes,
  SetupFlashReq,
  SetupFlashStream,
  LogEntry,
  LogsResponse,
  DeviceFromApi,
  DeviceUpdateReq,
  InjectedDnsRecordFromApi,
  DeviceDataUsageReq,
  DataUsagePointFromApi,
  LanIpv4Response,
  LanIpv4SetRequest,
  LanIpv6Response,
  LanIpv6SetRequest,
  WanIpv4Response,
  WanIpv4SetRequest,
  WanIpv6Response,
  WanIpv6SetRequest,
  WanMacResponse,
  WanMacSetRequest,
  WanDnsResponse,
  WanDnsSetRequest,
  WanDdnsResponse,
  WanDdnsSetRequest,
  PublishedPortFromApi,
  PublishedPortsSetRequest,
  PublishedPortsSetResult,
  AutomaticPortUseFromApi,
  OutboundVpn,
  OutboundVpnCreateRequest,
  OutboundVpnCreateResponse,
  OutboundVpnUpdateRequest,
  OutboundVpnDeleteRequest,
  OutboundVpnSetEnabledRequest,
  EthernetConfig,
  EthernetSetConfig,
  EthernetSetResult,
  WifiSetResult,
  WifiRegulatory,
  SshKeyFromApi,
  SshKeysAddRequest,
  SshKeysDeleteRequest,
  ActivityEntry,
  ActivityListParams,
  ActivityListResponse,
  BackupCreateRes,
  BackupRestoreRes,
  DiagnosticsCreateRes,
  WanOverlap,
  AccessPoint,
  AccessPointAdopt,
  AccessPointAdopted,
  AccessPointCandidate,
  AccessPointSetPorts,
  AccessPointUpdate,
  AdoptionCode,
} from './api.service'
import { DhcpHostSection, UciFile, UciSection } from './types'
import { dhcpLanSlaacDhcpv6 } from 'src/app/routes/lan/routes/ipv6/uci/mocks'
import { configDnsServers } from 'src/app/routes/outbound/utils'
import { windowsCover } from 'src/app/utils/schedule'
import { VPN_PEERS_WOULD_BREAK_CODE } from 'src/app/services/vpn-peers'
import {
  generateMockDataUsage,
  getMockArpOutput,
  MOCK_DEVICE_DEFS,
  mockDhcpHosts,
  mockDhcpLeasesOutput,
} from 'src/app/routes/devices/uci/mocks'

// Mirrors the backend's bonding: every channel in the block must be listed.
function mockWidths(band: string, channel: number, listed: number[]): number[] {
  const blocks = [40, 80, 160].map(width => {
    const span = width / 20
    if (band === '2g') {
      return span === 2
        ? [channel, channel < 7 ? channel + 4 : channel - 4]
        : []
    }
    const base = channel >= 149 ? 149 : 36
    const start = base + Math.floor((channel - base) / 4 / span) * span * 4
    return Array.from({ length: span }, (_, i) => start + i * 4)
  })
  return [
    20,
    ...[40, 80, 160].filter(
      (_, i) => blocks[i].length && blocks[i].every(c => listed.includes(c)),
    ),
  ]
}

@Injectable({
  providedIn: 'root',
})
export class MockApiService extends ApiService {
  async login(params: LoginReq): Promise<RpcReturnType<Api, 'auth.login'>> {
    await pauseFor(250)

    return null
  }

  async checkEnrollment(): Promise<unknown> {
    await pauseFor(1000)
    return null
  }

  async logout(): Promise<RpcReturnType<Api, 'auth.logout'>> {
    await pauseFor(250)

    return null
  }

  async setTimezone(params: { timezone: string }): Promise<null> {
    this.mockSystemInfo.timezone = params.timezone
    return null
  }

  async getTimezones(): Promise<string[]> {
    return [
      'UTC',
      'America/Chicago',
      'America/Denver',
      'America/Los_Angeles',
      'America/New_York',
      'Europe/London',
      'Europe/Paris',
    ]
  }

  async exec(params: ExecReq): Promise<ExecRes> {
    await pauseFor(250)

    // Handle specific commands for device discovery
    if (params.command === 'ip' && params.args[0] === 'neigh') {
      // Check WAN and LAN IPv6 status to determine which addresses to show
      const wanIpv6Enabled = this.isWanIpv6Enabled()
      const lanIpv6Enabled = this.isLanIpv6Enabled()

      return {
        exitCode: 0,
        stdout: getMockArpOutput(wanIpv6Enabled, lanIpv6Enabled),
        stderr: '',
      }
    }

    if (params.command === 'cat' && params.args[0] === '/tmp/dhcp.leases') {
      return {
        exitCode: 0,
        stdout: mockDhcpLeasesOutput,
        stderr: '',
      }
    }

    // Handle service restart commands
    if (
      params.command === '/etc/init.d/firewall' ||
      params.command === '/etc/init.d/dnsmasq' ||
      params.command === '/etc/init.d/network' ||
      params.command === '/etc/init.d/ddns'
    ) {
      return {
        exitCode: 0,
        stdout: '',
        stderr: '',
      }
    }

    // Handle ubus calls for WAN status
    if (
      params.command === 'ubus' &&
      params.args[0] === 'call' &&
      params.args[1] === 'network.interface.wan'
    ) {
      return {
        exitCode: 0,
        stdout: JSON.stringify({
          'ipv4-address': this.mockWanIpv4.assigned_ip
            ? [{ address: this.mockWanIpv4.assigned_ip, mask: 24 }]
            : [],
          'ipv6-address': this.mockWanIpv6.assigned_ipv6
            ? [{ address: this.mockWanIpv6.assigned_ipv6, mask: 64 }]
            : [],
        }),
        stderr: '',
      }
    }

    return {
      exitCode: 0,
      stdout: 'success',
      stderr: '',
    }
  }

  async getFile(params: GetFileReq): Promise<GetFileRes> {
    await pauseFor(250)
    return {
      modified: new Date().toISOString(),
      contents: '',
    }
  }

  async setFile(params: SetFileReq): Promise<null> {
    await pauseFor(250)
    return null
  }

  async getUci(params: GetUciReq): Promise<GetUciRes> {
    await pauseFor(250)

    return Object.fromEntries(
      params.names.map(name => [
        name,
        {
          modified: mockUci[name].modified,
          sections: mockUci[name].sections.map(({ type, ...section }) => ({
            ...section,
            ty: type,
          })),
        },
      ]),
    )
  }

  async setUci(params: SetUciReq): Promise<SetUciRes> {
    await pauseFor(250)

    const isoString = new Date().toISOString()

    for (const name of Object.keys(params)) {
      if (mockUci[name]) {
        mockUci[name] = {
          sections: params[name].sections.map(({ ty, ...section }) => ({
            ...section,
            type: ty,
          })),
          modified: isoString,
        } as UciFile<UciSection>
      }
    }

    return Object.fromEntries(
      Object.keys(params).map(name => [name, isoString]),
    )
  }

  /** `mock:adopt` in localStorage: `guest`, or `readdress` for a LAN that adopting moves. */
  private readonly adoptScenario = localStorage.getItem('mock:adopt')

  /** `mock:wifi` set to `none` in localStorage: a router without a Wi-Fi radio. */
  private readonly noWifiRadio = localStorage.getItem('mock:wifi') === 'none'

  private mockSystemInfo: SystemInfoRes = {
    version: '1.4.0',
    // Echo the bundle's own stamp so mock mode never trips stale-UI detection.
    gitHash: inject(GIT_HASH),
    language: 'en_US',
    date: new Date().toISOString(),
    theme: 'system',
    remoteAccess: 'never',
    timezone: Intl.DateTimeFormat().resolvedOptions().timeZone,
    imageInstall: !this.adoptScenario,
  }

  async systemInfo(_timeout?: number): Promise<SystemInfoRes> {
    await pauseFor(250)
    return { ...this.mockSystemInfo, date: new Date().toISOString() }
  }

  async profilesWanOverlaps(): Promise<WanOverlap[]> {
    await pauseFor(100)
    return []
  }

  async configCheck(): Promise<ConfigCheck> {
    await pauseFor(100)
    return { findings: [] }
  }

  async systemNewerVersions(): Promise<VersionInfo[]> {
    await pauseFor(250)

    return [
      {
        version: '1.4.1',
        releaseNotes: `## Fixes

- Stability improvements for Wi-Fi and VPN connections
- Translation updates

## Security

- Updated OpenWrt packages`,
      },
      {
        version: '1.5.0',
        releaseNotes: `## What's New

- Interface refinements throughout
- Faster startup after a reboot`,
      },
    ]
  }

  async systemUpdate(
    params: SystemUpdateReq,
    options?: RpcStreamOptions,
  ): Promise<SystemUpdateStream> {
    await pauseFor(500, options?.signal)
    const target = params.targetVersion ?? '1.5.0'
    this.mockSystemInfo.version = target
    this.mockAccessPoints.forEach(s => {
      s.behind = s.needsUpdate || s.version !== target
      s.newer = false
    })
    return {
      initial: { target, progress: null },
      items: (async function* () {
        options?.signal?.throwIfAborted()
        yield { overall: true, phases: [] }
        options?.signal?.throwIfAborted()
        return null
      })(),
    }
  }

  async systemRestart(): Promise<null> {
    await pauseFor(250)
    return null
  }

  async setPassword(params: SetPasswordReq): Promise<null> {
    await pauseFor(250)
    // Mock validation - in real implementation, backend validates old password
    if (params.oldPassword === '') {
      throw new Error('Invalid old password')
    }
    return null
  }

  async setPreferences(params: SetPreferencesReq): Promise<null> {
    await pauseFor(250)
    if (params.language !== undefined)
      this.mockSystemInfo.language = params.language
    if (params.theme !== undefined) this.mockSystemInfo.theme = params.theme
    if (params.remoteAccess !== undefined) {
      this.mockSystemInfo.remoteAccess = params.remoteAccess
      this.logActivity(
        'system',
        'remote-access',
        `Updated remote access to '${params.remoteAccess}'`,
      )
    }
    return null
  }

  private mockVpnServers: VpnServer[] = this.loadVpnServers()
  private mockNextIpCounter = this.loadIpCounter()

  private loadVpnServers(): VpnServer[] {
    const stored = localStorage.getItem('mock:vpn-servers')
    if (stored) {
      try {
        return JSON.parse(stored)
      } catch {}
    }
    return [
      {
        profile: 'lan',
        label: 'Home',
        enabled: true,
        listen_port: 51820,
        endpoint: 'myhost.dyndns.org',
        public_key: 'xY5zA7bC9daB3dE5fG7hI9jK1lM3nO5pQ7rS9tU1vW3=',
        server_address: '192.168.1.1',
        peers: [
          {
            name: 'Phone',
            ip: '192.168.1.200',
            public_key: '2JIBoK+Bxe7MJzX9zV+lFjqHxLTvehLp3piEROaNJjw=',
          },
          {
            name: 'Laptop',
            ip: '192.168.1.201',
            public_key: 'bZIOgRYRGTX9x0OQsN1K+R63EhT2Pgo0WzYatTmzdDU=',
          },
        ],
      },
      {
        profile: 'guest',
        label: 'Friends',
        enabled: false,
        listen_port: 51821,
        endpoint: '100.65.227.234',
        public_key: 'aB3dE5fG7hI9jK1lM3nO5pQ7rS9tU1vW3xY5zA7bC9d=',
        server_address: '192.168.2.1',
        peers: [],
      },
    ]
  }

  private loadIpCounter(): number {
    const stored = localStorage.getItem('mock:vpn-ip-counter')
    return stored ? parseInt(stored, 10) : 202
  }

  private persistVpnServers(): void {
    localStorage.setItem(
      'mock:vpn-servers',
      JSON.stringify(this.mockVpnServers),
    )
  }

  private persistIpCounter(): void {
    localStorage.setItem('mock:vpn-ip-counter', String(this.mockNextIpCounter))
  }

  async vpnServerList(): Promise<VpnServers> {
    await pauseFor(250)
    return { servers: this.mockVpnServers }
  }

  async vpnServerSet(params: VpnServerSetArgs): Promise<null> {
    await pauseFor(250)
    const existingIndex = this.mockVpnServers.findIndex(
      s => s.profile === params.profile,
    )
    if (existingIndex >= 0) {
      this.mockVpnServers = this.mockVpnServers.map((s, i) =>
        i === existingIndex
          ? { ...s, ...params.config, public_key: s.public_key }
          : s,
      )
    } else {
      const profile = this.mockProfiles.find(
        p => p.interface === params.profile,
      )
      this.mockVpnServers = [
        ...this.mockVpnServers,
        {
          profile: params.profile,
          ...params.config,
          public_key: 'mock' + btoa(String(Date.now())).slice(0, 40) + '=',
          server_address: profile?.gateway_ip ?? '192.168.1.1',
          peers: [],
        },
      ]
    }
    this.persistVpnServers()
    this.logActivity(
      'vpn-server',
      existingIndex >= 0 ? 'updated' : 'created',
      `${existingIndex >= 0 ? 'Updated' : 'Created'} inbound VPN '${params.config.label}'`,
    )
    return null
  }

  async vpnServerDelete(params: VpnServerDeleteArgs): Promise<null> {
    await pauseFor(250)
    const deleted = this.mockVpnServers.find(s => s.profile === params.profile)
    this.mockVpnServers = this.mockVpnServers.filter(
      s => s.profile !== params.profile,
    )
    this.persistVpnServers()
    if (deleted)
      this.logActivity(
        'vpn-server',
        'deleted',
        `Deleted inbound VPN '${deleted.label}'`,
      )
    return null
  }

  async vpnServerPeerAdd(
    params: VpnServerPeerAddArgs,
  ): Promise<VpnServerPeerAddResponse> {
    await pauseFor(250)
    const server = this.mockVpnServers.find(s => s.profile === params.profile)
    const generatedKey =
      params.peer.public_key || btoa(String(Date.now())).slice(0, 40) + '='
    const ip =
      params.peer.ip ||
      `${server?.server_address.replace(/\.\d+$/, '')}.${this.mockNextIpCounter++}`
    this.persistIpCounter()
    const peer = { ...params.peer, public_key: generatedKey, ip }
    this.mockVpnServers = this.mockVpnServers.map(s =>
      s.profile === params.profile ? { ...s, peers: [...s.peers, peer] } : s,
    )
    this.persistVpnServers()
    this.logActivity(
      'vpn-server',
      'updated',
      `Added peer '${params.peer.name}' to inbound VPN`,
    )
    return {
      public_key: generatedKey,
      ip,
      client_config: `[Interface]\nPrivateKey = ${params.peer.public_key ? '<PRIVATE_KEY>' : 'MOCK_PRIVATE_KEY'}\nAddress = ${ip}/32\nDNS = ${server?.server_address.replace(/\.\d+$/, '.1') ?? '192.168.1.1'}\n\n[Peer]\nPublicKey = ${server?.public_key ?? 'mockServerKey'}\nPresharedKey = MOCK_PRESHARED_KEY\nEndpoint = ${server?.endpoint ?? 'mock'}:${server?.listen_port ?? 51820}\nAllowedIPs = ${params.peer.route_all ? '0.0.0.0/0, ::/0' : (server?.server_address.replace(/\.\d+$/, '.0/24') ?? '192.168.1.0/24')}`,
    }
  }

  async vpnServerPeerDelete(params: VpnServerPeerDeleteArgs): Promise<null> {
    await pauseFor(250)
    const server = this.mockVpnServers.find(s => s.profile === params.profile)
    const peer = server?.peers.find(p => p.public_key === params.public_key)
    this.mockVpnServers = this.mockVpnServers.map(s =>
      s.profile === params.profile
        ? {
            ...s,
            peers: s.peers.filter(p => p.public_key !== params.public_key),
          }
        : s,
    )
    this.persistVpnServers()
    if (peer)
      this.logActivity(
        'vpn-server',
        'updated',
        `Removed peer '${peer.name}' from inbound VPN`,
      )
    return null
  }

  async vpnServerPeerRename(params: VpnServerPeerRenameArgs): Promise<null> {
    await pauseFor(250)
    const server = this.mockVpnServers.find(s => s.profile === params.profile)
    const peer = server?.peers.find(p => p.public_key === params.public_key)
    if (!peer) throw new Error(`Peer ${params.public_key} not found`)
    this.mockVpnServers = this.mockVpnServers.map(s =>
      s.profile === params.profile
        ? {
            ...s,
            peers: s.peers.map(p =>
              p.public_key === params.public_key
                ? { ...p, name: params.name }
                : p,
            ),
          }
        : s,
    )
    this.persistVpnServers()
    this.logActivity(
      'vpn-server',
      'updated',
      `Renamed peer to '${params.name}' on inbound VPN`,
    )
    return null
  }

  async vpnServerPeerSetDnsInjection(
    params: RpcParamType<Api, 'vpn-server.peer-set-dns-injection'>,
  ): Promise<RpcReturnType<Api, 'vpn-server.peer-set-dns-injection'>> {
    await pauseFor(250)
    const allow_dns_injection = params.allow || undefined
    this.mockVpnServers = this.mockVpnServers.map(s =>
      s.profile === params.profile
        ? {
            ...s,
            peers: s.peers.map(p =>
              p.public_key === params.public_key
                ? { ...p, allow_dns_injection }
                : p,
            ),
          }
        : s,
    )
    this.persistVpnServers()
    this.logActivity(
      'vpn-server',
      'peer-dns-injection',
      `${params.allow ? 'Enabled' : 'Disabled'} DNS injection for inbound VPN peer`,
    )
    return null
  }

  private mockWifi: WifiConfig = {
    ssid: 'Home',
    broadcastSeparately: false,
    country: 'US',
    radios: {
      default_radio0: {
        band: '2g',
        channel: 'auto',
        width: 20,
        enabled: true,
        broadcast: true,
      },
      default_radio1: {
        band: '5g',
        channel: 'auto',
        width: 80,
        enabled: true,
        broadcast: true,
      },
    },
    passwords: [
      {
        label: 'Home Network',
        profile: null,
        password: 'password123',
      },
      {
        label: 'Kids',
        profile: {
          fullname: 'Children',
          interface: 'kids',
          vlan_tag: 102,
        },
        password: 'Dn7cXfHs4uEgAw2R',
      },
      {
        label: 'Guest Wi-Fi',
        profile: {
          fullname: 'Guest',
          interface: 'guest',
          vlan_tag: 100,
        },
        password: 'guestpass456',
      },
      {
        label: 'Smart Home',
        profile: {
          fullname: 'Smart Devices',
          interface: 'iot',
          vlan_tag: 101,
        },
        password: 'Ym9pVtKe6jQrZh3F',
      },
    ],
  }

  private get wifiConfig(): WifiConfig {
    if (this.noWifiRadio) {
      return {
        ssid: '',
        broadcastSeparately: false,
        country: null,
        radios: {},
        passwords: [],
      }
    }
    return this.mockWifi
  }

  async wifiGet(): Promise<WifiConfig> {
    await pauseFor(250)
    return structuredClone(this.wifiConfig)
  }

  async wifiSet(params: WifiConfig): Promise<WifiSetResult> {
    await pauseFor(250)
    if (this.noWifiRadio) {
      throw new RpcError({
        code: 38,
        message: 'Invalid Request',
        data: { details: 'this router has no Wi-Fi radio' },
      } as RPCErrorDetails)
    }
    if (params.preview) return { leavingProfile: [] }
    this.mockWifi = structuredClone(params)
    this.logActivity(
      'wifi',
      'updated',
      `Updated WiFi settings (SSID: '${params.ssid}')`,
    )
    return { leavingProfile: [] }
  }

  private mockBlackoutWindows: ScheduleWindow[] = [
    {
      startTime: '9:00',
      endTime: '15:00',
      days: [false, true, true, true, true, true, false],
    },
    {
      // Crosses midnight (end < start): renders as a head + tail per night.
      startTime: '23:00',
      endTime: '06:00',
      days: [true, true, true, true, true, true, true],
    },
  ]

  async wifiRegulatory(): Promise<WifiRegulatory> {
    await pauseFor(100)
    const { country } = this.mockWifi
    const channels24 =
      country === null || country === 'US'
        ? [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]
        : [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13]
    // The AW7916-NPD's FCC grant leaves out 52-144.
    const channels5 =
      country === null
        ? [36, 40, 44, 48]
        : country === 'US'
          ? [36, 40, 44, 48, 149, 153, 157, 161, 165]
          : [
              36, 40, 44, 48, 52, 56, 60, 64, 100, 104, 108, 112, 116, 120, 124,
              128, 132, 136, 140, 144, 149, 153, 157, 161, 165,
            ]
    return {
      countries: ['CA', 'CR', 'DE', 'FR', 'GB', 'MX', 'US'],
      bands: {
        '2g': {
          channels: channels24.map(channel => ({
            channel,
            widths: mockWidths('2g', channel, channels24),
          })),
          autoWidths: [20, 40],
        },
        '5g': {
          channels: channels5.map(channel => ({
            channel,
            widths: mockWidths('5g', channel, channels5),
          })),
          autoWidths: [20, 40, 80],
        },
      },
    }
  }

  async wifiGeneratePassword(): Promise<string> {
    await pauseFor(100)
    const chars = 'abcdefghijkmnopqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789'
    const bytes = crypto.getRandomValues(new Uint8Array(16))
    return Array.from(bytes, b => chars[b % chars.length]).join('')
  }

  async wifiBlackoutGet(): Promise<ScheduleWindow[]> {
    await pauseFor(250)
    return structuredClone(this.mockBlackoutWindows)
  }

  async wifiBlackoutSet({
    windows,
    confirmImmediateBlackout,
  }: WifiBlackoutSetReq): Promise<WifiBlackoutSetResult> {
    await pauseFor(250)
    if (!confirmImmediateBlackout) {
      const now = new Date()
      const minute =
        (now.getDay() * 24 + now.getHours()) * 60 + now.getMinutes()
      return { pendingImmediateBlackout: windowsCover(windows, minute) }
    }
    this.mockBlackoutWindows = structuredClone(windows)
    this.logActivity(
      'wifi',
      'updated',
      `Updated WiFi blackout schedule (${windows.length} window${windows.length !== 1 ? 's' : ''})`,
    )
    return { pendingImmediateBlackout: false }
  }

  private mockProfiles: SecurityProfile[] = [
    {
      fullname: 'Admin',
      interface: 'lan',
      vlan_tag: 1,
      gateway_ip: '192.168.1.1',
      outbound: 'wg_mullvad',
      lan_access: 'ALL',
      wan_access: 'ALL',
      access_to_new_profiles: true,
      owns_lan: true,
      dns_source: 'vpn',
      dns_override: [],
    },
    {
      fullname: 'Children',
      interface: 'kids',
      vlan_tag: 102,
      gateway_ip: '192.168.4.1',
      outbound: 'wan',
      lan_access: 'SAME_PROFILE',
      wan_access: 'ALL',
      access_to_new_profiles: false,
      owns_lan: false,
      dns_override: [
        { address: '1.1.1.3', ssl: true },
        { address: '1.0.0.3', ssl: false },
      ],
      dns_source: 'custom',
    },
    {
      fullname: 'Guest',
      interface: 'guest',
      vlan_tag: 100,
      gateway_ip: '192.168.2.1',
      outbound: 'wg_proton',
      lan_access: 'SAME_PROFILE',
      wan_access: { blacklist: ['192.0.2.0/24', '198.51.100.0/24'] },
      access_to_new_profiles: false,
      owns_lan: false,
      dns_source: 'vpn',
      dns_override: [],
    },
    {
      fullname: 'Smart Devices',
      interface: 'iot',
      vlan_tag: 101,
      gateway_ip: '192.168.3.1',
      outbound: 'wan',
      lan_access: 'SAME_PROFILE',
      wan_access: { whitelist: ['1.1.1.1', '8.8.8.8', '9.9.9.9'] },
      access_to_new_profiles: false,
      owns_lan: false,
      dns_source: 'system',
      dns_override: [],
    },
  ]

  async profilesList(): Promise<ProfileId[]> {
    await pauseFor(250)
    return this.mockProfiles.map(p => ({
      fullname: p.fullname,
      interface: p.interface,
      vlan_tag: p.vlan_tag,
    }))
  }

  async profileGet(params: ProfileIdOpt): Promise<SecurityProfile> {
    await pauseFor(250)
    return structuredClone(this.profileFromQuery(params))
  }

  private findProfile(params: ProfileIdOpt): SecurityProfile | undefined {
    return this.mockProfiles.find(
      p =>
        (params.fullname == null || p.fullname === params.fullname) &&
        (params.interface == null || p.interface === params.interface) &&
        (params.vlan_tag == null || p.vlan_tag === params.vlan_tag),
    )
  }

  private profileFromQuery(params: ProfileIdOpt): SecurityProfile {
    const profile = this.findProfile(params)
    if (!profile) throw new Error('Profile not found')
    return profile
  }

  private grantsAccessToNewProfiles(params: ProfileCreateInput): boolean {
    if (params.lan_access === 'ALL') return true
    if (params.lan_access === 'SAME_PROFILE') return false
    return params.access_to_new_profiles
  }

  private resolveLanAccess(
    access: ProfileCreateInput['lan_access'],
  ): SecurityProfile['lan_access'] {
    if (typeof access === 'string') return access
    return {
      other_profiles: access.other_profiles.map(query => {
        const {
          fullname,
          interface: iface,
          vlan_tag,
        } = this.profileFromQuery(query)
        return { fullname, interface: iface, vlan_tag }
      }),
    }
  }

  async profileCreate(params: ProfileCreateInput): Promise<ProfileId> {
    await pauseFor(250)

    // Opaque IDs remain independent of reusable display names.
    const taken = new Set(this.mockProfiles.map(p => p.interface))
    const randomInterface = () =>
      Array.from({ length: 5 }, () =>
        String.fromCharCode(97 + Math.floor(Math.random() * 26)),
      ).join('')
    let interface_name = randomInterface()
    while (taken.has(interface_name)) {
      interface_name = randomInterface()
    }

    const existing_tags = this.mockProfiles.map(p => p.vlan_tag)
    const vlan_tag =
      params.vlan_tag ||
      Array.from({ length: 3995 }, (_, i) => i + 101).find(
        t => !existing_tags.includes(t),
      ) ||
      101

    const newProfile: SecurityProfile = {
      fullname: params.fullname || 'Untitled',
      interface: interface_name,
      vlan_tag,
      gateway_ip: params.gateway_ip,
      outbound: params.outbound,
      lan_access: this.resolveLanAccess(params.lan_access),
      wan_access: params.wan_access,
      access_to_new_profiles: this.grantsAccessToNewProfiles(params),
      owns_lan: params.owns_lan,
      dns_override: params.dns_override ?? [],
      dns_source: this.mockDnsSource(params.outbound, params.dns_override),
    }

    const newId = {
      fullname: newProfile.fullname,
      interface: newProfile.interface,
      vlan_tag: newProfile.vlan_tag,
    }
    this.mockProfiles = [
      ...this.mockProfiles.map(p =>
        p.access_to_new_profiles &&
        typeof p.lan_access === 'object' &&
        'other_profiles' in p.lan_access
          ? {
              ...p,
              lan_access: {
                other_profiles: [...p.lan_access.other_profiles, newId],
              },
            }
          : p,
      ),
      newProfile,
    ]
    this.logActivity(
      'profile',
      'created',
      `Created profile '${newProfile.fullname}'`,
    )

    return newId
  }

  private mockDnsSource(
    outbound: string,
    dnsOverride: readonly unknown[] = [],
  ): string {
    if (dnsOverride.length) return 'custom'
    if (outbound === 'wan') return 'system'
    return this.mockVpnClients.find(c => c.id === outbound)?.dns.length
      ? 'vpn'
      : 'fallback'
  }

  private guardVpnPeers(
    profile: string,
    oldAddress: string,
    newAddress: string,
    force: boolean | undefined,
  ) {
    if (oldAddress === newAddress) return
    const blockChanged =
      profile === 'lan' &&
      oldAddress.split('.').slice(0, 2).join('.') !==
        newAddress.split('.').slice(0, 2).join('.')
    const interfaces = blockChanged
      ? this.mockProfiles.map(p => p.interface)
      : [profile]
    const affected = this.mockVpnServers.filter(
      s => interfaces.includes(s.profile) && s.peers.length > 0,
    )
    if (!affected.length) return
    if (!force) {
      const total = affected.reduce((n, s) => n + s.peers.length, 0)
      const profiles = affected.map(s => s.profile).join(', ')
      throw new RpcError({
        code: VPN_PEERS_WOULD_BREAK_CODE,
        message: 'VPN Peers Would Break',
        data: {
          details: `VPN peers would break: ${total} peer(s) across profiles [${profiles}]`,
        },
      } as RPCErrorDetails)
    }
    this.mockVpnServers = this.mockVpnServers.filter(s => !affected.includes(s))
    this.persistVpnServers()
  }

  async profileUpdate(params: ProfileUpdateInput): Promise<ProfileId> {
    await pauseFor(250)

    const old = this.mockProfiles.find(
      p => p.interface === params.interface && p.vlan_tag === params.vlan_tag,
    )
    if (old)
      this.guardVpnPeers(
        params.interface,
        old.gateway_ip,
        params.gateway_ip,
        params.force,
      )
    const newFullname = params.fullname || old?.fullname || ''

    this.mockProfiles = this.mockProfiles.map(p =>
      p.interface === params.interface && p.vlan_tag === params.vlan_tag
        ? {
            ...p,
            fullname: newFullname,
            gateway_ip: params.gateway_ip,
            outbound: params.outbound,
            lan_access: this.resolveLanAccess(params.lan_access),
            wan_access: params.wan_access,
            access_to_new_profiles: this.grantsAccessToNewProfiles(params),
            owns_lan: params.owns_lan,
            dns_override: params.dns_override ?? [],
            dns_source: this.mockDnsSource(
              params.outbound,
              params.dns_override,
            ),
          }
        : p,
    )

    // Cascade fullname change to WiFi passwords and ethernet ports
    if (old && newFullname !== old.fullname) {
      this.mockWifi = {
        ...this.mockWifi,
        passwords: this.mockWifi.passwords.map(pw =>
          pw.profile?.interface === params.interface
            ? { ...pw, profile: { ...pw.profile, fullname: newFullname } }
            : pw,
        ),
      }
      this.mockEthernet = {
        ...this.mockEthernet,
        ports: Object.fromEntries(
          Object.entries(this.mockEthernet.ports).map(([name, port]) => [
            name,
            {
              ...port,
              profile:
                port.profile?.interface === params.interface
                  ? { ...port.profile, fullname: newFullname }
                  : port.profile,
            },
          ]),
        ),
      }
    }

    // Keep LAN IP in sync if this is the LAN-owning profile
    if (params.owns_lan) {
      this.mockLanIpv4 = { ...this.mockLanIpv4, address: params.gateway_ip }
    }

    this.logActivity('profile', 'updated', `Updated profile '${newFullname}'`)

    return {
      fullname: newFullname,
      interface: params.interface,
      vlan_tag: params.vlan_tag,
    }
  }

  async profileDelete(
    params: ProfileDeleteParams,
  ): Promise<ProfileDeleteResult> {
    await pauseFor(250)

    const deleted = this.findProfile(params)
    const inProfile = (ip: string | null | undefined) =>
      !!deleted && !!ip && this.mockProfileOf(ip) === deleted
    const result: ProfileDeleteResult = {
      reservations: this.mockDeviceHosts
        .filter(h => inProfile(h.options.ip))
        .map(h => ({
          mac: (h.options.mac ?? '').toUpperCase(),
          name: this.lookupDeviceByMac(h.options.mac ?? '').name,
          ipv4: h.options.ip ?? '',
        })),
      published_ports: this.mockPublishedPorts
        .filter(p => inProfile(p.device_ipv4))
        .map(p => ({
          id: p.id,
          label: p.label,
          mac: p.device_mac.toUpperCase(),
          name: this.lookupDeviceByMac(p.device_mac).name,
        })),
    }
    if (params.preview) return result

    this.mockProfiles = this.mockProfiles.filter(p => p !== deleted)

    if (deleted) {
      // Cascade: clear WiFi password profile references
      this.mockWifi = {
        ...this.mockWifi,
        passwords: this.mockWifi.passwords.map(pw =>
          pw.profile?.interface === deleted.interface
            ? { ...pw, profile: null }
            : pw,
        ),
      }

      // Cascade: reset ethernet ports to null
      this.mockEthernet = {
        ...this.mockEthernet,
        ports: Object.fromEntries(
          Object.entries(this.mockEthernet.ports).map(([name, port]) => [
            name,
            {
              ...port,
              profile:
                port.profile?.interface === deleted.interface
                  ? null
                  : port.profile,
            },
          ]),
        ),
      }

      // Cascade: remove VPN servers for this profile
      this.mockVpnServers = this.mockVpnServers.filter(
        s => s.profile !== deleted.interface,
      )
      this.persistVpnServers()

      // Cascade: delete its reservations and published ports
      const reserved = new Set(result.reservations.map(r => r.ipv4))
      const ports = new Set(result.published_ports.map(p => p.id))
      const seen = new Set<string>()
      this.mockDeviceHosts = this.mockDeviceHosts.flatMap(h => {
        const mac = h.options.mac?.toUpperCase() ?? ''
        const first = !seen.has(mac)
        seen.add(mac)
        if (!reserved.has(h.options.ip ?? '')) return [h]
        return first ? [{ ...h, options: { ...h.options, ip: undefined } }] : []
      })
      this.mockPublishedPorts = this.mockPublishedPorts.filter(
        p => !ports.has(p.id),
      )

      // Cascade: reset any profiles using this one in lan_access other_profiles
      this.mockProfiles = this.mockProfiles.map(p => {
        if (
          typeof p.lan_access === 'object' &&
          'other_profiles' in p.lan_access
        ) {
          const filtered = p.lan_access.other_profiles.filter(
            op => op.interface !== deleted.interface,
          )
          return {
            ...p,
            lan_access:
              filtered.length || p.access_to_new_profiles
                ? { other_profiles: filtered }
                : 'SAME_PROFILE',
          }
        }
        return p
      })

      this.logActivity(
        'profile',
        'deleted',
        `Deleted profile '${deleted.fullname}'`,
      )
    }
    return result
  }

  private mockSchedules: Record<string, ScheduleWindow[]> = {
    kids: [
      {
        startTime: '21:00',
        endTime: '07:00',
        days: [true, true, true, true, true, true, true],
      },
    ],
  }

  async profileScheduleGet(params: {
    interface: string
  }): Promise<ScheduleWindow[]> {
    await pauseFor(100)
    return this.mockSchedules[params.interface] || []
  }

  async profileScheduleSet(params: {
    interface: string
    windows: ScheduleWindow[]
  }): Promise<null> {
    await pauseFor(250)
    this.mockSchedules[params.interface] = params.windows
    return null
  }

  private mockInitialized = true

  async checkInitialized(): Promise<CheckInitializedRes> {
    await pauseFor(250)
    return { initialized: this.mockInitialized }
  }

  async setInitialPassword(
    params: SetInitialPasswordReq,
  ): Promise<RpcReturnType<Api, 'auth.set-initial-password'>> {
    await pauseFor(250)
    this.mockInitialized = true
    if (params.timezone) this.mockSystemInfo.timezone = params.timezone
    return null
  }

  async setupStatus(_timeout?: number): Promise<SetupStatusRes> {
    await pauseFor(250)
    return {
      setupMode: false,
      disk: { emmcFound: true, hasFirmware: true },
      guest: this.guest,
    }
  }

  private guest = !!this.adoptScenario

  async adoptStatus(): Promise<AdoptStatusRes> {
    await pauseFor(400)
    if (!this.adoptScenario) {
      throw new RpcError({
        code: 38,
        message: 'Invalid Request',
        data: {
          details:
            "this router runs the StartWRT firmware image, which is already StartWRT's",
        },
      } as RPCErrorDetails)
    }
    const lan =
      this.adoptScenario === 'readdress' ? '192.168.0.1' : '192.168.1.1'
    const readdress = this.guest && this.adoptScenario === 'readdress'
    const status = {
      mode: 'apk',
      adopted: !this.guest,
      guest: this.guest,
      currentLan: readdress ? '100.64.0.1' : lan,
      lan,
      warnings: [
        "no 'wan6' interface — the WAN page will have nothing to show",
      ],
      blocked: false,
      plan: this.guest ? 'mock-guest-plan' : 'mock-adopted-plan',
    }
    if (!this.guest) return { ...status, changes: [], conflicts: [] }
    return {
      ...status,
      changes: [
        ...(readdress
          ? [{ file: 'network', what: 'lan: static 192.168.0.1/24' }]
          : []),
        { file: 'dhcp', what: 'lan: DHCP pool enabled' },
        {
          file: 'dhcp',
          what: 'lan: the router serves IPv6 announcements and DHCPv6 (ra_management 1)',
        },
        { file: 'nlbwmon', what: 'daily archives in a persistent directory' },
        { file: 'upnpd', what: 'miniupnpd disabled' },
        {
          file: 'wireless',
          what: "radio0: stays off, with the off switch moved from 'default_radio0' to the radio",
        },
        {
          file: 'firewall',
          what: 'blocks DHCP servers and IPv6 router advertisements from other devices on the LAN; a device can be allowed to advertise on its page',
        },
        { file: 'dhcp', what: 'router.lan resolves to the router' },
        {
          file: 'firewall',
          what: "Remote Access starts at Never, which closes SSH sessions to the router's WAN address",
        },
        {
          file: 'luci',
          what: 'LuCI is served over HTTPS only; http:// addresses redirect to https://',
        },
      ],
      conflicts: [
        ...(readdress
          ? [
              {
                file: 'network',
                found: 'LAN address 100.64.0.1 is outside the private ranges',
                requirement:
                  'a LAN address inside 10.0.0.0/8, 172.16.0.0/12 or 192.168.0.0/16',
                remedy:
                  "set the LAN to a static 192.168.0.1/24 (StartWRT's default) — devices will have to reconnect, and the router moves to http://192.168.0.1/",
              },
            ]
          : []),
        {
          file: 'dhcp',
          found: 'the LAN DHCP pool is disabled (ignore 1)',
          requirement:
            'dnsmasq serving DHCP on the LAN — device discovery, reservations and profiles all depend on it',
          remedy: 'enable the LAN pool (remove `ignore 1`)',
        },
        {
          file: 'upnpd',
          found: 'miniupnpd is enabled',
          requirement:
            "StartWRT's own UPnP and PCP service, which uses the same ports",
          remedy:
            'disable miniupnpd — devices that open their own port forwards then need Allow automatic port forwarding turned on in StartWRT',
        },
      ],
    }
  }

  async adoptApply(
    params: AdoptApplyReq,
    _timeout?: number,
  ): Promise<AdoptApplyRes> {
    const { currentLan, lan, changes, warnings, conflicts, plan } =
      await this.adoptStatus()
    if (params.plan !== plan) {
      throw new RpcError({
        code: 38,
        message: 'Invalid Request',
        data: {
          details:
            "the router's configuration changed since the changes were reviewed; review them again, then confirm",
        },
      } as RPCErrorDetails)
    }
    if (conflicts.length && !params.resolveConflicts) {
      throw new RpcError({
        code: 38,
        message: 'Invalid Request',
        data: {
          details: [
            "this router's configuration conflicts with what StartWRT needs:",
            ...conflicts.map(
              c =>
                `  ${c.file}: ${c.found} — needs ${c.requirement} (confirming would ${c.remedy})`,
            ),
          ].join('\n'),
        },
      } as RPCErrorDetails)
    }
    await pauseFor(1500)
    this.guest = false
    if (lan !== currentLan) {
      throw Object.assign(new Error('Network timeout'), { code: 0 })
    }
    return { lan, changes, warnings }
  }

  async setupFlash(
    params: SetupFlashReq,
    options?: RpcStreamOptions,
  ): Promise<SetupFlashStream> {
    options?.signal?.throwIfAborted()
    await pauseFor(250, options?.signal)
    options?.signal?.throwIfAborted()
    return {
      initial: null,
      items: (async function* () {
        for (let step = 1; step <= 3; step++) {
          await pauseFor(250, options?.signal)
          options?.signal?.throwIfAborted()
          yield {
            phase: 'status' as const,
            message: 'Configuring system...',
            step,
            totalSteps: 3,
          }
        }
        return null
      })(),
    }
  }

  async systemFactoryReset(): Promise<null> {
    await pauseFor(2000)
    return null
  }

  async followLogs(options?: RpcStreamOptions): Promise<LogsFollowStream> {
    await pauseFor(250, options?.signal)
    const signal = options?.signal
    return {
      initial: { guid: null },
      items: (async function* () {
        signal?.throwIfAborted()
        await new Promise(resolve =>
          signal?.addEventListener('abort', resolve, { once: true }),
        )
        signal?.throwIfAborted()
        return null
      })(),
    }
  }

  async systemLogs(): Promise<LogsResponse> {
    await pauseFor(250)
    const messages = [
      'daemon.info dnsmasq[1]: read /etc/hosts - 3 names',
      'kern.info kernel: [12345.678] br-lan: port 1(eth0) entered forwarding state',
      'daemon.notice odhcpd[1]: Got a DHCPv6 request',
      'daemon.info dnsmasq-dhcp[1]: DHCPACK(br-lan) 192.168.1.100 aa:bb:cc:dd:ee:ff laptop',
      'daemon.info hostapd: wlan0: STA aa:bb:cc:dd:ee:ff IEEE 802.11: authenticated',
      'daemon.info dnsmasq[1]: query[A] example.com from 192.168.1.100',
      'daemon.info dnsmasq[1]: forwarded example.com to 1.1.1.1',
      'daemon.info dnsmasq[1]: reply example.com is 93.184.216.34',
      'kern.warn kernel: [12400.123] nf_conntrack: table full, dropping packet',
      'daemon.notice netifd: Interface "wan" is now up',
    ]
    const entries: LogEntry[] = []
    for (let i = 0; i < 50; i++) {
      const hour = String(8 + Math.floor(i / 6)).padStart(2, '0')
      const min = String((i * 10) % 60).padStart(2, '0')
      entries.push({
        timestamp: `Mon Mar  3 ${hour}:${min}:00 2026`,
        message: messages[i % messages.length],
      })
    }
    return { entries }
  }

  // --- Device smart endpoint mocks ---

  private mockDeviceHosts = structuredClone(mockDhcpHosts)
  private mockDeviceDefs = structuredClone(MOCK_DEVICE_DEFS)

  private mockReservations(macUpper: string): string[] {
    return this.mockDeviceHosts.flatMap(h =>
      h.options.mac?.toUpperCase() === macUpper && h.options.ip
        ? [h.options.ip]
        : [],
    )
  }

  private mockProfileOf(ip: string) {
    const subnet = ip.split('.').slice(0, 3).join('.')
    return this.mockProfiles.find(p => p.gateway_ip.startsWith(`${subnet}.`))
  }

  async devicesList(): Promise<DeviceFromApi[]> {
    await pauseFor(250)

    return this.mockDeviceDefs.map(def => {
      const mac = def.mac.toUpperCase()
      const device = this.lookupDeviceByMac(mac)
      const profile = this.mockProfiles.find(
        p => p.interface === def.profileInterface,
      )
      const reserved = this.mockReservations(mac)

      // Mirror the backend's server-side name resolution chain:
      // UCI name → DHCP hostname → derived label (fingerprint/OUI) →
      // device-<mac>.
      const dhcpHostname = def.hostname !== '*' ? def.hostname : null
      const name =
        device.name ||
        dhcpHostname ||
        def.identLabel ||
        `device-${mac.replace(/:/g, '').slice(-6).toLowerCase()}`

      return {
        mac,
        name,
        custom_name: device.name || null,
        hostname: def.hostname,
        status: def.status,
        connection: def.status === 'online' ? def.connection : null,
        ipv4: device.ipv4,
        ipv6: device.ipv6,
        ipv4_static: reserved.includes(device.ipv4 ?? ''),
        ipv4_reservations: reserved.map(ip => ({
          ipv4: ip,
          profile: this.mockProfileOf(ip)?.fullname ?? null,
          active: ip === device.ipv4,
        })),
        profile_network: profile ? `${profile.gateway_ip}/24` : null,
        allow_auto_port_forward: this.autoForwardAllowed.has(mac),
        auto_port_forward_requests: this.autoForwardAllowed.has(mac)
          ? []
          : (this.autoForwardRequested.get(mac) ?? []),
        allow_dns_injection: this.dnsInjectionAllowed.has(mac),
        dns_injection_requested:
          !this.dnsInjectionAllowed.has(mac) &&
          this.dnsInjectionRequested.has(mac),
        allow_router_advertisements: this.raAllowed.has(mac),
        security_profile: profile?.fullname ?? null,
        speed: def.status === 'online' ? def.speed : null,
        data_usage: def.dataUsage,
      }
    })
  }

  async devicesUpdate(params: DeviceUpdateReq): Promise<null> {
    await pauseFor(250)
    const macUpper = params.mac.toUpperCase()
    const owned = (h: DhcpHostSection) =>
      h.options.mac?.toUpperCase() === macUpper
    const subnet = (ip: string) => ip.split('.').slice(0, 3).join('.')
    const removed = new Set(params.remove_ipv4_reservations ?? [])
    if (!params.ipv4_static && params.ipv4) removed.add(params.ipv4)
    let reserved = this.mockReservations(macUpper).filter(
      ip => !removed.has(ip),
    )
    if (params.ipv4_static && params.ipv4) {
      reserved = [
        ...reserved.filter(ip => subnet(ip) !== subnet(params.ipv4)),
        params.ipv4,
      ]
    }
    const settings: DhcpHostSection = this.mockDeviceHosts.find(owned) ?? {
      type: 'host',
      name: `host_${params.mac.replace(/:/g, '').toLowerCase()}`,
      options: { mac: params.mac },
      lists: {},
    }
    if (params.name !== undefined) {
      settings.options.name = params.name || undefined
    }
    // hostid untouched — backend bookkeeping, pinned by published-ports
    const [first, ...rest] = reserved
    settings.options.ip = first
    this.mockDeviceHosts = [
      ...this.mockDeviceHosts.filter(h => !owned(h)),
      settings,
      ...rest.map(
        (ip, i): DhcpHostSection => ({
          type: 'host',
          name: settings.name && `${settings.name}_${i + 2}`,
          options: { mac: params.mac, ip, name: settings.options.name },
          lists: {},
        }),
      ),
    ]
    this.logActivity(
      'device',
      'updated',
      `Updated device '${params.name || params.mac}'`,
    )
    return null
  }

  /** MACs allowed to auto-create port forwards via PCP/UPnP. */
  private autoForwardAllowed = new Set<string>(['00:1A:2B:3C:4D:5E'])
  /** Ports the router recently refused to open, by MAC. */
  private readonly autoForwardRequested = new Map<string, string[]>([
    ['00:1A:2B:3C:4D:5F', ['3074', '27015-27030']],
  ])

  async devicesSetAutoForward(params: {
    mac: string
    allow: boolean
  }): Promise<null> {
    await pauseFor(250)
    const macUpper = params.mac.toUpperCase()
    if (params.allow) {
      this.autoForwardAllowed.add(macUpper)
      this.autoForwardRequested.delete(macUpper)
    } else {
      this.autoForwardAllowed.delete(macUpper)
    }
    this.logActivity(
      'device',
      'auto-forward',
      `${params.allow ? 'Enabled' : 'Disabled'} automatic port forwarding for ${macUpper}`,
    )
    return null
  }

  /** MACs allowed to publish DNS records into the router's resolver. */
  private dnsInjectionAllowed = new Set<string>(['00:1A:2B:3C:4D:5E'])
  /** MACs the router recently refused DNS records from. */
  private readonly dnsInjectionRequested = new Set<string>([
    'AA:BB:CC:DD:EE:02',
  ])

  async devicesSetDnsInjection(
    params: RpcParamType<Api, 'devices.set-dns-injection'>,
  ): Promise<RpcReturnType<Api, 'devices.set-dns-injection'>> {
    await pauseFor(250)
    const macUpper = params.mac.toUpperCase()
    if (params.allow) {
      this.dnsInjectionAllowed.add(macUpper)
    } else {
      this.dnsInjectionAllowed.delete(macUpper)
    }
    this.logActivity(
      'device',
      'dns-injection',
      `${params.allow ? 'Enabled' : 'Disabled'} DNS injection for ${macUpper}`,
    )
    return null
  }

  /** MACs whose IPv6 router advertisements reach the rest of the LAN. */
  private raAllowed = new Set<string>()

  async devicesSetRouterAdvertisements(
    params: RpcParamType<Api, 'devices.set-router-advertisements'>,
  ): Promise<RpcReturnType<Api, 'devices.set-router-advertisements'>> {
    await pauseFor(250)
    const macUpper = params.mac.toUpperCase()
    if (params.allow) {
      this.raAllowed.add(macUpper)
    } else {
      this.raAllowed.delete(macUpper)
    }
    this.logActivity(
      'device',
      'router-advertisements',
      `${params.allow ? 'Allowed' : 'Blocked'} IPv6 router advertisements from ${macUpper}`,
    )
    return null
  }

  async dnsInjectedList(): Promise<InjectedDnsRecordFromApi[]> {
    await pauseFor(250)
    const mac = '00:1A:2B:3C:4D:5E'
    if (!this.dnsInjectionAllowed.has(mac)) return []
    const device = this.lookupDeviceByMac(mac)
    return [
      {
        name: 'nextcloud.example.com',
        rtype: 'A',
        value: device.ipv4 ?? '192.168.1.50',
        ttl: 300,
        source: device.ipv4,
        owner_mac: mac,
        owner_peer: null,
        device_name: device.name,
        profile: 'lan',
      },
      {
        name: 'vault.example.com',
        rtype: 'A',
        value: device.ipv4 ?? '192.168.1.50',
        ttl: 300,
        source: device.ipv4,
        owner_mac: mac,
        owner_peer: null,
        device_name: device.name,
        profile: 'lan',
      },
    ]
  }

  async devicesForget(params: { mac: string }): Promise<null> {
    await pauseFor(250)
    const macUpper = params.mac.toUpperCase()
    const deleted = this.mockDeviceHosts.find(
      h => h.options.mac?.toUpperCase() === macUpper,
    )
    this.mockDeviceHosts = this.mockDeviceHosts.filter(
      h => h.options.mac?.toUpperCase() !== macUpper,
    )
    this.mockDeviceDefs = this.mockDeviceDefs.filter(
      d => d.mac.toUpperCase() !== macUpper,
    )
    this.autoForwardAllowed.delete(macUpper)
    this.raAllowed.delete(macUpper)
    this.logActivity(
      'device',
      'deleted',
      `Forgot device '${deleted?.options.name || params.mac}'`,
    )
    return null
  }

  async devicesDataUsage(
    params: DeviceDataUsageReq,
  ): Promise<DataUsagePointFromApi[]> {
    await pauseFor(250)
    return generateMockDataUsage(params.mac, params.period)
  }

  private mockLanIpv4: LanIpv4Response = {
    address: '192.168.1.1',
    netmask: '255.255.255.0',
  }

  async lanIpv4Get(): Promise<LanIpv4Response> {
    await pauseFor(250)
    return structuredClone(this.mockLanIpv4)
  }

  async lanIpv4Set(params: LanIpv4SetRequest): Promise<null> {
    await pauseFor(250)
    this.guardVpnPeers(
      'lan',
      this.mockLanIpv4.address,
      params.address,
      params.force,
    )
    this.mockLanIpv4 = { ...this.mockLanIpv4, address: params.address }
    // Keep Admin profile gateway in sync with LAN IP
    this.mockProfiles = this.mockProfiles.map(p =>
      p.owns_lan ? { ...p, gateway_ip: params.address } : p,
    )
    this.logActivity(
      'lan',
      'ipv4-updated',
      `Updated LAN IPv4 address to ${params.address}`,
    )
    return null
  }

  private mockLanIpv6: LanIpv6Response = {
    slaac: true,
    dhcpv6: true,
    prefix: 64,
    ip6addr: 'fd00::1',
    delegated_prefix: 56,
  }

  async lanIpv6Get(): Promise<LanIpv6Response> {
    await pauseFor(250)
    return structuredClone(this.mockLanIpv6)
  }

  async lanIpv6Set(params: LanIpv6SetRequest): Promise<null> {
    await pauseFor(250)
    this.mockLanIpv6 = {
      ...this.mockLanIpv6,
      slaac: params.slaac,
      dhcpv6: params.dhcpv6,
      prefix: params.prefix ?? this.mockLanIpv6.prefix,
    }
    this.logActivity(
      'lan',
      'ipv6-updated',
      `Updated LAN IPv6 (SLAAC: ${params.slaac ? 'on' : 'off'}, DHCPv6: ${params.dhcpv6 ? 'on' : 'off'})`,
    )
    return null
  }

  // --- WAN smart endpoint mocks ---

  private mockWanIpv4: WanIpv4Response = {
    mode: 'dhcp',
    assigned_ip: '203.0.113.45',
    carrier: true,
    address: null,
    netmask: null,
    gateway: null,
    username: null,
    password: null,
    device: 'eth1',
  }

  async wanIpv4Get(): Promise<WanIpv4Response> {
    await pauseFor(250)
    return structuredClone(this.mockWanIpv4)
  }

  async wanIpv4Set(params: WanIpv4SetRequest): Promise<null> {
    await pauseFor(250)
    this.mockWanIpv4 = {
      ...this.mockWanIpv4,
      mode: params.mode,
      assigned_ip:
        params.mode === 'static'
          ? (params.address ?? null)
          : params.mode === 'dhcp'
            ? '203.0.113.45'
            : (params.address ?? null),
      address: params.address ?? null,
      netmask: params.netmask ?? null,
      gateway: params.gateway ?? null,
      username: params.username ?? null,
      password: params.password ?? null,
      device: params.device ?? this.mockWanIpv4.device,
    }
    this.logActivity(
      'wan',
      'ipv4-updated',
      `Updated WAN IPv4 (mode: ${params.mode})`,
    )
    return null
  }

  private mockWanIpv6: WanIpv6Response = {
    mode: 'slaac',
    address: null,
    prefix: null,
    gateway: null,
    ip6prefix: null,
    ip6prefixlen: null,
    ip4prefixlen: null,
    assigned_ipv6: '2001:db8::1',
    border_relay: null,
    lan_prefix: null,
  }

  async wanIpv6Get(): Promise<WanIpv6Response> {
    await pauseFor(250)
    return structuredClone(this.mockWanIpv6)
  }

  async wanIpv6Set(params: WanIpv6SetRequest): Promise<null> {
    const previous = this.mockWanIpv6
    await pauseFor(250)
    const requested = params.prefix?.replace(/^\//, '') ?? ''
    this.mockWanIpv6 = {
      mode: params.mode,
      address: params.address ?? null,
      prefix:
        params.mode === 'slaac' || params.mode === 'dhcpv6'
          ? requested
            ? `/${requested}`
            : null
          : (params.prefix ?? null),
      gateway: params.gateway ?? null,
      ip6prefix: params.ip6prefix ?? null,
      ip6prefixlen: params.ip6prefixlen ?? null,
      ip4prefixlen: params.ip4prefixlen ?? null,
      border_relay: params.border_relay ?? null,
      lan_prefix: params.lan_prefix ?? null,
      assigned_ipv6:
        params.mode === 'disabled'
          ? null
          : params.mode === 'static'
            ? (params.address ?? null)
            : (this.mockWanIpv6.assigned_ipv6 ?? '2001:db8::1'),
    }
    if (params.mode === 'disabled') {
      this.mockWanIpv6 = { ...previous, mode: 'disabled', assigned_ipv6: null }
    }
    this.logActivity(
      'wan',
      'ipv6-updated',
      `Updated WAN IPv6 (mode: ${params.mode})`,
    )
    return null
  }

  private mockWanMac: WanMacResponse = {
    strategy: 'router',
    mac: 'AA:BB:CC:DD:EE:01',
    default_mac: 'AA:BB:CC:DD:EE:01',
  }

  async wanMacGet(): Promise<WanMacResponse> {
    await pauseFor(250)
    return structuredClone(this.mockWanMac)
  }

  async wanMacSet(params: WanMacSetRequest): Promise<null> {
    await pauseFor(250)
    this.mockWanMac = {
      ...this.mockWanMac,
      strategy: params.strategy,
      mac:
        params.strategy === 'custom'
          ? (params.mac ?? this.mockWanMac.mac)
          : this.mockWanMac.default_mac,
    }
    return null
  }

  private mockWanDns: WanDnsResponse = {
    mode: 'isp',
    servers: [],
  }

  async wanDnsGet(): Promise<WanDnsResponse> {
    await pauseFor(250)
    return structuredClone(this.mockWanDns)
  }

  async wanDnsSet(params: WanDnsSetRequest): Promise<null> {
    await pauseFor(250)
    this.mockWanDns = {
      mode: params.mode,
      servers: params.servers ?? [],
    }
    return null
  }

  private mockWanDdns: WanDdnsResponse = {
    enabled: true,
    provider: 'dyndns',
    hostname: 'myhost.dyndns.org',
    username: 'myuser',
    password: 'mypass',
    token: null,
    zone: null,
  }

  async wanDdnsGet(): Promise<WanDdnsResponse> {
    await pauseFor(250)
    return structuredClone(this.mockWanDdns)
  }

  async wanDdnsSet(params: WanDdnsSetRequest): Promise<null> {
    await pauseFor(250)
    // Only store fields relevant to the selected provider (matches real backend)
    const providerFields: Record<string, readonly string[]> = {
      dyndns: ['username', 'password', 'hostname'],
      noip: ['username', 'password', 'hostname'],
      cloudflare: ['token', 'zone', 'hostname'],
      duckdns: ['token', 'hostname'],
      freedns: ['token', 'hostname'],
    }
    const fields = providerFields[params.provider] ?? []
    this.mockWanDdns = {
      enabled: params.enabled,
      provider: params.provider,
      hostname: fields.includes('hostname') ? (params.hostname ?? null) : null,
      username: fields.includes('username') ? (params.username ?? null) : null,
      password: fields.includes('password') ? (params.password ?? null) : null,
      token: fields.includes('token') ? (params.token ?? null) : null,
      zone: fields.includes('zone') ? (params.zone ?? null) : null,
    }
    this.logActivity(
      'wan',
      'ddns-updated',
      `Updated DDNS (provider: ${params.provider}, ${params.enabled ? 'enabled' : 'disabled'})`,
    )
    return null
  }

  // --- Published Ports smart endpoint mocks ---

  private mockPublishedPorts: PublishedPortFromApi[] = [
    {
      id: 'home_assistant',
      enabled: true,
      label: 'Home Assistant',
      device_mac: '00:1A:2B:3C:4D:5E',
      ports: '8123',
      protocol: 'tcp',
      ipv4: true,
      ipv6: true,
      ipv4_public_port: null,
      source: 'any',
      override_wan_ports: false,
      status: 'active',
      status_reason: null,
      device_name: 'Home Server',
      device_ipv4: '192.168.1.100',
      device_ipv6: '2001:db8:abcd:1::100',
    },
    {
      id: 'minecraft',
      enabled: true,
      label: 'Minecraft Server',
      device_mac: '00:1A:2B:3C:4D:5F',
      ports: '25565',
      protocol: 'tcp+udp',
      ipv4: true,
      ipv6: false,
      ipv4_public_port: null,
      source: 'any',
      override_wan_ports: false,
      status: 'active',
      status_reason: null,
      device_name: 'Gaming PC',
      device_ipv4: '192.168.1.101',
      device_ipv6: null,
    },
    {
      id: 'ssh_access',
      enabled: false,
      label: 'SSH Access',
      device_mac: 'AA:BB:CC:DD:EE:01',
      ports: '22',
      protocol: 'tcp',
      ipv4: true,
      ipv6: true,
      ipv4_public_port: '2222',
      source: '203.0.113.0/24',
      override_wan_ports: false,
      status: 'disabled',
      status_reason: null,
      device_name: null,
      device_ipv4: '192.168.1.110',
      device_ipv6: '2001:db8:abcd:1::110',
    },
  ]

  async publishedPortsList(): Promise<PublishedPortFromApi[]> {
    await pauseFor(250)
    // Re-enrich device info on every fetch to reflect device changes
    return this.mockPublishedPorts.map(p => {
      const device = this.lookupDeviceByMac(p.device_mac)
      return {
        ...p,
        device_name: device.name,
        device_ipv4: device.ipv4,
        device_ipv6: device.ipv6,
      }
    })
  }

  private lookupDeviceByMac(mac: string): {
    name: string | null
    ipv4: string | null
    ipv6: string | null
  } {
    const macUpper = mac.toUpperCase()
    const host = this.mockDeviceHosts.find(
      h => h.options.mac?.toUpperCase() === macUpper,
    )
    const def = this.mockDeviceDefs.find(d => d.mac.toUpperCase() === macUpper)

    // The reservation in the profile's subnet, else profile gateway + host octet
    const reserved = this.mockReservations(macUpper)
    let ipv4: string | null = reserved.length === 1 ? reserved[0] : null
    if (def) {
      const gateway = this.mockProfiles.find(
        p => p.interface === def.profileInterface,
      )?.gateway_ip
      const subnet = gateway?.split('.').slice(0, 3).join('.') ?? '192.168.1'
      ipv4 =
        reserved.find(ip => ip.startsWith(`${subnet}.`)) ??
        `${subnet}.${def.hostOctet}`
    }

    // Compute IPv6
    let ipv6: string | null = null
    if (def && this.isLanIpv6Enabled()) {
      ipv6 = this.isWanIpv6Enabled()
        ? `2001:db8:abcd:1::${def.hostOctet}`
        : `fd00:1234:5678::${def.hostOctet}`
    }

    return { name: host?.options.name ?? null, ipv4, ipv6 }
  }

  async publishedPortsSet(
    params: PublishedPortsSetRequest,
  ): Promise<PublishedPortsSetResult> {
    await pauseFor(250)

    const sniMac = '00:1A:2B:3C:4D:5E'
    const pending = params.ports
      .filter(
        p =>
          p.enabled && p.ipv4 && !p.override_wan_ports && p.protocol !== 'udp',
      )
      .map(p => {
        const spec = p.ipv4_public_port || p.ports
        const [lo, hi = lo] = spec.split('-').map(Number)
        const router_service_ports =
          this.mockSystemInfo.remoteAccess !== 'never'
            ? ['80', '443', '22'].filter(
                rp => Number(rp) >= lo && Number(rp) <= hi,
              )
            : []
        const hostname_route_ports =
          this.autoForwardAllowed.has(sniMac) && lo <= 443 && 443 <= hi
            ? [
                {
                  ports: '443',
                  hostnames: ['nextcloud.example.com'],
                  devices: [this.lookupDeviceByMac(sniMac).name || sniMac],
                },
              ]
            : []
        return {
          id: p.id,
          label: p.label,
          router_service_ports,
          hostname_route_ports,
        }
      })
      .filter(
        c => c.router_service_ports.length || c.hostname_route_ports.length,
      )
    if (pending.length) {
      return { pending_wan_port_collisions: pending }
    }

    // Auto-reserve static IPv4 for enabled ports (matches real backend
    // behavior). No IPv6 counterpart: the backend tracks the device's
    // self-chosen address instead of reserving one.
    for (const input of params.ports) {
      if (!input.enabled || !input.ipv4) continue
      const macUpper = input.device_mac.toUpperCase()
      const existing = this.mockDeviceHosts.find(
        h => h.options.mac?.toUpperCase() === macUpper,
      )
      if (existing && !existing.options.ip) {
        const leaseIp = mockDhcpLeasesOutput
          .split('\n')
          .find(l => l.includes(input.device_mac.toLowerCase()))
          ?.split(/\s+/)[2]
        if (leaseIp) existing.options.ip = leaseIp
      }
    }

    // Update the mock data — enrich inputs with existing display data
    this.mockPublishedPorts = params.ports.map(input => {
      const existing = this.mockPublishedPorts.find(p => p.id === input.id)
      const device = this.lookupDeviceByMac(input.device_mac)
      return {
        ...input,
        override_wan_ports: input.override_wan_ports ?? false,
        ipv4_public_port: input.ipv4_public_port ?? null,
        status: input.enabled ? ('active' as const) : ('disabled' as const),
        status_reason: input.enabled ? null : null,
        device_name: device.name,
        device_ipv4: device.ipv4,
        device_ipv6: device.ipv6,
      }
    })
    this.logActivity(
      'port-forward',
      'updated',
      `Updated published ports (${params.ports.length} rule${params.ports.length !== 1 ? 's' : ''})`,
    )
    return { pending_wan_port_collisions: [] }
  }

  async publishedPortsAutoList(): Promise<AutomaticPortUseFromApi[]> {
    await pauseFor(250)
    const mac = '00:1A:2B:3C:4D:5E'
    if (!this.autoForwardAllowed.has(mac)) return []
    const device = this.lookupDeviceByMac(mac)
    return [
      {
        id: 'apf_001a2b3c4d5e_5443',
        kind: 'PCP',
        device_mac: mac,
        device_name: device.name,
        internal_ip: device.ipv4,
        ports: '5443',
        public_ports: '5443',
        expires_secs: 3542,
        hostname: null,
      },
      {
        id: 'apf_001a2b3c4d5e_80',
        kind: 'UPnP',
        device_mac: mac,
        device_name: device.name,
        internal_ip: device.ipv4,
        ports: '5080',
        public_ports: '80',
        expires_secs: 3211,
        hostname: null,
      },
      {
        id: 'sni_443_nextcloud.example.com',
        kind: 'SNI',
        device_mac: mac,
        device_name: device.name,
        internal_ip: device.ipv4,
        ports: '443',
        public_ports: '443',
        expires_secs: 2954,
        hostname: 'nextcloud.example.com',
      },
      {
        id: 'sni_443_photos.example.com',
        kind: 'SNI',
        device_mac: mac,
        device_name: device.name,
        internal_ip: device.ipv4,
        ports: '443',
        public_ports: '443',
        expires_secs: 2871,
        hostname: 'photos.example.com',
      },
    ]
  }

  // --- Outbound VPN (WireGuard Client) smart endpoint mocks ---

  private mockVpnClients: Omit<OutboundVpn, 'default_mtu'>[] = [
    {
      id: 'wg_proton',
      label: 'Proton',
      target: 'Internet',
      enabled: true,
      used_by: [],
      supports_ipv6: true,
      mtu: null,
      dns: ['10.2.0.1'],
      status: 'connected',
      last_handshake_secs: 42,
    },
    {
      id: 'wg_mullvad',
      label: 'Mullvad',
      target: 'Proton',
      enabled: true,
      used_by: [],
      supports_ipv6: false,
      mtu: 1280,
      dns: ['10.64.0.1'],
      status: 'connected',
      last_handshake_secs: 17,
    },
    {
      id: 'wg_ivpn',
      label: 'IVPN',
      target: 'Internet',
      // Disabled by default so the mock exercises the enabled-only filters on
      // the profile outbound picker and both chain-target pickers. Nothing
      // targets IVPN and no mock profile routes through it, so this is a
      // consistent state.
      enabled: false,
      used_by: [],
      supports_ipv6: false,
      mtu: null,
      dns: [],
      status: 'not-responding',
      last_handshake_secs: null,
    },
  ]

  async vpnClientList(): Promise<OutboundVpn[]> {
    await pauseFor(250)
    return structuredClone(
      this.mockVpnClients.map(c => ({
        ...c,
        default_mtu: this.mockDefaultMtu(c.target),
        ...(c.enabled
          ? {}
          : { status: 'disabled' as const, last_handshake_secs: null }),
        used_by: this.mockProfiles
          .filter(p => p.outbound === c.id)
          .map(p => p.fullname),
      })),
    )
  }

  /** Mock servers all have IPv4 addresses, behind a 1500-byte WAN. */
  private mockDefaultMtu(target: string): number {
    const via = this.mockVpnClients.find(c => c.label === target)
    const outer = via ? (via.mtu ?? this.mockDefaultMtu(via.target)) : 1500
    return Math.max(outer - 60, 1280)
  }

  async vpnClientCreate(
    params: OutboundVpnCreateRequest,
  ): Promise<OutboundVpnCreateResponse> {
    await pauseFor(250)
    const id = `wg_${params.label.toLowerCase().replace(/[^a-z0-9]/g, '_')}`
    // A commented `#MTU=` is ignored.
    const configMtu = Number(
      /(^|\n)\s*MTU\s*=\s*(\d+)/i.exec(params.config)?.[2],
    )
    this.mockVpnClients = [
      ...this.mockVpnClients,
      {
        id,
        label: params.label,
        target: params.target,
        enabled: true,
        used_by: [],
        supports_ipv6: /(^|\n)\s*Address\s*=[^\n]*:/.test(params.config),
        mtu: configMtu < this.mockDefaultMtu(params.target) ? configMtu : null,
        dns: params.dns ?? configDnsServers(params.config),
        status: 'idle',
        last_handshake_secs: null,
      },
    ]
    this.logActivity(
      'vpn-client',
      'created',
      `Created outbound VPN '${params.label}'`,
    )
    return { id }
  }

  async vpnClientUpdate(params: OutboundVpnUpdateRequest): Promise<null> {
    await pauseFor(250)
    this.mockVpnClients = this.mockVpnClients.map(c =>
      c.id === params.id
        ? {
            ...c,
            label: params.label,
            target: params.target,
            mtu: params.mtu ?? null,
            dns: params.dns ?? c.dns,
          }
        : c,
    )
    this.logActivity(
      'vpn-client',
      'updated',
      `Updated outbound VPN '${params.label}'`,
    )
    return null
  }

  async vpnClientDelete(params: OutboundVpnDeleteRequest): Promise<null> {
    await pauseFor(250)
    const deleted = this.mockVpnClients.find(c => c.id === params.id)
    this.mockVpnClients = this.mockVpnClients.filter(c => c.id !== params.id)

    if (deleted) {
      // Cascade: reset VPN clients that targeted the deleted VPN
      this.mockVpnClients = this.mockVpnClients.map(c =>
        c.target === deleted.label ? { ...c, target: 'Internet' } : c,
      )
      // Cascade: switch profiles routed through this VPN to WAN
      this.mockProfiles = this.mockProfiles.map(p =>
        p.outbound === deleted.id
          ? { ...p, outbound: 'wan', dns_source: 'system' as const }
          : p,
      )
      this.logActivity(
        'vpn-client',
        'deleted',
        `Deleted outbound VPN '${deleted.label}'`,
      )
    }
    return null
  }

  async vpnClientSetEnabled(
    params: OutboundVpnSetEnabledRequest,
  ): Promise<null> {
    await pauseFor(250)
    const vpn = this.mockVpnClients.find(c => c.id === params.id)
    this.mockVpnClients = this.mockVpnClients.map(c =>
      c.id === params.id ? { ...c, enabled: params.enabled } : c,
    )

    // When disabling, switch all profiles routed through this VPN back to WAN
    if (!params.enabled) {
      this.mockProfiles = this.mockProfiles.map(p =>
        p.outbound === params.id
          ? { ...p, outbound: 'wan', dns_source: 'system' as const }
          : p,
      )
    }

    if (vpn)
      this.logActivity(
        'vpn-client',
        params.enabled ? 'enabled' : 'disabled',
        `${params.enabled ? 'Enabled' : 'Disabled'} outbound VPN '${vpn.label}'`,
      )
    return null
  }

  private mockAccessPoints: AccessPoint[] = [
    {
      name: 'garage',
      publicKey: 'mock-key-garage=',
      mgmtAddress: '10.42.1.2',
      generationApplied: 4,
      lastSeen: Math.floor(Date.now() / 1000) - 3,
      endpoint: '[fe80::1%br-lan.4094]:51899',
      port: 'eth2',
      live: true,
      ports: { eth0: 100 },
      inventory: {
        ports: [
          { name: 'eth0', uplink: false, link: true },
          { name: 'eth1', uplink: true, link: true },
        ],
        radios: [{ name: 'radio0', phy: 'phy0', bands: ['2g', '5g'] }],
      },
      clients: [
        { mac: '6E:38:73:D3:40:A0', via: 'Wi-Fi 2.4GHz', vlan: 100 },
        { mac: '6C:1F:F7:1D:F6:10', via: 'eth0', vlan: 100 },
      ],
      version: '1.4.0',
      needsUpdate: false,
      dark: false,
      behind: false,
      newer: false,
    },
    {
      name: 'attic',
      publicKey: 'mock-key-attic=',
      mgmtAddress: '10.42.3.2',
      generationApplied: 3,
      lastSeen: Math.floor(Date.now() / 1000) - 2,
      endpoint: '[fe80::2%br-lan.4094]:51899',
      port: 'eth3',
      live: true,
      dark: true,
      ports: { eth0: null },
      inventory: {
        ports: [
          { name: 'eth0', uplink: false, link: false },
          { name: 'eth1', uplink: true, link: true },
        ],
        radios: [{ name: 'radio0', phy: 'phy0', bands: ['2g', '5g'] }],
      },
      clients: [],
      version: '1.3.0',
      needsUpdate: true,
      behind: true,
      newer: false,
    },
    {
      name: 'shed',
      publicKey: 'mock-key-shed=',
      mgmtAddress: '10.42.2.2',
      generationApplied: 2,
      lastSeen: Math.floor(Date.now() / 1000) - 86400 * 3,
      live: false,
      ports: { eth0: 1 },
      clients: [],
      version: '1.3.0',
      needsUpdate: true,
      behind: true,
      newer: false,
    },
  ]

  private mockCandidates: AccessPointCandidate[] = [
    {
      address: 'fe80::ff:fe00:1%br-lan.4094',
      interface: 'br-lan.4094',
      accessPointKey: 'mock-candidate-key=',
      version: '1.3.0',
      hasSticker: false,
      model: 'spacemit k1-x deb1 board',
      lanMac: '02:00:00:00:00:02',
      lastSeenSecs: 2,
    },
  ]

  async accessPointList(): Promise<AccessPoint[]> {
    await pauseFor(250)
    return structuredClone(this.mockAccessPoints)
  }

  async accessPointUnpair(params: { name: string }): Promise<null> {
    await pauseFor(250)
    this.mockAccessPoints = this.mockAccessPoints.filter(
      s => s.name !== params.name,
    )
    return null
  }

  async accessPointSetPorts(params: AccessPointSetPorts): Promise<null> {
    await pauseFor(250)
    const ap = this.mockAccessPoints.find(s => s.name === params.name)
    if (!ap) throw new Error(`no adopted access point named '${params.name}'`)
    ap.ports = Object.fromEntries(
      params.ports.map(p => {
        const [port, vlan] = p.split('=')
        return [port, vlan === 'off' ? null : Number(vlan)]
      }),
    )
    return null
  }

  async accessPointUpdate(params: AccessPointUpdate): Promise<string[]> {
    await pauseFor(250)
    const target = this.mockSystemInfo.version
    const queued = this.mockAccessPoints.filter(
      s =>
        (!params.names?.length || params.names.includes(s.name)) &&
        s.behind &&
        s.update?.state !== 'queued' &&
        s.update?.state !== 'updating',
    )
    queued.forEach(s => (s.update = { target, state: 'queued' }))
    this.runMockFleetUpdate(target)
    return queued.map(s => s.name)
  }

  private mockFleetUpdating = false

  private async runMockFleetUpdate(target: string) {
    if (this.mockFleetUpdating) return
    this.mockFleetUpdating = true
    let next
    while (
      (next = this.mockAccessPoints.find(s => s.update?.state === 'queued'))
    ) {
      next.update = { target, state: 'queued', stage: 'downloading' }
      await pauseFor(2000)
      for (const stage of ['sending', 'installing', 'restarting'] as const) {
        next.update = { target, state: 'updating', stage }
        await pauseFor(2000)
      }
      if (next.live) {
        next.version = target
        next.needsUpdate = false
        next.dark = false
        next.behind = false
        delete next.update
      } else {
        next.update = { target, state: 'failed', message: 'out of contact' }
      }
    }
    this.mockFleetUpdating = false
  }

  async accessPointCandidates(): Promise<AccessPointCandidate[]> {
    await pauseFor(250)
    return structuredClone(this.mockCandidates)
  }

  async accessPointAdoptionCode(): Promise<AdoptionCode> {
    await pauseFor(100)
    return {
      waiting: false,
      hasSticker: false,
      code: null,
      heardMain: false,
      link: false,
      internet: false,
    }
  }

  async accessPointAdopt(
    params: AccessPointAdopt,
  ): Promise<AccessPointAdopted> {
    await pauseFor(1500)
    const wifi = this.wifiConfig
    const details = !Object.keys(wifi.radios).length
      ? 'the main router needs a configured Wi-Fi radio to adopt access points'
      : wifi.country == null
        ? "set the main router's Wi-Fi country before adopting an access point"
        : null
    if (details) {
      throw new RpcError({
        code: 38,
        message: 'Invalid Request',
        data: { details },
      } as RPCErrorDetails)
    }
    const candidate = this.mockCandidates.find(
      c => c.address === params.address,
    )
    if (!candidate) throw new Error('no answer from that address within 5 s')
    const saved = this.mockAccessPoints.find(s => s.name === params.name)
    if (saved?.live) {
      throw new RpcError({
        code: 53,
        message: 'Duplicate',
        data: {
          details: `access point '${params.name}' is in contact; remove it before adopting another under its name`,
        },
      } as RPCErrorDetails)
    }
    if (params.secret === 'wrong') {
      throw new RpcError({
        code: 7,
        message: 'Incorrect Password',
        data: { details: 'Wrong adoption code. 4 attempts left.' },
      } as RPCErrorDetails)
    }
    this.mockAccessPoints = this.mockAccessPoints
      .filter(s => s.name !== params.name)
      .concat({
        name: params.name,
        publicKey: candidate.accessPointKey,
        mgmtAddress: saved?.mgmtAddress ?? this.freeMockAccessPointAddress(),
        generationApplied: 0,
        lastSeen: 0,
        live: false,
        ports: saved?.ports ?? {},
        clients: [],
        version: '',
        needsUpdate: false,
        behind: false,
        newer: false,
      })
    this.mockCandidates = this.mockCandidates.filter(c => c !== candidate)
    return {
      name: params.name,
      accessPointKey: candidate.accessPointKey,
      interface: `ap_${params.name}`,
    }
  }

  private freeMockAccessPointAddress(): string {
    for (let subnet = 1; ; subnet++) {
      const address = `10.42.${subnet}.2`
      if (this.mockAccessPoints.every(ap => ap.mgmtAddress !== address))
        return address
    }
  }

  private mockEthernet: EthernetConfig = {
    wan_ipv6: true,
    wan_port: 'eth0',
    ports: {
      eth0: { profile: null, trunk: false },
      eth1: {
        profile: { fullname: 'Admin', interface: 'lan', vlan_tag: 1 },
        trunk: false,
      },
      eth2: {
        profile: { fullname: 'Admin', interface: 'lan', vlan_tag: 1 },
        trunk: false,
      },
      eth3: {
        profile: { fullname: 'Guest', interface: 'guest', vlan_tag: 100 },
        trunk: false,
      },
      usb_eth0: {
        profile: { fullname: 'Guest', interface: 'guest', vlan_tag: 100 },
        trunk: false,
      },
      usb_eth1: { profile: null, trunk: false },
    },
    usb_ports: {
      usb_eth0: { present: true, active: true },
      usb_eth1: { present: false, active: false },
    },
  }

  async ethernetGet(): Promise<EthernetConfig> {
    await pauseFor(250)
    return structuredClone(this.mockEthernet)
  }

  async ethernetRemoveUsbPort(
    params: RpcParamType<Api, 'ethernet.remove-usb-port'>,
  ): Promise<null> {
    await pauseFor(250)
    const without = <T>(ports: Record<string, T>) =>
      Object.fromEntries(
        Object.entries(ports).filter(([name]) => name !== params.port),
      )
    this.mockEthernet = {
      ...this.mockEthernet,
      ports: without(this.mockEthernet.ports),
      usb_ports: without(this.mockEthernet.usb_ports),
    }
    return null
  }

  async ethernetSet(params: EthernetSetConfig): Promise<EthernetSetResult> {
    await pauseFor(250)
    if (params.preview) return { leaving_profile: [] }
    this.mockEthernet = {
      wan_ipv6: params.wan_ipv6,
      wan_port: params.wan_port ?? null,
      ports: Object.fromEntries(
        Object.entries(params.ports).map(([name, port]) => [
          name,
          {
            trunk: port.trunk ?? false,
            profile: port.profile
              ? (this.mockProfiles.find(
                  p =>
                    (port.profile!.fullname === undefined ||
                      p.fullname === port.profile!.fullname) &&
                    (port.profile!.interface === undefined ||
                      p.interface === port.profile!.interface) &&
                    (port.profile!.vlan_tag === undefined ||
                      p.vlan_tag === port.profile!.vlan_tag),
                ) ?? null)
              : null,
          },
        ]),
      ),
      usb_ports: this.mockEthernet.usb_ports,
    }
    const changedPorts = Object.keys(params.ports).join(', ')
    this.logActivity(
      'ethernet',
      'updated',
      `Updated ethernet ports (${changedPorts})`,
    )
    return { leaving_profile: [] }
  }

  // --- SSH Keys smart endpoint mocks ---

  private mockSshKeys: SshKeyFromApi[] = [
    {
      algorithm: 'ssh-ed25519',
      fingerprint: 'ab:cd:ef:01:23:45:67:89:ab:cd:ef:01:23:45:67:89',
      hostname: 'matt@macbook',
    },
    {
      algorithm: 'ssh-ed25519',
      fingerprint: '12:34:56:78:9a:bc:de:f0:12:34:56:78:9a:bc:de:f0',
      hostname: 'lucy@desktop',
    },
  ]

  async sshKeysList(): Promise<SshKeyFromApi[]> {
    await pauseFor(250)
    return structuredClone(this.mockSshKeys)
  }

  async sshKeysAdd(params: SshKeysAddRequest): Promise<SshKeyFromApi> {
    await pauseFor(250)
    const parts = params.key.trim().split(/\s+/)
    const newKey: SshKeyFromApi = {
      algorithm: parts[0] || 'ssh-ed25519',
      fingerprint: Array.from({ length: 16 }, () =>
        Math.floor(Math.random() * 256)
          .toString(16)
          .padStart(2, '0'),
      ).join(':'),
      hostname: parts.slice(2).join(' ') || '',
    }
    this.mockSshKeys = [...this.mockSshKeys, newKey]
    this.logActivity(
      'ssh',
      'created',
      `Added SSH key '${newKey.hostname || newKey.algorithm}'`,
    )
    return newKey
  }

  async sshKeysDelete(params: SshKeysDeleteRequest): Promise<null> {
    await pauseFor(250)
    const deleted = this.mockSshKeys.find(
      k => k.fingerprint === params.fingerprint,
    )
    this.mockSshKeys = this.mockSshKeys.filter(
      k => k.fingerprint !== params.fingerprint,
    )
    if (deleted)
      this.logActivity(
        'ssh',
        'deleted',
        `Removed SSH key '${deleted.hostname || deleted.algorithm}'`,
      )
    return null
  }

  private mockActivityNextId = 25

  private logActivity(
    category: string,
    action: string,
    summary: string,
    success = true,
    error: string | null = null,
  ): void {
    this.mockActivity.unshift({
      id: this.mockActivityNextId++,
      timestamp: new Date().toISOString(),
      category,
      action,
      success,
      summary,
      error,
    })
  }

  private mockActivity: ActivityEntry[] = Array.from(
    { length: 25 },
    (_, i) => ({
      id: i,
      timestamp: new Date(Date.now() - i * 1000 * 60 * 60 * 24).toISOString(),
      category: ['profile', 'wifi', 'vpn-client', 'device', 'auth'][i % 5],
      action: ['created', 'updated', 'deleted', 'enabled', 'login'][i % 5],
      success: i !== 3,
      summary: [
        "Created profile 'Guest'",
        "Updated WiFi settings (SSID: 'MyNetwork')",
        "Deleted outbound VPN 'Mullvad US'",
        "Failed to enable outbound VPN 'NordVPN'",
        'Logged in from 192.168.1.23 (Admin profile) using a browser',
      ][i % 5],
      error: i === 3 ? 'VpnChainCycle: would create a loop' : null,
    }),
  )

  async activityList(
    params: ActivityListParams = {},
  ): Promise<ActivityListResponse> {
    await pauseFor(100)
    const offset = params.offset ?? 0
    const limit = params.limit ?? 50
    return {
      entries: this.mockActivity.slice(offset, offset + limit),
      total: this.mockActivity.length,
    }
  }

  async activityDelete(params: { id: number }): Promise<null> {
    await pauseFor(100)
    this.mockActivity = this.mockActivity.filter(e => e.id !== params.id)
    return null
  }

  async activityClear(): Promise<null> {
    await pauseFor(100)
    this.mockActivity = []
    return null
  }

  async backupCreate(
    params: RpcParamType<Api, 'backup.create'>,
  ): Promise<BackupCreateRes> {
    await pauseFor(500)
    return {
      guid: 'mock-backup-guid',
      filename: 'backup-startwrt-2026-03-19.swbk',
    }
  }

  async backupRestore(
    params: RpcParamType<Api, 'backup.restore'>,
  ): Promise<BackupRestoreRes> {
    await pauseFor(250)
    return { upload: 'mock-restore-guid' }
  }

  async diagnosticsCreate(): Promise<DiagnosticsCreateRes> {
    await pauseFor(500)
    return {
      guid: 'mock-diag-guid',
      filename: 'diagnostics-startwrt-2026-03-19.log.gz',
    }
  }

  /**
   * Check if WAN IPv6 is enabled in mock UCI data
   */
  private isWanIpv6Enabled(): boolean {
    return this.mockEthernet.wan_ipv6
  }

  /**
   * Check if LAN IPv6 is enabled in mock UCI data
   */
  private isLanIpv6Enabled(): boolean {
    return this.mockLanIpv6.slaac
  }
}

export const mockUci: Record<string, UciFile<UciSection>> = {
  network: {
    sections: [
      {
        type: 'interface',
        name: 'wan',
        options: {
          proto: 'dhcp',
          device: 'eth0.2',
          peerdns: '1',
        },
        lists: { dns: [] },
      },
      {
        type: 'interface',
        name: 'wan6',
        options: {
          proto: 'dhcpv6',
          reqaddress: 'try',
          reqprefix: 'auto',
          device: '@wan',
        },
        lists: {},
      },
      {
        type: 'device',
        name: null,
        options: {
          name: 'eth0.2',
          macaddr: 'AA:BB:CC:DD:EE:01',
        },
        lists: {},
      },
      {
        type: 'interface',
        name: 'lan',
        options: {
          proto: 'static',
          device: 'br-lan',
          ipaddr: '192.168.0.1',
          netmask: '255.255.0.0',
          ip6assign: '64',
          ip6addr: 'fd00::1/64',
        },
        lists: {},
      },
      {
        type: 'device',
        name: 'br_lan',
        options: {
          name: 'br-lan',
          type: 'bridge',
        },
        lists: {
          ports: ['eth1', 'eth2', 'eth3'],
        },
      },
      {
        type: 'device',
        name: 'wan_eth0',
        options: {
          name: 'eth0',
        },
        lists: {},
      },
    ],
    modified: new Date().toISOString(),
  },
  ddns: {
    sections: [
      {
        type: 'service',
        name: 'wan',
        options: {
          enabled: '1',
          service_name: 'dyndns.org',
          username: 'myuser',
          password: 'mypass',
          domain: 'myhost.dyndns.org',
          lookup_host: 'myhost.dyndns.org',
          ip_source: 'network',
          ip_network: 'wan',
        },
        lists: {},
      },
    ],
    modified: new Date().toISOString(),
  },
  dhcp: {
    sections: [dhcpLanSlaacDhcpv6, ...mockDhcpHosts],
    modified: new Date().toISOString(),
  },
  firewall: {
    sections: [],
    modified: new Date().toISOString(),
  },
}
