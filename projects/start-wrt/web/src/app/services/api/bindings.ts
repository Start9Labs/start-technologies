import type { z } from 'zod'
import type * as schemas from './bindings.schemas'
export type RpcHandler = {
  _PARAMS: unknown
  _RETURN?: unknown
  _ITEM?: unknown
  _FINAL?: unknown
  _CHILDREN?: { [name: string]: RpcHandler }
}

export type RpcMethod<Root extends RpcHandler> =
  | (Root extends { _RETURN: unknown } ? '' : never)
  | (Root extends { _CHILDREN: infer Children }
      ? {
          [Name in keyof Children & string]: Children[Name] extends RpcHandler
            ? RpcMethod<Children[Name]> extends infer ChildMethod extends string
              ? ChildMethod extends ''
                ? Name
                : `${Name}.${ChildMethod}`
              : never
            : never
        }[keyof Children & string]
      : never)

export type RpcEndpointType<
  Root extends RpcHandler,
  Method extends string,
> = Method extends ''
  ? Root extends { _RETURN: unknown }
    ? Root
    : never
  : Root extends { _CHILDREN: infer Children }
    ? Method extends `${infer Head}.${infer Tail}`
      ? Head extends keyof Children
        ? Children[Head] extends RpcHandler
          ? RpcEndpointType<Children[Head], Tail>
          : never
        : never
      : Method extends keyof Children
        ? Children[Method] extends RpcHandler
          ? RpcEndpointType<Children[Method], ''>
          : never
        : never
    : never

export type RpcEndpointField<
  Endpoint,
  Field extends PropertyKey,
> = Endpoint extends { _RETURN: unknown }
  ? Field extends keyof Endpoint
    ? Endpoint[Field]
    : unknown
  : never

export type RpcParamType<
  Root extends RpcHandler,
  Method extends string,
> = RpcEndpointField<RpcEndpointType<Root, Method>, '_PARAMS'>

export type RpcReturnType<
  Root extends RpcHandler,
  Method extends string,
> = RpcEndpointField<RpcEndpointType<Root, Method>, '_RETURN'>

export type RpcStreamItemType<
  Root extends RpcHandler,
  Method extends string,
> = RpcEndpointField<RpcEndpointType<Root, Method>, '_ITEM'>

export type RpcStreamFinalType<
  Root extends RpcHandler,
  Method extends string,
> = RpcEndpointField<RpcEndpointType<Root, Method>, '_FINAL'>

export type RpcIsStreaming<Root extends RpcHandler, Method extends string> = [
  RpcEndpointType<Root, Method>,
] extends [never]
  ? never
  : unknown extends RpcStreamItemType<Root, Method>
    ? boolean
    : [RpcStreamItemType<Root, Method>] extends [never]
      ? false
      : true

export type RpcStreamingMethod<Root extends RpcHandler> = {
  [Method in RpcMethod<Root>]: RpcIsStreaming<Root, Method> extends false
    ? never
    : Method
}[RpcMethod<Root>]

export type RpcSchemaTree<Schema> = {
  [Key in keyof Schema as Key extends '_OPAQUE'
    ? never
    : Key]: Key extends '_PARAMS'
    ? Schema[Key] extends z.ZodType
      ? z.input<Schema[Key]>
      : never
    : Key extends '_RETURN' | '_ITEM' | '_FINAL'
      ? Schema[Key] extends z.ZodType
        ? z.output<Schema[Key]>
        : never
      : Key extends '_CHILDREN'
        ? { [Name in keyof Schema[Key]]: RpcSchemaTree<Schema[Key][Name]> }
        : never
}
export type ActivityDeleteParamsInput = z.input<
  typeof schemas.ActivityDeleteParams
