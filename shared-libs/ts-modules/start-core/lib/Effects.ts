import type { RPC } from './index'

import {
  ActionId,
  ActionInput,
  ActionMetadataInput as ActionMetadata,
  SetMainStatusInput as SetMainStatus,
  DependencyRequirement,
  CheckDependenciesResult,
  CreateNotificationParamsInput as CreateNotificationParams,
  SetHealthInput as SetHealth,
  BindParamsInput as BindParams,
  BindRangeParamsInput as BindRangeParams,
  RetireHostParamsInput as RetireHostParams,
  RetireBindingParamsInput as RetireBindingParams,
  HostId,
  NetInfo,
  Host,
  ExportServiceInterfaceParamsInput as ExportServiceInterfaceParams,
  ExportRangeServiceInterfaceParamsInput as ExportRangeServiceInterfaceParams,
  ServiceInterface,
  CreateTaskParamsInput as CreateTaskParams,
  MountParamsInput as MountParams,
  CreateSubcontainerFsParamsInput as CreateSubcontainerFsParams,
  StatusInfo,
  Manifest,
  HostnameInfo,
  Progress,
  UploadedFile,
} from './osBindings'
import {
  PackageId,
  Dependencies,
  ServiceInterfaceId,
  SmtpValue,
  ActionResult,
  PluginHostnameInfo,
} from './types'

/** Used to reach out from the pure js runtime */

