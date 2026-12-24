import { Injectable, inject } from '@angular/core'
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
  SetPasswordReq,
  SetPreferencesReq,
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
  LogsResponse,
  LogsFollowStream,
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
import type { RpcStreamOptions } from '@start9labs/start-core'
import { RpcService } from '../rpc.service'
import type { Api, RpcParamType, RpcReturnType } from './bindings'

@Injectable({
  providedIn: 'root',
})
export class LiveApiService extends ApiService {
  private readonly rpc = inject(RpcService)

  async login(params: LoginReq): Promise<RpcReturnType<Api, 'auth.login'>> {
    return this.rpc.request({ method: 'auth.login', params })
  }

  checkEnrollment(): Promise<unknown> {
    return this.rpc.probe({ method: 'auth.key.list', params: {} })
  }

  async setTimezone(params: { timezone: string }): Promise<null> {
    return this.rpc.request({ method: 'system.set-timezone', params })
  }

  async getTimezones(): Promise<string[]> {
    return this.rpc.request({ method: 'system.get-timezones', params: {} })
  }

  async logout(): Promise<RpcReturnType<Api, 'auth.logout'>> {
    return this.rpc.request({ method: 'auth.logout', params: {} })
  }

  async exec(params: ExecReq): Promise<ExecRes> {
    return this.rpc.request({ method: 'exec', params })
  }

  async getFile(params: GetFileReq): Promise<GetFileRes> {
    return this.rpc.request({ method: 'file.get', params })
  }

  async setFile(params: SetFileReq): Promise<null> {
    return this.rpc.request({ method: 'file.set', params })
  }

  async getUci(params: GetUciReq): Promise<GetUciRes> {
    return this.rpc.request({ method: 'uci.get', params })
  }

  async setUci(params: SetUciReq): Promise<SetUciRes> {
    return this.rpc.request({ method: 'uci.set', params })
  }

  async systemInfo(timeout?: number): Promise<SystemInfoRes> {
    return this.rpc.request({ method: 'system.info', params: {}, timeout })
  }

  async configCheck(): Promise<ConfigCheck> {
    return this.rpc.request({ method: 'config.check', params: {} })
  }

  async profilesWanOverlaps(): Promise<WanOverlap[]> {
    return this.rpc.request({ method: 'profiles.wan-overlaps', params: {} })
  }

  async systemNewerVersions(): Promise<VersionInfo[]> {
    return this.rpc.request({ method: 'system.newer-versions', params: {} })
  }

  async systemUpdate(
    params: SystemUpdateReq,
    options?: RpcStreamOptions,
  ): Promise<SystemUpdateStream> {
    return this.rpc.streams.system.update(params, options)
  }

  async systemRestart(): Promise<null> {
    return this.rpc.request({ method: 'system.restart', params: {} })
  }

  async setPassword(params: SetPasswordReq): Promise<null> {
    return this.rpc.request({ method: 'auth.set-password', params })
  }

  async setPreferences(
    params: SetPreferencesReq,
  ): Promise<RpcReturnType<Api, 'system.set-preferences'>> {
    return this.rpc.request({ method: 'system.set-preferences', params })
  }

  async vpnServerList(): Promise<VpnServers> {
    return this.rpc.request({ method: 'vpn-server.list', params: {} })
  }

  async vpnServerSet(params: VpnServerSetArgs): Promise<null> {
    return this.rpc.request({ method: 'vpn-server.set', params })
  }

  async vpnServerDelete(params: VpnServerDeleteArgs): Promise<null> {
    return this.rpc.request({ method: 'vpn-server.delete', params })
  }

  async vpnServerPeerAdd(
    params: VpnServerPeerAddArgs,
  ): Promise<VpnServerPeerAddResponse> {
    return this.rpc.request({ method: 'vpn-server.peer-add', params })
  }

  async vpnServerPeerDelete(params: VpnServerPeerDeleteArgs): Promise<null> {
    return this.rpc.request({ method: 'vpn-server.peer-delete', params })
  }

  async vpnServerPeerRename(params: VpnServerPeerRenameArgs): Promise<null> {
    return this.rpc.request({ method: 'vpn-server.peer-rename', params })
  }

