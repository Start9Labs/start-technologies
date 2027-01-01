import { Version as ExverVersion } from '@start9labs/start-core/exver'
import * as T from '@start9labs/start-core/types'
import { ImageConfig, ImageId, VolumeId } from '@start9labs/start-core/types'
import {
  SDKManifest,
  SDKImageInputSpec,
} from '@start9labs/start-core/types/ManifestTypes'
import { OSVersion } from '../StartSdk'
import { Dependencies } from '../dependencies'
import { VersionGraph } from '../version/VersionGraph'
import sdkPackage from '@start9labs/start-sdk/package.json'

/** Rejects unknown fields that generic excess-property checks would otherwise accept. */
type NoExtraKeys<Manifest> = {
  [K in keyof Manifest]: K extends keyof SDKManifest
    ? Manifest[K]
    : 'Unknown manifest field — not declared in SDKManifest'
}

/**
 * @description Use this function to define critical information about your package
 *
 * @param manifest Static properties of the package
 */
export function setupManifest<
  Id extends string,
  VolumesTypes extends VolumeId,
  const Manifest extends {
    id: Id
    volumes: VolumesTypes[]
  } & SDKManifest,
>(manifest: Manifest & SDKManifest & NoExtraKeys<Manifest>): Manifest {
  return manifest
}

const sharedVolumeOsVersion = '0.4.3'
const providerOsVersion = '0.4.4'

function manifestOsVersion(manifest: SDKManifest): string {
  const required = manifest.sharedVolumes ? sharedVolumeOsVersion : OSVersion
  const requested = manifest.osVersion ?? required
  if (
    manifest.sharedVolumes &&
    ExverVersion.parse(requested).compare(ExverVersion.parse(required)) ===
      'less'
  ) {
    throw new Error(`Shared volumes require StartOS ${required} or later`)
  }
  return requested
}

/**
 * Build the final publishable manifest by combining the SDK manifest definition
 * with version graph metadata, OS version, SDK version, and computed fields
 * (migration ranges, hardware requirements, etc.).
 *
 * @param options.versionGraph - The service's VersionGraph, used to extract the current version, release notes, and migration ranges
 * @param options.manifest - The SDK manifest definition (from `setupManifest`)
 * @param options.dependencies - The service's `Dependencies` builder
 * @param options.i18n - The package's own `setupI18n` result; its default language becomes `defaultLocale`
 * @returns A fully resolved Manifest ready for packaging
 */
export function buildManifest<
  Id extends string,
  Version extends string,
  DependencyIds extends string,
  VolumesTypes extends VolumeId,
  ImagesTypes extends ImageId,
  Manifest extends {
    id: Id
    images: Record<ImagesTypes, SDKImageInputSpec>
    volumes: VolumesTypes[]
  },
>({
  versionGraph: versions,
  manifest,
  dependencies,
  i18n,
}: {
  versionGraph: VersionGraph<Version>
  manifest: SDKManifest & Manifest
  dependencies: Dependencies<DependencyIds>
  i18n: { readonly defaultLang: string }
}): Manifest & T.Manifest {
  const claimedPackages = Object.keys(
    versions.current.options.satisfiesPackages,
  )
  if (claimedPackages.includes(manifest.id)) {
    throw new Error(
      `Use .satisfies(version) for ${manifest.id}'s same-package aliases`,
    )
  }
  const images = Object.entries(manifest.images).reduce(
    (images, [k, v]) => {
      v.arch = v.arch ?? ['aarch64', 'x86_64', 'riscv64']
      v.emulateMissing = v.emulateMissing ?? true
      v.nvidiaContainer = !!v.nvidiaContainer
      images[k] = v as ImageConfig
      return images
    },
    {} as { [k: string]: ImageConfig },
  )
  let osVersion = manifestOsVersion(manifest)
  if (
    claimedPackages.length &&
    ExverVersion.parse(osVersion).compare(
      ExverVersion.parse(providerOsVersion),
    ) === 'less'
  ) {
    osVersion = providerOsVersion
  }
  return {
    ...manifest,
    defaultLocale: i18n.defaultLang,
    dependencies: dependencies.manifestDependencies(),
    gitHash: null,
    osVersion,
    sdkVersion: sdkPackage.version,
    version: versions.current.options.version,
    releaseNotes: versions.current.options.releaseNotes,
    satisfies: versions.current.options.satisfies || [],
    satisfiesPackages: versions.current.options.satisfiesPackages,
    canMigrateTo: versions.canMigrateTo().toString(),
    canMigrateFrom: versions.canMigrateFrom().toString(),
    images,
    hardwareRequirements: {
      device: (manifest.hardwareRequirements?.device ?? []).map(d => ({
        product: null,
        vendor: null,
        capabilities: null,
        driver: null,
        ...d,
      })),
      ram: manifest.hardwareRequirements?.ram || null,
      arch: Object.values(images).reduce(
        (arch, inputSpec) => {
          if (inputSpec.emulateMissing) {
            return arch
          }
          if (arch === null) {
            return inputSpec.arch
          }
          return arch.filter(a => inputSpec.arch.includes(a))
        },
        null as string[] | null,
      ),
    },
    hardwareAcceleration: manifest.hardwareAcceleration ?? false,
    userspaceFilesystems: manifest.userspaceFilesystems ?? false,
    virtualNetworking: manifest.virtualNetworking ?? false,
    hardwareVirtualization: manifest.hardwareVirtualization ?? false,
    sharedVolumes: manifest.sharedVolumes ?? false,
    plugins: manifest.plugins ?? [],
  }
}