export type Effects = {
  readonly eventId: string | null
  child: (name: string) => Effects
  constRetry?: () => void
  isInContext: boolean
  onLeaveContext: (fn: () => void | null | undefined) => void
  clearCallbacks: (
    options: { only: number[] } | { except: number[] },
  ) => Promise<null>

  action: {
    /** Define an action that can be invoked by a user or service */
    export(options: { id: ActionId; metadata: ActionMetadata }): Promise<null>
    /** Remove all exported actions */
    clear(options: { except: ActionId[] }): Promise<null>
    getInput(options: {
      packageId?: PackageId
      actionId: ActionId
      /** Seeds the form, including the values its dynamic fields are computed from. */
      prefill?: Record<string, unknown> | null
    }): Promise<ActionInput | null>
    run<Input extends Record<string, unknown>>(options: {
      packageId?: PackageId
      actionId: ActionId
      input?: Input
    }): Promise<ActionResult | null>
    createTask(options: CreateTaskParams): Promise<null>
    clearTasks(
      options: { only: string[] } | { except: string[] },
    ): Promise<null>
  }

  /** Prepares a one-shot upload into a service volume for a File input. */
  prepareUpload(
    options: RPC.RpcParamType<RPC.Effects, 'prepare-upload'>,
  ): Promise<string>
  /** Prepares a volume file to return as a File action result. */
  prepareDownload(
    options: RPC.RpcParamType<RPC.Effects, 'prepare-download'>,
  ): Promise<string>
  /** @internal Reads host-owned limits while building a prepared File input. */
  getUploadLimits(options: {
    id: string
  }): Promise<RPC.RpcReturnType<RPC.Effects, 'get-upload-limits'>>
  /** @internal Resolves a completed File input in its originating action event. */
  resolveUpload(options: { id: string }): Promise<UploadedFile>

  // control
  /** restart this service's main function */
  restart(): Promise<null>
  /** stop this service's main function */
  shutdown(): Promise<null>
  /** ask the host os what the service's current status is */
  getStatus(options: {
    packageId?: PackageId
    callback?: () => void
  }): Promise<StatusInfo | null>
  /** DEPRECATED: indicate to the host os what runstate the service is in */
  setMainStatus(options: SetMainStatus): Promise<null>

  // dependency
  /** Set the dependencies of what the service needs, usually run during the inputSpec action as a best practice */
  setDependencies(options: { dependencies: Dependencies }): Promise<null>
  /** Get the list of the dependencies, both the dynamic set by the effect of setDependencies and the end result any required in the manifest  */
  getDependencies(): Promise<DependencyRequirement[]>
  /** Test whether current dependency requirements are satisfied */
  checkDependencies(options: {
    packageIds?: PackageId[]
  }): Promise<CheckDependenciesResult[]>
  /** mount a volume of a dependency */
  mount(options: MountParams): Promise<RPC.RpcReturnType<RPC.Effects, 'mount'>>
  /** Returns a list of the ids of all installed packages */
  getInstalledPackages(): Promise<string[]>
  /** Returns the manifest of a service, or null if it is not installed */
  getServiceManifest(options: {
    packageId: PackageId
    callback?: () => void
  }): Promise<Manifest | null>

  /** User-granted shared volumes. Changes invalidate the subscription without a payload. */
  getSharedVolumes(options: {
    callback?: () => void
  }): Promise<RPC.RpcReturnType<RPC.Effects, 'get-shared-volumes'>>
  /** Mounts and tracks user-granted storage; authorization and invalid paths reject. */
  mountSharedVolume(
    options: RPC.RpcParamType<RPC.Effects, 'mount-shared-volume'>,
  ): Promise<RPC.RpcReturnType<RPC.Effects, 'mount-shared-volume'>>

  // backup
  /**
   * Low-level backup-progress report. **Prefer `FullProgressTracker`** — the
   * backup harness hands each hook a tracker whose phase updates auto-report
   * via this effect. Service code should not call this directly.
   *
   * The host stores `progress` as the service's phase in the server-wide
   * backup tracker (same `FullProgress` wire format used by installs/updates).
   * `progress` is a leaf `Progress` or a nested `FullProgress`. No-op outside
   * the backup transition.
   */
  setBackupProgress(o: { progress: Progress }): Promise<null>

  // init
  /**
   * Low-level init-progress report. **Prefer `FullProgressTracker`** — the init
   * harness hands each init handler (and migration) a tracker whose phase
   * updates auto-report via this effect. Service code should not call this
   * directly.
   *
   * The host stores `progress` as this service's install/update finalization
   * phase, so the UI surfaces it in the "Installing" / "Updating" phase of the
   * install progress. `progress` is a leaf `Progress` or a nested
   * `FullProgress`. No-op outside the init transition.
   */
  setInitProgress(o: { progress: Progress }): Promise<null>

  // health
  /** sets the result of a health check */
  setHealth(o: SetHealth): Promise<null>

  // notification
  notification: {
    /**
     * Create a notification attributed to this service.
     *
     * Omit `data` for a plain notification (panel row shows `title` and
     * `message` only). Pass `data` as markdown text to attach a long-form
     * body that the UI renders in a "View Details" modal (release notes,
     * post-update changelogs, structured error reports).
     */
    create(options: CreateNotificationParams): Promise<null>
  }

  // subcontainer
  subcontainer: {
    /** A low level api used by SubContainer */
    createFs(options: CreateSubcontainerFsParams): Promise<[string, string]>
    /** A low level api used by SubContainer */
    destroyFs(options: { guid: string }): Promise<null>
  }

  // net
  // bind
  /** Creates a host connected to the specified port with the provided options */
  bind(options: BindParams): Promise<null>
  /**
   * Binds a contiguous range of UDP+TCP ports to the specified host. Used
   * for real-time / WebRTC servers (coturn, RTP, SIP) and other pooled-port
   * protocols (bitcoin ZMQ, FTP data) that need a public port range.
   * `externalStartPort` may differ from `internalStartPort` — the forward
   * maps the external range onto the internal range by offset. The whole
   * range is allocated atomically; any partial collision with already-bound
   * external ports is a hard error. Capped at 500 ports per call.
   */
  bindRange(options: BindRangeParams): Promise<null>
  /**
   * The external ports assigned to a binding, or `null` if the host or the
   * binding does not exist. Raw allocator metadata — to reach a dependency,
   * use `sdk.host.getBridgeAddress`, which is correct regardless of how the
   * dependency terminates TLS.
   */
  getServicePortForward(options: {
    packageId?: PackageId
    hostId: HostId
    internalPort: number
  }): Promise<NetInfo | null>
  /**
   * Disables every network binding except those listed, keeping each row, its
   * external port claim and the operator's per-address choices. Called at the
   * end of a `setupInterfaces` pass. To delete one for good, see `retireHost` /
   * `retireBinding`.
   */
  clearBindings(options: {
    except: { id: HostId; internalPort: number }[]
  }): Promise<null>
  /**
   * Permanently removes a host and everything under it: every binding and port
   * range, their exported service interfaces, the operator's public and private
   * domains for the host, and their per-address enable/disable choices. The
   * external ports return to the server's pool.
   *
   * Where `clearBindings` disables — keeping the row, its port claim and the
   * operator's choices so the address survives a pass that did not declare it —
   * this deletes. Binding the same id afterwards starts a fresh host that may
   * be assigned a different external port.
   *
   * Resolves `false` if there was no such host, so a migration re-run is safe.
   */
  retireHost(options: RetireHostParams): Promise<boolean>
  /**
   * Permanently removes whichever of the single-port binding and the port range
   * is bound at `internalPort` — and both, if both are — along with their
   * exported service interfaces. The external ports return to the server's
   * pool. The host survives, keeping its domains.
   *
   * Resolves `false` if nothing was bound at `internalPort`.
   */
  retireBinding(options: RetireBindingParams): Promise<boolean>
  /**
   * Returns the host, with disabled insecure candidates hidden from service readers.
   * Administrator binding-list APIs retain the complete candidate list.
   */
  getHostInfo(options: {
    packageId?: PackageId
    hostId: HostId
    callback?: () => void
  }): Promise<Host | null>
  /** Returns the IP address of the container */
  getContainerIp(options: {
    packageId?: PackageId
    callback?: () => void
  }): Promise<RPC.RpcReturnType<RPC.Effects, 'get-container-ip'>>
  /** Returns the IP address of StartOS */
  getOsIp(): Promise<string>
  /** Returns the effective outbound gateway for this service */
  getOutboundGateway(options: { callback?: () => void }): Promise<string>
  // interface
  /** Creates an interface bound to a specific host and port to show to the user */
  exportServiceInterface(options: ExportServiceInterfaceParams): Promise<null>
  /**
   * Exports the single restricted `api` interface for a port-range binding,
   * stored on the range it belongs to (`RangeOrigin.export`).
   */
  exportRangeServiceInterface(
    options: ExportRangeServiceInterfaceParams,
  ): Promise<null>
  /** Returns an exported service interface */
  getServiceInterface(options: {
    packageId?: PackageId
    serviceInterfaceId: ServiceInterfaceId
    callback?: () => void
  }): Promise<ServiceInterface | null>
  /** Returns all exported service interfaces for a package */
  listServiceInterfaces(options: {
    packageId?: PackageId
    callback?: () => void
  }): Promise<Record<ServiceInterfaceId, ServiceInterface>>
  /** Removes all service interfaces */
  clearServiceInterfaces(options: {
    except: ServiceInterfaceId[]
  }): Promise<null>

  plugin: {
    url: {
      register(options: { tableAction: ActionId }): Promise<null>
      exportUrl(options: {
        hostnameInfo: PluginHostnameInfo
        removeAction: ActionId | null
        overflowActions: ActionId[]
      }): Promise<null>
      clearUrls(options: { except: PluginHostnameInfo[] }): Promise<null>
    }
  }
  // ssl
  /** Returns a PEM encoded fullchain for the hostnames specified */
  getSslCertificate: (options: {
    hostnames: string[]
    algorithm?: 'ecdsa' | 'ed25519'
    callback?: () => void
  }) => Promise<RPC.RpcReturnType<RPC.Effects, 'get-ssl-certificate'>>
  /** Returns a PEM encoded private key corresponding to the certificate for the hostnames specified */
  getSslKey: (options: {
    hostnames: string[]
    algorithm?: 'ecdsa' | 'ed25519'
  }) => Promise<string>

  /** sets the version that this service's data has been migrated to */
  setDataVersion(options: { version: string | null }): Promise<null>
  /** returns the version that this service's data has been migrated to */
  getDataVersion(): Promise<string | null>

  // system
  /** The SMTP server the user assigned this service, or `null` for none. */
  getSmtp(options: { callback?: () => void }): Promise<SmtpValue | null>
  /**
   * Moves this service's own SMTP settings into the server's SMTP servers and assigns the
   * result. Accepted once after the update that first declares `smtp: true`. A closed import
   * window returns the current assignment without changing it.
   */
  importSmtp(
    options: RPC.RpcParamType<RPC.Effects, 'import-smtp'>,
  ): Promise<RPC.RpcReturnType<RPC.Effects, 'import-smtp'>>
  /** @deprecated Declare `smtp: true` in the manifest and use {@link Effects.getSmtp}. */
  getSystemSmtp(options: { callback?: () => void }): Promise<SmtpValue | null>
}