  async vpnServerPeerSetDnsInjection(
    params: RpcParamType<Api, 'vpn-server.peer-set-dns-injection'>,
  ): Promise<RpcReturnType<Api, 'vpn-server.peer-set-dns-injection'>> {
    return this.rpc.request({
      method: 'vpn-server.peer-set-dns-injection',
      params,
    })
  }

  async wifiGet(): Promise<WifiConfig> {
    return this.rpc.request({ method: 'wifi.get', params: {} })
  }

  async wifiSet(params: WifiConfig): Promise<WifiSetResult> {
    return this.rpc.request({ method: 'wifi.set', params })
  }

  async wifiGeneratePassword(): Promise<string> {
    return this.rpc.request({ method: 'wifi.generate-password', params: {} })
  }

  async wifiRegulatory(): Promise<WifiRegulatory> {
    return this.rpc.request({ method: 'wifi.regulatory', params: {} })
  }

  async wifiBlackoutGet(): Promise<ScheduleWindow[]> {
    return this.rpc.request({ method: 'wifi.blackout-get', params: {} })
  }

  async wifiBlackoutSet(
    params: WifiBlackoutSetReq,
  ): Promise<WifiBlackoutSetResult> {
    return this.rpc.request({ method: 'wifi.blackout-set', params })
  }

  async profilesList(): Promise<ProfileId[]> {
    return this.rpc.request({ method: 'profiles.list', params: {} })
  }

  async profileGet(params: ProfileIdOpt): Promise<SecurityProfile> {
    return this.rpc.request({ method: 'profiles.get', params })
  }

  async profileCreate(params: ProfileCreateInput): Promise<ProfileId> {
    return this.rpc.request({ method: 'profiles.create', params })
  }

  async profileUpdate(params: ProfileUpdateInput): Promise<ProfileId> {
    return this.rpc.request({ method: 'profiles.set', params })
  }

  async profileDelete(
    params: ProfileDeleteParams,
  ): Promise<ProfileDeleteResult> {
    return this.rpc.request({ method: 'profiles.delete', params })
  }

  async profileScheduleGet(params: {
    interface: string
  }): Promise<ScheduleWindow[]> {
    return this.rpc.request({ method: 'profiles.schedule-get', params })
  }

  async profileScheduleSet(params: {
    interface: string
    windows: ScheduleWindow[]
  }): Promise<null> {
    return this.rpc.request({ method: 'profiles.schedule-set', params })
  }

  async checkInitialized(): Promise<CheckInitializedRes> {
    return this.rpc.request({
      method: 'auth.check-initialized',
      params: {},
    })
  }

  async setInitialPassword(
    params: SetInitialPasswordReq,
  ): Promise<RpcReturnType<Api, 'auth.set-initial-password'>> {
    return this.rpc.request({
      method: 'auth.set-initial-password',
      params,
    })
  }

  async setupStatus(timeout?: number): Promise<SetupStatusRes> {
    return this.rpc.request({
      method: 'setup.status',
      params: {},
      timeout,
    })
  }

  async setupFlash(
    params: SetupFlashReq,
    options?: RpcStreamOptions,
  ): Promise<SetupFlashStream> {
    return this.rpc.streams.setup.flash(params, options)
  }

  async adoptStatus(): Promise<AdoptStatusRes> {
    return this.rpc.request({
      method: 'adopt.status',
      params: {},
    })
  }

  async adoptApply(
    params: AdoptApplyReq,
    timeout?: number,
  ): Promise<AdoptApplyRes> {
    return this.rpc.request({
      method: 'adopt.apply',
      params,
      timeout,
    })
  }

  async systemFactoryReset(): Promise<null> {
    return this.rpc.request({
      method: 'system.factory-reset',
      params: {},
    })
  }

  async systemLogs(): Promise<LogsResponse> {
    return this.rpc.request({ method: 'system.logs', params: {} })
  }

  async followLogs(options?: RpcStreamOptions): Promise<LogsFollowStream> {
    return this.rpc.streams.system.logsFollow({}, options)
  }

