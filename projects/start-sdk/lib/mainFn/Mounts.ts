import * as T from '@start9labs/start-core/types'
import { posix } from 'path'
import {
  MountOptions,
  MountOptionsBase,
  mountOptions,
  SharedVolumeMountOptions,
} from '../util/SubContainer'
import { Volume } from '../util/Volume'

type MountArray = { mountpoint: string; options: MountOptions }[]

type VolumeOpts<Manifest extends T.SDKManifest> = {
  /** The volume to mount, such as `sdk.volumes.main` */
  volume: Volume<Manifest['volumes'][number]>
} & MountOptionsBase

/** Assets are always mounted read-only. */
type AssetsOpts = Omit<MountOptionsBase, 'readonly'>

type DependencyOpts<Manifest extends T.SDKManifest> = {
  /** The ID of the dependency */
  dependencyId: Manifest['id']
  /** The ID of the volume to mount. Must be one of the volume IDs defined in the manifest of the dependency */
  volumeId: Manifest['volumes'][number]
} & MountOptionsBase

/**
 * Immutable builder for declaring filesystem mounts into a subcontainer.
 *
 * Supports mounting volumes, static assets, dependency volumes, and shared volumes.
 * Each `mount*` method returns a new `Mounts` instance (immutable builder pattern).
 *
 * @typeParam Manifest - The service manifest type
 */
export class Mounts<Manifest extends T.SDKManifest> {
  private constructor(
    readonly volumes: VolumeOpts<Manifest>[],
    readonly assets: AssetsOpts[],
    readonly dependencies: DependencyOpts<T.SDKManifest>[],
    readonly sharedVolumes: SharedVolumeMountOptions[],
  ) {}

  /**
   * Create an empty Mounts builder with no mounts configured.
   * @returns A new Mounts instance ready for chaining mount declarations
   */
  static of<Manifest extends T.SDKManifest>() {
    return new Mounts<Manifest>([], [], [], [])
  }

  /**
   * Add a volume mount from the service's own volumes.
   * @param options - Volume (such as `sdk.volumes.main`), subpath, mountpoint and readonly flag
   * @returns A new Mounts instance with this volume added
   */
  mountVolume(options: VolumeOpts<Manifest>) {
    return new Mounts<Manifest>(
      [...this.volumes, options],
      [...this.assets],
      [...this.dependencies],
      [...this.sharedVolumes],
    )
  }

  /**
   * Add a read-only mount of the service's packaged static assets.
   * @param options - Mountpoint and optional subpath within the assets directory
   * @returns A new Mounts instance with this asset mount added
   */
  mountAssets(options: AssetsOpts) {
    return new Mounts<Manifest>(
      [...this.volumes],
      [...this.assets, options],
      [...this.dependencies],
      [...this.sharedVolumes],
    )
  }

  /**
   * Add a mount from a dependency package's volume. The volume must exist when the
   * container starts; a missing dependency fails the start.
   *
   * @param options - Dependency ID, volume ID, mountpoint, readonly flag, and optional subpath
   * @returns A new Mounts instance with this dependency mount added
   */
  mountDependency<DependencyManifest extends T.SDKManifest>(
    options: DependencyOpts<DependencyManifest>,
  ) {
    return new Mounts<Manifest>(
      [...this.volumes],
      [...this.assets],
      [...this.dependencies, options],
      [...this.sharedVolumes],
    )
  }

  /**
   * Declare an essential shared volume. Unavailability rejects subcontainer construction.
   * Prefer `SubContainer.tryMountSharedVolume` for optional functionality.
   * The mount is always a directory, like a dependency mount.
   */
  mountSharedVolume(
    this: Manifest extends { sharedVolumes: true } ? Mounts<Manifest> : never,
    options: SharedVolumeMountOptions,
  ): Mounts<Manifest> {
    return new Mounts<Manifest>(
      [...this.volumes],
      [...this.assets],
      [...this.dependencies],
      [...this.sharedVolumes, options],
    )
  }

  /**
   * Compile all declared mounts into the low-level mount array consumed by the subcontainer runtime.
   * @throws If any two mounts share the same mountpoint
   * @returns An array of `{ mountpoint, options }` objects
   */
  build(): MountArray {
    const mountpoints = new Set<string>()
    for (const mountpoint of this.volumes
      .map(v => v.mountpoint)
      .concat(this.assets.map(a => a.mountpoint))
      .concat(this.dependencies.map(d => d.mountpoint))
      .concat(this.sharedVolumes.map(v => v.mountpoint))) {
      const key = posix.resolve('/', mountpoint)
      if (mountpoints.has(key)) {
        throw new Error(
          `cannot mount more than once to mountpoint ${mountpoint}`,
        )
      }
      mountpoints.add(key)
    }
    return ([] as MountArray)
      .concat(
        this.volumes.map(v => ({
          mountpoint: v.mountpoint,
          options: mountOptions({ kind: 'volume', id: v.volume.id }, v),
        })),
      )
      .concat(
        this.assets.map(a => ({
          mountpoint: a.mountpoint,
          options: mountOptions({ kind: 'assets' }, { ...a, readonly: true }),
        })),
      )
      .concat(
        this.sharedVolumes.map(v => ({
          mountpoint: v.mountpoint,
          options: mountOptions({ kind: 'sharedVolume', id: v.id }, v),
        })),
      )
      .concat(
        this.dependencies.map(d => ({
          mountpoint: d.mountpoint,
          options: mountOptions(
            {
              kind: 'dependency',
              packageId: d.dependencyId,
              volumeId: d.volumeId,
            },
            d,
          ),
        })),
      )
  }
}