>
export type ActivityEntry = z.output<typeof schemas.ActivityEntry>
export type ActivityListParamsInput = z.input<typeof schemas.ActivityListParams>
export type AdoptApplyReqInput = z.input<typeof schemas.AdoptApplyReq>
export type AdoptChange = z.output<typeof schemas.AdoptChange>
export type AdoptParamsInput = z.input<typeof schemas.AdoptParams>
export type AdoptResponse = z.output<typeof schemas.AdoptResponse>
export type AnyVerifyingKeyInput = z.input<typeof schemas.AnyVerifyingKey>
export type ApChannel = z.output<typeof schemas.ApChannel>
export type ApUpdateStage = z.output<typeof schemas.ApUpdateStage>
export type ApUpdateState = z.output<typeof schemas.ApUpdateState>

/**
 * One automatic port use for the published-ports UI.
 */
export type AutomaticPortUse = z.output<typeof schemas.AutomaticPortUse>
export type BackupCreateParamsInput = z.input<typeof schemas.BackupCreateParams>
export type BackupRestoreParamsInput = z.input<
  typeof schemas.BackupRestoreParams
>
export type BlackoutSetResult = z.output<typeof schemas.BlackoutSetResult>
export type BlackoutWindow = z.output<typeof schemas.BlackoutWindow>
export type BlackoutWindowInput = z.input<typeof schemas.BlackoutWindow>

/**
 * A router waiting to be adopted, as the main router sees it.
 */
export type Candidate = z.output<typeof schemas.Candidate>
export type CheckInitializedRes = z.output<typeof schemas.CheckInitializedRes>

/**
 * A device on an access point: which port or radio it is on, and its VLAN.
 */
export type ClientInfo = z.output<typeof schemas.ClientInfo>

/**
 * What the pre-adoption page shows.
 */
export type CodeResponse = z.output<typeof schemas.CodeResponse>
export type ConfigProblem = z.output<typeof schemas.ConfigProblem>

/**
 * A page of the StartWRT UI, named by its route. Settings, which holds the recovery tools,
 * is never one.
 */
export type ConfigView = z.output<typeof schemas.ConfigView>

/**
 * A requirement the router's configuration contradicts. Without a remedy it blocks adoption.
 */
export type Conflict = z.output<typeof schemas.Conflict>
export type DataUsagePeriodInput = z.input<typeof schemas.DataUsagePeriod>
export type DataUsagePoint = z.output<typeof schemas.DataUsagePoint>
export type DdnsProvider = z.output<typeof schemas.DdnsProvider>
export type DdnsProviderInput = z.input<typeof schemas.DdnsProvider>
export type DeleteArgsInput = z.input<typeof schemas.DeleteArgs>

/**
 * A published port deleted with the profile it forwards into.
 */
export type DeletedPublishedPort = z.output<typeof schemas.DeletedPublishedPort>
export type DeletedReservation = z.output<typeof schemas.DeletedReservation>

/**
 * A device that keeps a reservation or published port for the profile it is
 * leaving. They apply again when it returns.
 */
export type DeviceLeavingProfile = z.output<typeof schemas.DeviceLeavingProfile>
export type DeviceMacReqInput = z.input<typeof schemas.DeviceMacReq>
export type DeviceStatus = z.output<typeof schemas.DeviceStatus>
export type DeviceUpdateReqInput = z.input<typeof schemas.DeviceUpdateReq>
export type DirGetArgsInput = z.input<typeof schemas.DirGetArgs>
export type DiskState = z.output<typeof schemas.DiskState>
export type DnsMode = z.output<typeof schemas.DnsMode>
export type DnsModeInput = z.input<typeof schemas.DnsMode>

/**
 * A single DNS server entry with protocol info.
 * `ssl: false` = plain UDP on port 53.
 * `ssl: true`  = DNS-over-HTTPS via SmartDNS (`server-https`).
 */
export type DnsServer = z.output<typeof schemas.DnsServer>

/**
 * A single DNS server entry with protocol info.
 * `ssl: false` = plain UDP on port 53.
 * `ssl: true`  = DNS-over-HTTPS via SmartDNS (`server-https`).
 */