  async devicesList(): Promise<DeviceFromApi[]> {
    return this.rpc.request({ method: 'devices.list', params: {} })
  }

  async devicesUpdate(params: DeviceUpdateReq): Promise<null> {
    return this.rpc.request({ method: 'devices.update', params })
  }

  async devicesSetAutoForward(params: {
    mac: string
    allow: boolean
  }): Promise<null> {
    return this.rpc.request({ method: 'devices.set-auto-forward', params })
  }

  async devicesSetDnsInjection(
    params: RpcParamType<Api, 'devices.set-dns-injection'>,
  ): Promise<RpcReturnType<Api, 'devices.set-dns-injection'>> {
    return this.rpc.request({ method: 'devices.set-dns-injection', params })
  }

  async devicesSetRouterAdvertisements(
    params: RpcParamType<Api, 'devices.set-router-advertisements'>,
  ): Promise<RpcReturnType<Api, 'devices.set-router-advertisements'>> {
    return this.rpc.request({
      method: 'devices.set-router-advertisements',
      params,
    })
  }

  async dnsInjectedList(): Promise<InjectedDnsRecordFromApi[]> {
    return this.rpc.request({ method: 'dns.injected-list', params: {} })
  }

  async devicesForget(params: { mac: string }): Promise<null> {
    return this.rpc.request({ method: 'devices.forget', params })
  }

  async devicesDataUsage(
    params: DeviceDataUsageReq,
  ): Promise<DataUsagePointFromApi[]> {
    return this.rpc.request({ method: 'devices.data-usage', params })
  }

  async lanIpv4Get(): Promise<LanIpv4Response> {
    return this.rpc.request({ method: 'lan.ipv4-get', params: {} })
  }

  async lanIpv4Set(params: LanIpv4SetRequest): Promise<null> {
    return this.rpc.request({ method: 'lan.ipv4-set', params })
  }

  async lanIpv6Get(): Promise<LanIpv6Response> {
    return this.rpc.request({ method: 'lan.ipv6-get', params: {} })
  }

  async lanIpv6Set(params: LanIpv6SetRequest): Promise<null> {
    return this.rpc.request({ method: 'lan.ipv6-set', params })
  }

  async wanIpv4Get(): Promise<WanIpv4Response> {
    return this.rpc.request({ method: 'wan.ipv4-get', params: {} })
  }

  async wanIpv4Set(params: WanIpv4SetRequest): Promise<null> {
    return this.rpc.request({ method: 'wan.ipv4-set', params })
  }

  async wanIpv6Get(): Promise<WanIpv6Response> {
    return this.rpc.request({ method: 'wan.ipv6-get', params: {} })
  }

  async wanIpv6Set(params: WanIpv6SetRequest): Promise<null> {
    return this.rpc.request({ method: 'wan.ipv6-set', params })
  }

  async wanMacGet(): Promise<WanMacResponse> {
    return this.rpc.request({ method: 'wan.mac-get', params: {} })
  }

  async wanMacSet(params: WanMacSetRequest): Promise<null> {
    return this.rpc.request({ method: 'wan.mac-set', params })
  }

  async wanDnsGet(): Promise<WanDnsResponse> {
    return this.rpc.request({ method: 'wan.dns-get', params: {} })
  }

  async wanDnsSet(params: WanDnsSetRequest): Promise<null> {
    return this.rpc.request({ method: 'wan.dns-set', params })
  }

  async wanDdnsGet(): Promise<WanDdnsResponse> {
    return this.rpc.request({ method: 'wan.ddns-get', params: {} })
  }

  async wanDdnsSet(params: WanDdnsSetRequest): Promise<null> {
    return this.rpc.request({ method: 'wan.ddns-set', params })
  }

  async publishedPortsList(): Promise<PublishedPortFromApi[]> {
    return this.rpc.request({ method: 'published-ports.list', params: {} })
  }

  async publishedPortsSet(
    params: PublishedPortsSetRequest,
  ): Promise<PublishedPortsSetResult> {
    return this.rpc.request({ method: 'published-ports.set', params })
  }

