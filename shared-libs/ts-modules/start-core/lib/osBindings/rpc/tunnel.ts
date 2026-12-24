import type { z } from 'zod'
import type * as schemas from './tunnel.schemas'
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
export type AddDnsRecordParamsInput = z.input<typeof schemas.AddDnsRecordParams>

/**
 * JSON Patch 'add' operation representation
 */
export type AddOperation = z.output<typeof schemas.AddOperation>
export type AddPinholeParamsInput = z.input<typeof schemas.AddPinholeParams>
export type AddPortForwardParamsInput = z.input<
  typeof schemas.AddPortForwardParams
>
export type AddSubnetParamsInput = z.input<typeof schemas.AddSubnetParams>
export type AnyVerifyingKeyInput = z.input<typeof schemas.AnyVerifyingKey>
export type ApplyParamsInput = z.input<typeof schemas.ApplyParams>

/**
 * JSON Patch 'copy' operation representation
 */
export type CopyOperation = z.output<typeof schemas.CopyOperation>
export type DbCursorInput = z.input<typeof schemas.DbCursor>

/**
 * Per-subnet DNS proxy configuration. WireGuard clients on a subnet are pointed
 * at the subnet's in-tunnel server address (`.1`) for DNS; the forward-only proxy
 * listening there resolves every query against the upstream(s) selected here.
 */
export type DnsConfig = z.output<typeof schemas.DnsConfig>

/**
 * Which upstream a subnet's DNS proxy forwards to. `Device`/`Custom` draw
 * their data from companion fields on [`SetSubnetDnsParams`].
 */
export type DnsModeInput = z.input<typeof schemas.DnsMode>

/**
 * A DNS record served by the tunnel (injected via RFC 2136 or added manually).
 * `value` is the rdata as text: an IP for A/AAAA, a name for CNAME, etc.
 */
export type DnsRecordEntry = z.output<typeof schemas.DnsRecordEntry>
export type Dump = z.output<typeof schemas.Dump>

/**
 * Transport-qualified keys use `tcp@socket` or `udp@socket`; socket-only keys retain both.
 */
export type ForwardAddressInput = z.input<typeof schemas.ForwardAddress>
export type GenerateCertParamsInput = z.input<typeof schemas.GenerateCertParams>
export type Guid = z.output<typeof schemas.Guid>

/**
 * Proof that a set of auth keys was unenrolled — removed from the persisted
 * and ephemeral signer stores with any continuations they opened killed.
 * Obtained via [`SignatureAuthorizationContext::unenroll`], or [`Self::unenroll`]
 * from inside a db transaction.
 */
export type HasUnenrolledKeys = z.output<typeof schemas.HasUnenrolledKeys>
export type HttpRedirectStatus = z.output<typeof schemas.HttpRedirectStatus>
export type IoFormatInput = z.input<typeof schemas.IoFormat>
export type ListDevicesParamsInput = z.input<typeof schemas.ListDevicesParams>
export type ListDnsRecordsParamsInput = z.input<
  typeof schemas.ListDnsRecordsParams
>
export type ListKeysParamsInput = z.input<typeof schemas.ListKeysParams>
export type LogoutParamsInput = z.input<typeof schemas.LogoutParams>

/**
 * JSON Patch 'move' operation representation
 */
export type MoveOperation = z.output<typeof schemas.MoveOperation>
export type RemoveDeviceParamsInput = z.input<typeof schemas.RemoveDeviceParams>
export type RemoveDnsRecordParamsInput = z.input<
  typeof schemas.RemoveDnsRecordParams
>

/**
 * JSON Patch 'remove' operation representation
 */
export type RemoveOperation = z.output<typeof schemas.RemoveOperation>

/**
 * JSON Patch 'replace' operation representation
 */
export type ReplaceOperation = z.output<typeof schemas.ReplaceOperation>

/**
 * One subtree kept, with patterns and depth relative to the dumped or subscribed subtree.
 */
export type SelectorParamsInput = z.input<typeof schemas.SelectorParams>
export type Session = z.output<typeof schemas.Session>
export type SetAutoPortForwardParamsInput = z.input<
  typeof schemas.SetAutoPortForwardParams
>
export type SetDeviceWanParamsInput = z.input<typeof schemas.SetDeviceWanParams>
export type SetDnsInjectionParamsInput = z.input<
  typeof schemas.SetDnsInjectionParams
>
export type SetHttpRedirectEnabledParamsInput = z.input<
  typeof schemas.SetHttpRedirectEnabledParams
>
export type SetListenParamsInput = z.input<typeof schemas.SetListenParams>
export type SetPasswordParamsInput = z.input<typeof schemas.SetPasswordParams>
export type SetSubnetIpv6ParamsInput = z.input<
  typeof schemas.SetSubnetIpv6Params
>
export type SetSubnetWanParamsInput = z.input<typeof schemas.SetSubnetWanParams>
export type ShowConfigParamsInput = z.input<typeof schemas.ShowConfigParams>
export type SubnetParamsInput = z.input<typeof schemas.SubnetParams>