export type DnsServerInput = z.input<typeof schemas.DnsServer>
export type EncryptedWireInput = z.input<typeof schemas.EncryptedWire>
export type ExecReqInput = z.input<typeof schemas.ExecReq>
export type ExecRes = z.output<typeof schemas.ExecRes>
export type FileContents = z.output<typeof schemas.FileContents>
export type FileType = z.output<typeof schemas.FileType>
export type FlashModeInput = z.input<typeof schemas.FlashMode>
export type FollowLogsParamsInput = z.input<typeof schemas.FollowLogsParams>
export type GetArgsInput = z.input<typeof schemas.GetArgs>
export type GetFileArgsInput = z.input<typeof schemas.GetFileArgs>
export type Guid = z.output<typeof schemas.Guid>

/**
 * Proof that a set of auth keys was unenrolled — removed from the persisted
 * and ephemeral signer stores with any continuations they opened killed.
 * Obtained via [`SignatureAuthorizationContext::unenroll`], or [`Self::unenroll`]
 * from inside a db transaction.
 */
export type HasUnenrolledKeys = z.output<typeof schemas.HasUnenrolledKeys>
export type InjectedDnsRecord = z.output<typeof schemas.InjectedDnsRecord>

/**
 * One run of the access point's daemon and an interruption in it.
 */
export type InterruptionMark = z.output<typeof schemas.InterruptionMark>
export type IoFormatInput = z.input<typeof schemas.IoFormat>
export type Ipv4Reservation = z.output<typeof schemas.Ipv4Reservation>
export type LanIpv4Response = z.output<typeof schemas.LanIpv4Response>
export type LanIpv4SetRequestInput = z.input<typeof schemas.LanIpv4SetRequest>
export type LanIpv6Response = z.output<typeof schemas.LanIpv6Response>
export type LanIpv6SetRequestInput = z.input<typeof schemas.LanIpv6SetRequest>
export type ListKeysParamsInput = z.input<typeof schemas.ListKeysParams>
export type LogEntry = z.output<typeof schemas.LogEntry>
export type LogoutParamsInput = z.input<typeof schemas.LogoutParams>
export type MacStrategy = z.output<typeof schemas.MacStrategy>
export type MacStrategyInput = z.input<typeof schemas.MacStrategy>
export type OutboundVpnCreateRequestInput = z.input<
  typeof schemas.OutboundVpnCreateRequest
>
export type OutboundVpnCreateResponse = z.output<
  typeof schemas.OutboundVpnCreateResponse
>
export type OutboundVpnDeleteRequestInput = z.input<
  typeof schemas.OutboundVpnDeleteRequest
>
export type OutboundVpnSetEnabledRequestInput = z.input<
  typeof schemas.OutboundVpnSetEnabledRequest
>
export type OutboundVpnStatus = z.output<typeof schemas.OutboundVpnStatus>
export type OutboundVpnUpdateRequestInput = z.input<
  typeof schemas.OutboundVpnUpdateRequest
>

/**
 * Response from adding a peer
 */
export type PeerAddResponse = z.output<typeof schemas.PeerAddResponse>
export type PeerDeleteArgsInput = z.input<typeof schemas.PeerDeleteArgs>
export type PeerRenameArgsInput = z.input<typeof schemas.PeerRenameArgs>
export type PeerSetDnsInjectionArgsInput = z.input<
  typeof schemas.PeerSetDnsInjectionArgs
>
export type PortInfo = z.output<typeof schemas.PortInfo>
export type ProfileId = z.output<typeof schemas.ProfileId>
export type ProfileIdOptInput = z.input<typeof schemas.ProfileIdOpt>
export type ProgressUnits = z.output<typeof schemas.ProgressUnits>
export type Protocol = z.output<typeof schemas.Protocol>
export type ProtocolInput = z.input<typeof schemas.Protocol>
export type PublishedPortStatus = z.output<typeof schemas.PublishedPortStatus>