  async publishedPortsAutoList(): Promise<AutomaticPortUseFromApi[]> {
    return this.rpc.request({
      method: 'published-ports.auto-list',
      params: {},
    })
  }

  async vpnClientList(): Promise<OutboundVpn[]> {
    return this.rpc.request({ method: 'vpn-client.list', params: {} })
  }

  async vpnClientCreate(
    params: OutboundVpnCreateRequest,
  ): Promise<OutboundVpnCreateResponse> {
    return this.rpc.request({ method: 'vpn-client.create', params })
  }

  async vpnClientUpdate(params: OutboundVpnUpdateRequest): Promise<null> {
    return this.rpc.request({ method: 'vpn-client.update', params })
  }

  async vpnClientDelete(params: OutboundVpnDeleteRequest): Promise<null> {
    return this.rpc.request({ method: 'vpn-client.delete', params })
  }

  async vpnClientSetEnabled(
    params: OutboundVpnSetEnabledRequest,
  ): Promise<null> {
    return this.rpc.request({ method: 'vpn-client.set-enabled', params })
  }

  async ethernetGet(): Promise<EthernetConfig> {
    return this.rpc.request({ method: 'ethernet.get', params: {} })
  }

  async accessPointList(): Promise<AccessPoint[]> {
    return this.rpc.request({ method: 'access-point.list', params: {} })
  }

  async accessPointUnpair(params: { name: string }): Promise<null> {
    return this.rpc.request({ method: 'access-point.unpair', params })
  }

  async accessPointSetPorts(params: AccessPointSetPorts): Promise<null> {
    return this.rpc.request({ method: 'access-point.set-ports', params })
  }

  async accessPointUpdate(params: AccessPointUpdate): Promise<string[]> {
    return this.rpc.request({ method: 'access-point.update', params })
  }

  async accessPointCandidates(): Promise<AccessPointCandidate[]> {
    return this.rpc.request({
      method: 'access-point.adoption.candidates',
      params: {},
    })
  }

  async accessPointAdopt(
    params: AccessPointAdopt,
  ): Promise<AccessPointAdopted> {
    return this.rpc.request({ method: 'access-point.adoption.adopt', params })
  }

  async accessPointAdoptionCode(): Promise<AdoptionCode> {
    return this.rpc.request({
      method: 'access-point.adoption.code',
      params: {},
    })
  }

  async ethernetSet(params: EthernetSetConfig): Promise<EthernetSetResult> {
    return this.rpc.request({ method: 'ethernet.set', params })
  }

  async ethernetRemoveUsbPort(
    params: RpcParamType<Api, 'ethernet.remove-usb-port'>,
  ): Promise<null> {
    return this.rpc.request({ method: 'ethernet.remove-usb-port', params })
  }

  async sshKeysList(): Promise<SshKeyFromApi[]> {
    return this.rpc.request({ method: 'ssh-keys.list', params: {} })
  }

  async sshKeysAdd(params: SshKeysAddRequest): Promise<SshKeyFromApi> {
    return this.rpc.request({ method: 'ssh-keys.add', params })
  }

  async sshKeysDelete(params: SshKeysDeleteRequest): Promise<null> {
    return this.rpc.request({ method: 'ssh-keys.delete', params })
  }

  async activityList(
    params: ActivityListParams = {},
  ): Promise<ActivityListResponse> {
    return this.rpc.request({ method: 'activity.list', params })
  }

  async activityDelete(params: { id: number }): Promise<null> {
    return this.rpc.request({ method: 'activity.delete', params })
  }

  async activityClear(): Promise<null> {
    return this.rpc.request({ method: 'activity.clear', params: {} })
  }

  async backupCreate(
    params: RpcParamType<Api, 'backup.create'>,
  ): Promise<BackupCreateRes> {
    return this.rpc.request({ method: 'backup.create', params })
  }

  async backupRestore(
    params: RpcParamType<Api, 'backup.restore'>,
  ): Promise<BackupRestoreRes> {
    return this.rpc.request({ method: 'backup.restore', params })
  }

  async diagnosticsCreate(): Promise<DiagnosticsCreateRes> {
    return this.rpc.request({ method: 'diagnostics.create', params: {} })
  }
}
