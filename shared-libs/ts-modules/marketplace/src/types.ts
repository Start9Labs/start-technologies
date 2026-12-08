import { RPC, T } from '@start9labs/start-core'

type PackageParams = RPC.RpcParamType<RPC.Registry, 'package.get'>
type PackageResult = RPC.RpcReturnType<RPC.Registry, 'package.get'>

type RegistryVersion = Omit<T.PackageVersionInfo, 'canMigrateFrom'> &
  Pick<T.PackageVersionInfoInput, 'canMigrateFrom' | 'sourceVersion'>

/** A release with the manifest's migration field name, including older registry replies. */
export function normalizePackageVersion({
  canMigrateFrom,
  sourceVersion,
  ...release
}: RegistryVersion): T.PackageVersionInfo {
  return {
    ...release,
    canMigrateFrom:
      canMigrateFrom === undefined ? (sourceVersion ?? null) : canMigrateFrom,
  }
}

export type GetPackageReq = PackageParams & {
  id: string
  otherVersions: 'short'
}
/** StartOS's cached version list carries no release notes; fetched details do. */
export type OtherVersion = Partial<T.PackageInfoShort>

export type GetPackageRes = Omit<T.GetPackageResponse, 'otherVersions'> & {
  otherVersions: { [version: string]: OtherVersion }
}

export type GetPackagesReq = PackageParams & {
  id: null
  sourceVersion: null
  otherVersions: 'short'
}

export type GetPackagesRes = {
  [id: T.PackageId]: GetPackageRes
}

function isSinglePackage(
  result: PackageResult,
): result is T.GetPackageResponse | T.GetPackageResponseFull {
  return Array.isArray(result.categories)
}

function shortPackage(
  result: T.GetPackageResponse | T.GetPackageResponseFull,
): GetPackageRes {
  if (!result.otherVersions) throw new Error('Invalid package response')
  const best = Object.fromEntries(
    Object.entries(result.best).map(([version, info]) => [
      version,
      normalizePackageVersion(info),
    ]),
  )
  return { ...result, best, otherVersions: result.otherVersions }
}

export function packageResponse(result: PackageResult): GetPackageRes {
  if (!isSinglePackage(result)) throw new Error('Expected a single package')
  return shortPackage(result)
}

export function packagesResponse(result: PackageResult): GetPackagesRes {
  if (isSinglePackage(result)) throw new Error('Expected a package map')
  return Object.fromEntries(
    Object.entries(result).map(([id, info]) => [id, shortPackage(info)]),
  )
}

type RegistryObservation = Partial<Pick<T.RegistryCache, 'status' | 'error'>>

export type StoreIdentity = RegistryObservation & {
  url: string
  name: string
}

export type Marketplace = Record<string, StoreDataWithUrl | null>

export type StoreData<P extends MarketplaceListing = MarketplaceListing> =
  RegistryObservation & {
    /** Whether a filtered catalog is awaiting results. */
    loading?: boolean
    info: T.RegistryInfo
    packages: P[]
    /** Installable updates of installed packages; absent outside StartOS. */
    updates?: P[]
  }

/** A release as a registry listing shows it. */
export type MarketplaceListing = Pick<
  T.PackageVersionInfo,
  | 'title'
  | 'icon'
  | 'releaseNotes'
  | 'preDownloadAlert'
  | 'defaultLocale'
  | 'osVersion'
  | 'canMigrateFrom'
  | 'satisfies'
  | 'satisfiesPackages'
  | 'gitHash'
  | 's9pks'
> &
  Pick<GetPackageRes, 'categories' | 'firstPublishedAt'> & {
    id: T.PackageId
    version: string
    flavor: string | null
    description: Pick<T.Description, 'short'> & Partial<T.Description>
  }

export type MarketplacePkgBase = T.PackageVersionInfo & {
  id: T.PackageId
  version: string
  flavor: string | null
  /** Signing keys declared by a local archive, not authenticated signatures. */
  signers?: string[]
  signatures?: T.SideloadParams['signatures']
}

export type MarketplacePkg = MarketplacePkgBase &
  GetPackageRes &
  T.PackageVersionInfo

export type StoreDataWithUrl<
  P extends MarketplaceListing = MarketplaceListing,
> = StoreData<P> & { url: string }