/**
 * A radio by its wireless-config name, with the bands its phy serves.
 */
export type RadioInfo = z.output<typeof schemas.RadioInfo>
export type RemoveUsbPortRequestInput = z.input<
  typeof schemas.RemoveUsbPortRequest
>
export type ResetPasswordParamsInput = z.input<
  typeof schemas.ResetPasswordParams
>

/**
 * A router with no marker is a main router. An adopted router is an access
 * point of its main router.
 */
export type RouterRole = z.output<typeof schemas.RouterRole>
export type ScheduleGetParamsInput = z.input<typeof schemas.ScheduleGetParams>
export type ScheduleWindow = z.output<typeof schemas.ScheduleWindow>
export type ScheduleWindowInput = z.input<typeof schemas.ScheduleWindow>
export type Section = z.output<typeof schemas.Section>
export type SectionInput = z.input<typeof schemas.Section>
export type Session = z.output<typeof schemas.Session>
export type SetAutoForwardRequestInput = z.input<
  typeof schemas.SetAutoForwardRequest
>
export type SetDnsInjectionReqInput = z.input<typeof schemas.SetDnsInjectionReq>
export type SetFileArgsInput = z.input<typeof schemas.SetFileArgs>
export type SetPortsParamsInput = z.input<typeof schemas.SetPortsParams>
export type SetPreferencesReqInput = z.input<typeof schemas.SetPreferencesReq>
export type SetRoleParamsInput = z.input<typeof schemas.SetRoleParams>
export type SetRouterAdvertisementsReqInput = z.input<
  typeof schemas.SetRouterAdvertisementsReq
>
export type SetTimezoneParamsInput = z.input<typeof schemas.SetTimezoneParams>

/**
 * Legacy NDJSON adds Complete/Error; typed RPC carries completion in its terminal.
 */
export type SetupEvent = z.output<typeof schemas.SetupEvent>
export type SniPortUse = z.output<typeof schemas.SniPortUse>
export type SpeedData = z.output<typeof schemas.SpeedData>
export type SshKeyAddParamsInput = z.input<typeof schemas.SshKeyAddParams>
export type SshKeyDeleteParamsInput = z.input<typeof schemas.SshKeyDeleteParams>
export type SshKeyResponse = z.output<typeof schemas.SshKeyResponse>
export type SystemInfoResponse = z.output<typeof schemas.SystemInfoResponse>
export type UnpairParamsInput = z.input<typeof schemas.UnpairParams>
export type UpdateParamsInput = z.input<typeof schemas.UpdateParams>
export type UpdateSystemParamsInput = z.input<typeof schemas.UpdateSystemParams>
export type UpdateSystemRes = z.output<typeof schemas.UpdateSystemRes>
export type UsbPortStatus = z.output<typeof schemas.UsbPortStatus>
export type VerifyPasswordParamsInput = z.input<
  typeof schemas.VerifyPasswordParams
>
export type VersionInfo = z.output<typeof schemas.VersionInfo>

/**
 * VPN server configuration for set/create requests
 */
export type VpnServerConfigInput = z.input<typeof schemas.VpnServerConfig>

/**
 * Peer configuration for VPN server
 */
export type VpnServerPeer = z.output<typeof schemas.VpnServerPeer>

/**
 * Peer configuration for VPN server
 */