/**
 * JSON Patch 'test' operation representation
 */
export type TestOperation = z.output<typeof schemas.TestOperation>
export type TransportProtocol = z.output<typeof schemas.TransportProtocol>
export type TransportProtocolInput = z.input<typeof schemas.TransportProtocol>
export type TunnelCertDataInput = z.input<typeof schemas.TunnelCertData>
export type TunnelUpdateResult = z.output<typeof schemas.TunnelUpdateResult>

/**
 * A WireGuard client's role. A `Server` is a StartOS box that may configure the
 * gateway (DNS injection / auto port-forward); a `Client` is a plain peer with
 * no autoconfig. Stored and sticky — toggling the capability flags never changes
 * it; the migration backfills it from those flags.
 */
export type WgClientKind = z.output<typeof schemas.WgClientKind>

/**
 * A WireGuard client's role. A `Server` is a StartOS box that may configure the
 * gateway (DNS injection / auto port-forward); a `Client` is a plain peer with
 * no autoconfig. Stored and sticky — toggling the capability flags never changes
 * it; the migration backfills it from those flags.
 */
export type WgClientKindInput = z.input<typeof schemas.WgClientKind>
export type AddDeviceParamsInput = z.input<typeof schemas.AddDeviceParams>
export type AddKeyParamsInput = z.input<typeof schemas.AddKeyParams>
export type AllowedPort = z.output<typeof schemas.AllowedPort>
export type AllowedPortInput = z.input<typeof schemas.AllowedPort>
export type ApplyWithPathParamsInput = z.input<
  typeof schemas.ApplyWithPathParams
>

/**
 * Enrolled sign-ins indexed by canonical DER64 SPKI.
 */
export type AuthKeys = z.output<typeof schemas.AuthKeys>
export type DnsRecords = z.output<typeof schemas.DnsRecords>
export type LoginParamsInput = z.input<typeof schemas.LoginParams>

/**
 * JSON Patch single patch operation
 */
export type PatchOperation = z.output<typeof schemas.PatchOperation>

/**
 * Narrows a dumped or subscribed subtree; omitted fields narrow nothing.
 */
export type ProjectionParamsInput = z.input<typeof schemas.ProjectionParams>
export type RemoveKeyParamsInput = z.input<typeof schemas.RemoveKeyParams>
export type RemovePortForwardParamsInput = z.input<
  typeof schemas.RemovePortForwardParams
>
export type SetDeviceKindParamsInput = z.input<
  typeof schemas.SetDeviceKindParams
>
export type SetPortForwardEnabledParamsInput = z.input<
  typeof schemas.SetPortForwardEnabledParams
>
export type SetSubnetDnsParamsInput = z.input<typeof schemas.SetSubnetDnsParams>
export type SubscribeRes = z.output<typeof schemas.SubscribeRes>
export type TransportWireInput = z.input<typeof schemas.TransportWire>
export type UpdatePortForwardLabelParamsInput = z.input<
  typeof schemas.UpdatePortForwardLabelParams
>
export type DumpParamsInput = z.input<typeof schemas.DumpParams>

/**
 * Enrolled keys, including ephemeral ones, and the caller's own.
 */
export type KeyList = z.output<typeof schemas.KeyList>

/**
 * Representation of JSON Patch (list of patch operations)
 */
export type Patch = z.output<typeof schemas.Patch>
export type SetAllowedPortsParamsInput = z.input<
  typeof schemas.SetAllowedPortsParams
>
export type SubscribeParamsInput = z.input<typeof schemas.SubscribeParams>

/**
 * Non-empty selected transports, serialized as a sorted, deduplicated array.
 * A protocol string is accepted as a singleton. Omission selects TCP and UDP.
 */
export type TransportInput = z.input<typeof schemas.Transport>
export type WgConfig = z.output<typeof schemas.WgConfig>

/**
 * Database-generated patches contain only add, remove and replace operations.
 */
export type DiffPatch = z.output<typeof schemas.DiffPatch>
export type RemovePinholeParamsInput = z.input<
  typeof schemas.RemovePinholeParams
>
export type SetPinholeEnabledParamsInput = z.input<
  typeof schemas.SetPinholeEnabledParams
>
export type UpdatePinholeLabelParamsInput = z.input<
  typeof schemas.UpdatePinholeLabelParams
>
export type WgSubnetClients = z.output<typeof schemas.WgSubnetClients>
export type Revision = z.output<typeof schemas.Revision>
export type WgSubnetConfig = z.output<typeof schemas.WgSubnetConfig>

/**
 * A dump when `revisions` is null; otherwise the revisions since the cursor, current as of `id`.
 */
export type SubscribeStart = z.output<typeof schemas.SubscribeStart>

/**
 * Opted-in rpcstream requests receive the stream start directly; other callers receive a GUID.
 */
export type SubscribeStartResult = z.output<typeof schemas.SubscribeStartResult>
export type Api = RpcSchemaTree<typeof schemas.Api>