export type VpnServerPeerInput = z.input<typeof schemas.VpnServerPeer>
export type WanAccess = z.output<typeof schemas.WanAccess>
export type WanAccessInput = z.input<typeof schemas.WanAccess>
export type WanIpv4Mode = z.output<typeof schemas.WanIpv4Mode>
export type WanIpv4ModeInput = z.input<typeof schemas.WanIpv4Mode>
export type WanIpv6Mode = z.output<typeof schemas.WanIpv6Mode>
export type WanIpv6ModeInput = z.input<typeof schemas.WanIpv6Mode>
export type WanOverlap = z.output<typeof schemas.WanOverlap>
export type WifiRadio = z.output<typeof schemas.WifiRadio>
export type WifiRadioInput = z.input<typeof schemas.WifiRadio>
export type ActivityListResponse = z.output<typeof schemas.ActivityListResponse>
export type AddKeyParamsInput = z.input<typeof schemas.AddKeyParams>
export type AdoptApplyRes = z.output<typeof schemas.AdoptApplyRes>
export type AdoptStatusRes = z.output<typeof schemas.AdoptStatusRes>

/**
 * An access point's firmware update.
 */
export type ApUpdate = z.output<typeof schemas.ApUpdate>

/**
 * Enrolled sign-ins indexed by canonical DER64 SPKI.
 */
export type AuthKeys = z.output<typeof schemas.AuthKeys>
export type BackupCreateRes = z.output<typeof schemas.BackupCreateRes>
export type BackupRestoreRes = z.output<typeof schemas.BackupRestoreRes>
export type BandChannels = z.output<typeof schemas.BandChannels>
export type BlackoutWindowsInput = z.input<typeof schemas.BlackoutWindows>
export type ConfigFinding = z.output<typeof schemas.ConfigFinding>
export type DataUsageReqInput = z.input<typeof schemas.DataUsageReq>
export type Device = z.output<typeof schemas.Device>
export type DiagnosticsCreateRes = z.output<typeof schemas.DiagnosticsCreateRes>
export type DirEntry = z.output<typeof schemas.DirEntry>
export type EditArgsInput = z.input<typeof schemas.EditArgs>
export type EthernetInfo = z.output<typeof schemas.EthernetInfo>

/**
 * `ethernet.set` request: the desired port layout. With `preview`, nothing is
 * applied and the result lists the devices that keep settings for the profile
 * a reassigned port leaves.
 */
export type EthernetSetRequestInput = z.input<typeof schemas.EthernetSetRequest>
export type EthernetSetResult = z.output<typeof schemas.EthernetSetResult>
export type FollowLogsRes = z.output<typeof schemas.FollowLogsRes>

/**
 * An access point's hardware as it reports it: no assumed port count, and
 * radios from the kernel, not from its wireless config.
 */
export type Inventory = z.output<typeof schemas.Inventory>
export type LoginParamsInput = z.input<typeof schemas.LoginParams>
export type LogsResponse = z.output<typeof schemas.LogsResponse>
export type OutboundVpn = z.output<typeof schemas.OutboundVpn>
export type PasswordTypeInput = z.input<typeof schemas.PasswordType>
export type PeerAddArgsInput = z.input<typeof schemas.PeerAddArgs>

/**
 * `profiles.delete` request. With `preview`, nothing is deleted.
 */
export type ProfileDeleteRequestInput = z.input<
  typeof schemas.ProfileDeleteRequest
>

/**
 * The reservations and published ports deleted with the profile.
 */
export type ProfileDeleteResult = z.output<typeof schemas.ProfileDeleteResult>
export type ProfileSetRequestInput = z.input<typeof schemas.ProfileSetRequest>

/**
 * Progress state for a single phase or overall operation.
 * Wire-compatible with start-os's `Progress` (serialized as untagged).
 */
export type Progress = z.output<typeof schemas.Progress>
export type PublishedPort = z.output<typeof schemas.PublishedPort>
export type PublishedPortInputInput = z.input<typeof schemas.PublishedPortInput>
export type RemoveKeyParamsInput = z.input<typeof schemas.RemoveKeyParams>

/**
 * Persisted role marker (`/etc/startwrt/role.json`).
 */
export type RoleMarker = z.output<typeof schemas.RoleMarker>
export type ScheduleWindowsInput = z.input<typeof schemas.ScheduleWindows>
export type SetArgsInput = z.input<typeof schemas.SetArgs>
export type SetupStatusRes = z.output<typeof schemas.SetupStatusRes>
export type UciFile = z.output<typeof schemas.UciFile>
export type UciFileInput = z.input<typeof schemas.UciFile>

/**
 * VPN server configuration returned by list (excludes sensitive data)
 */
export type VpnServer = z.output<typeof schemas.VpnServer>
export type WanDdnsResponse = z.output<typeof schemas.WanDdnsResponse>
export type WanDdnsSetRequestInput = z.input<typeof schemas.WanDdnsSetRequest>
export type WanDnsResponse = z.output<typeof schemas.WanDnsResponse>
export type WanDnsSetRequestInput = z.input<typeof schemas.WanDnsSetRequest>
export type WanIpv4Response = z.output<typeof schemas.WanIpv4Response>
export type WanIpv4SetRequestInput = z.input<typeof schemas.WanIpv4SetRequest>
export type WanIpv6Response = z.output<typeof schemas.WanIpv6Response>
export type WanIpv6SetRequestInput = z.input<typeof schemas.WanIpv6SetRequest>
export type WanMacResponse = z.output<typeof schemas.WanMacResponse>
export type WanMacSetRequestInput = z.input<typeof schemas.WanMacSetRequest>

/**
 * An enabled IPv4 forward overlapping a router- or SNI-owned WAN port.
 */
export type WanPortCollision = z.output<typeof schemas.WanPortCollision>

/**
 * `wifi.set` request: the desired WiFi config. With `preview`, nothing is
 * applied and the result lists the Wi-Fi devices that keep settings for a
 * profile losing its last password.
 */
export type WifiSetRequestInput = z.input<typeof schemas.WifiSetRequest>
export type WifiSetResult = z.output<typeof schemas.WifiSetResult>

/**
 * One access point the main router has adopted
 * (`/etc/startwrt/access-points.json`).
 */
export type AccessPoint = z.output<typeof schemas.AccessPoint>

/**
 * `wifi.blackout-set` request: the blackout windows plus a confirmation flag.
 * A window covering the router's current time turns Wi-Fi off as soon as it is
 * saved, for every device on it. When the flag is false, `blackout-set` applies
 * nothing and reports that in `BlackoutSetResult` for a confirmation dialog;
 * with the flag true it saves the windows and applies them at once.
 */
export type BlackoutSetRequestInput = z.input<typeof schemas.BlackoutSetRequest>
export type ConfigCheck = z.output<typeof schemas.ConfigCheck>
export type FlashParamsInput = z.input<typeof schemas.FlashParams>

/**
 * Enrolled keys, including ephemeral ones, and the caller's own.
 */
export type KeyList = z.output<typeof schemas.KeyList>
export type NamedProgress = z.output<typeof schemas.NamedProgress>
export type PublishedPortsSetRequestInput = z.input<
  typeof schemas.PublishedPortsSetRequest
>

/**
 * [`set`] response. A non-empty collision list means nothing was applied —
 * the caller confirms and re-saves; empty means the request was applied.
 */
export type PublishedPortsSetResult = z.output<
  typeof schemas.PublishedPortsSetResult
>
export type SetInitialPasswordParamsInput = z.input<
  typeof schemas.SetInitialPasswordParams
>

/**
 * Response containing all VPN servers
 */
export type VpnServers = z.output<typeof schemas.VpnServers>
export type WifiRegulatory = z.output<typeof schemas.WifiRegulatory>

/**
 * An adopted access point compared with the main router's firmware.
 * Computed on read and never persisted.
 */
export type AccessPointListing = z.output<typeof schemas.AccessPointListing>

/**
 * Snapshot of overall + per-phase progress, sent over WebSocket.
 */
export type FullProgress = z.output<typeof schemas.FullProgress>
export type StatusResponse = z.output<typeof schemas.StatusResponse>
export type Api = RpcSchemaTree<typeof schemas.Api>
