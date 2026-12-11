import * as fs from 'fs/promises'
import { readFileSync, readSync } from 'node:fs'
import * as T from '@start9labs/start-core/types'
import * as cp from 'child_process'
import { promisify } from 'util'
import { Buffer } from 'node:buffer'
import { posix } from 'node:path'
import { Readable } from 'node:stream'
import { StringDecoder } from 'node:string_decoder'
import { once } from '@start9labs/start-core/util/once'
import { Drop } from '@start9labs/start-core/util/Drop'
import { logErrorOnce } from '@start9labs/start-core/util/logErrorOnce'
import { Mounts } from '../mainFn/Mounts'
import { FileMounts } from './fileMounts'
import { jsonEnv } from './jsonEnv'
import { onLeaveUntil } from './onLeaveUntil'
import { PathQueue } from './PathQueue'
import { VolumePath, volumePathParams } from './Volume'

export const execFile = promisify(cp.execFile)
const False = () => false

/**
 * The image a subcontainer launches from, and the volume layers over it.
 *
 * The package owns invalidation when image inputs change. Keep layer
 * directories stable until every subcontainer using them is destroyed.
 * Creation fails when overlapping layer directories include a writable layer,
 * including overlaps within the same request.
 */
export type SubContainerImage<Manifest extends T.SDKManifest> = {
  /** Must be declared in the manifest. */
  imageId: keyof Manifest['images'] & T.ImageId
  /** Rbinds the host's `/run` if true. */
  sharedRun?: boolean
  /** Read-only layers over the image, topmost first. Each subpath must exist on its volume mount without symlinks. */
  layers?: VolumePath<Manifest>[]
  /**
   * Writable top layer kept after the subcontainer is destroyed, created if
   * absent. Later subcontainers can stack it through `layers`. Unset discards
   * writes with the subcontainer. Use a strict subdirectory without symlinks
   * outside the reserved `.startos-overlay-work` directory.
   */
  persist?: VolumePath<Manifest> | null
}

/** @internal The filesystem request for the declared image and layers. */
export function subcontainerFsParams<Manifest extends T.SDKManifest>(
  { imageId, layers, persist }: SubContainerImage<Manifest>,
  name: string,
) {
  return {
    imageId,
    name,
    layers: (layers ?? []).map(volumePathParams),
    persist: persist ? volumePathParams(persist) : null,
  }
}

export type ExecOptions = {
  input?: string | Buffer
  /** How long to wait before SIGKILL, in ms (default 30000). `null` waits as long as the command takes — use it whenever the runtime is set by the size of the data or the speed of a disk. */
  timeout?: number | null
  /** Aborting SIGKILLs the process */
  abort?: AbortController | AbortSignal
}

const TIMES_TO_WAIT_FOR_PROC = 100

/** Returns whether the prepared target is a file. */
async function prepBind(
  from: string | null,
  to: string,
  type: 'file' | 'directory' | 'infer',
): Promise<boolean> {
  const fromMeta = from ? await fs.stat(from).catch(_ => null) : null
  const toMeta = await fs.stat(to).catch(_ => null)

  if (type === 'file' || (type === 'infer' && from && fromMeta?.isFile())) {
    if (toMeta && toMeta.isDirectory()) await fs.rmdir(to)
    if (from && !fromMeta) {
      await fs.mkdir(from.replace(/\/[^\/]*\/?$/, ''), { recursive: true })
      await fs.writeFile(from, '')
    }
    if (!toMeta) {
      await fs.mkdir(to.replace(/\/[^\/]*\/?$/, ''), { recursive: true })
      await fs.writeFile(to, '')
    }
    return true
  } else {
    if (toMeta && toMeta.isFile() && !toMeta.size) await fs.rm(to)
    if (from && !fromMeta) await fs.mkdir(from, { recursive: true })
    if (!toMeta) await fs.mkdir(to, { recursive: true })
    return false
  }
}

async function bind(
  from: string,
  to: string,
  type: 'file' | 'directory' | 'infer',
  idmap: IdMap[],
  readonly: boolean,
): Promise<boolean> {
  const isFile = await prepBind(from, to, type)
  await attachBind(from, to, isFile, idmap, readonly)
  return isFile
}

async function attachBind(
  from: string,
  to: string,
  isFile: boolean,
  idmap: IdMap[],
  readonly: boolean,
  beneath = false,
  signal?: AbortSignal,
): Promise<void> {
  // Nested idmaps require start-container's syscall-based bind.
  const args = ['bind-mount', '--source', from, '--target', to, '--recursive']
  if (isFile) args.push('--file')
  if (readonly) args.push('--readonly')
  if (beneath) args.push('--beneath')
  for (const i of idmap) {
    args.push('--idmap', `${i.fromId}:${i.toId}:${i.range}`)
  }
  await execFile('start-container', args, { signal, killSignal: 'SIGKILL' })
}

/**
 * Isolated container environment for running service processes.
 *
 * Two concrete shapes implement this interface:
 *
 * - {@link SubContainerEager} — created and materialized immediately by
 *   {@link SubContainer.eager}. The `rootfs` / `guid` / `subpath()` accessors
 *   return `string` / `T.Guid` synchronously.
 * - {@link SubContainerLazy} — created by {@link SubContainer.of} (the
 *   default). Backing filesystem is not materialized until the first method
 *   call (or explicit {@link SubContainerLazy.eager}). `rootfs` / `guid` /
 *   `subpath()` return `Promise<...>`.
 *
 * The interface widens those accessors to `T | Promise<T>` so a caller
 * holding the interface type must `await` (which yields the value for either
 * shape). Callers holding the concrete class get the narrower sync type.
 *
 * ### Lifecycle and sharing
 *
 * Multiple consumers may share a single SubContainer (typical pattern: an
 * `Oneshot` setup step and a `Daemon` running in the same container so the
 * setup's writes are visible to the daemon). Each consumer takes a use-hold
 * via {@link SubContainer.hold} and releases it when finished. The
 * SubContainer is torn down (`destroyFs`) when {@link SubContainer.destroy}
 * has been called *and* all outstanding holds have been released — whichever
 * is later. `Daemons` manages holds for the daemons it owns.
 */
export interface SubContainer<
  Manifest extends T.SDKManifest,
  Effects extends T.Effects = T.Effects,
> extends Drop {
  /** The image this subcontainer is launched from. */
  readonly imageId: keyof Manifest['images'] & T.ImageId

  /**
   * Stable, sync handle identifying this SubContainer. Generated at
   * construction by {@link SubContainer.of} / {@link SubContainer.eager}
   * and preserved across materialization, so a lazy handle and the eager
   * it materializes into compare equal. Use this for sharing comparisons
   * that must work pre-materialization.
   */
  readonly identity: symbol

  /**
   * Absolute path to the subcontainer's rootfs. Sync `string` on
   * {@link SubContainerEager}; `Promise<string>` on
   * {@link SubContainerLazy}. Awaiting the property works for either.
   */
  readonly rootfs: string | Promise<string>

  /**
   * OS-level guid of the subcontainer. Sync `T.Guid` on
   * {@link SubContainerEager}; `Promise<T.Guid>` on
   * {@link SubContainerLazy}.
   */
  readonly guid: T.Guid | Promise<T.Guid>

  /**
   * Get the absolute path to a file or directory within this subcontainer's rootfs.
   * Sync `string` on {@link SubContainerEager}; `Promise<string>` on
   * {@link SubContainerLazy} (resolves after first materialization).
   * @param path Path relative to the rootfs
   */
  subpath(path: string): string | Promise<string>

  /**
   * Apply filesystem mounts (volumes, assets, dependencies) to this subcontainer.
   * Lazy handles materialize on this call.
   * @param mounts - The Mounts configuration to apply
   * @returns This subcontainer instance for chaining
   */
  mount(mounts: Mounts<Manifest>): Promise<this>

  /**
   * Try an optional shared-volume mount; start the affected workload only when mounted.
   * Requires manifest opt-in and a user grant. Authorization and invalid-path failures reject.
   */
  tryMountSharedVolume(
    options: SharedVolumeMountOptions,
  ): Promise<T.SharedVolumeMountResult>

  /**
   * Take a use-hold on this subcontainer. The returned function releases
   * the hold; the SubContainer is destroyed when {@link destroy} has been
   * called *and* the last hold is released, in either order.
   *
   * @returns A release function — call it to drop this hold
   */
  hold(): () => Promise<void>

  /**
   * Mark this subcontainer for destruction. Fires `destroyFs` immediately
   * if no holds are outstanding; otherwise the final hold-release fires
   * it. Idempotent.
   */
  destroy(): Promise<void>

  /**
   * Detach this subcontainer from the effects context that created it, so it
   * is *not* destroyed when that context leaves (`onLeaveContext`). Use when a
   * short-lived context — e.g. an action — launches work that must outlive it;
   * after detaching, the caller owns the subcontainer's lifecycle and must
   * call {@link destroy} explicitly. Idempotent; does not affect holds or a
   * pending {@link destroy}.
   */
  detach(): void

  /**
   * Run a command inside this subcontainer without throwing on non-zero exit.
   * Drains a bounded amount of queued output at command exit before resolving.
   * Later writes to captured streams fail with `EPIPE`; a detached daemon must
   * redirect its output. Timeout and cancellation can truncate captured output.
   *
   * @param command Command and arguments to execute
   * @param options Environment, user, cwd, stdin, `timeout` (default 30 s, `null` for no timeout), and `abort`
   */
  exec(
    command: string[],
    options?: CommandOptions & ExecOptions,
  ): Promise<{
    throw: () => { stdout: string | Buffer; stderr: string | Buffer }
    exitCode: number | null
    exitSignal: NodeJS.Signals | null
    timedOutAfter: number | null
    stdout: string | Buffer
    stderr: string | Buffer
  }>

  /**
   * @description run a command inside this subcontainer, throwing on non-zero exit status
   * @param command an array representing the command and args to execute
   * @param options env, cwd, user, stdin, `timeout` (default 30 s, `null` for no timeout), and `abort`
   * @returns
   * @throws {@link ExitError} on non-zero exit code or signal termination
   */
  execFail(
    command: string[],
    options?: CommandOptions & ExecOptions,
  ): Promise<{ stdout: string | Buffer; stderr: string | Buffer }>

  /**
   * Launch a command as the init (PID 1) process of the subcontainer.
   * Replaces the current leader process.
   * @param command - The command and arguments to execute
   * @param options - Optional environment, working directory, and user overrides
   */
  launch(
    command: string[],
    options?: CommandOptions,
  ): Promise<cp.ChildProcessWithoutNullStreams>

  /**
   * Spawn a command inside the subcontainer as a non-init process.
   * @param command - The command and arguments to execute
   * @param options - Optional environment, working directory, user, and stdio overrides
   */
  spawn(
    command: string[],
    options?: CommandOptions & StdioOptions,
  ): Promise<cp.ChildProcess>

  /**
   * @description Write a file to the subcontainer's filesystem
   * @param path Path relative to the subcontainer rootfs (e.g. "/etc/config.json")
   * @param data The data to write
   * @param options Optional write options (same as node:fs/promises writeFile)
   */
  writeFile(
    path: string,
    data:
      | string
      | NodeJS.ArrayBufferView
      | Iterable<string | NodeJS.ArrayBufferView>
      | AsyncIterable<string | NodeJS.ArrayBufferView>,
    options?: Parameters<typeof fs.writeFile>[2],
  ): Promise<void>
}

/**
 * Top-level factories for creating SubContainers. Prefer
 * {@link SubContainer.of} (lazy) unless you need synchronous access to
 * `rootfs` / `guid` / `subpath()` before running any methods — for that, use
 * {@link SubContainer.eager}.
 */
export const SubContainer = {
  /**
   * Create a {@link SubContainerLazy} that materializes its backing
   * filesystem on first use. Synchronous return — no `Promise` wrapper.
   *
   * Identity is generated at this call and threaded through to the eager
   * container produced by {@link SubContainerLazy.eager}.
   *
   * This is the default factory. Use it whenever the subcontainer might
   * not actually be needed (the canonical case: `Daemons.dynamic` may diff
   * a daemon away before it ever runs) and whenever you don't need sync
   * access to `rootfs` / `guid` / `subpath()`.
   *
   * @param effects The effects context the subcontainer will run under
   * @param image Image to launch from (must be declared in the manifest); see {@link SubContainerImage}
   * @param mounts Initial mounts applied at materialization (declared so they participate in `Daemons.dynamic`'s `configHash`)
   * @param name Debug/identification name (does not affect identity)
   */
  of<Manifest extends T.SDKManifest, Effects extends T.Effects = T.Effects>(
    effects: Effects,
    image: SubContainerImage<Manifest>,
    mounts: Mounts<Manifest> | null,
    name: string,
  ): SubContainerLazy<Manifest, Effects> {
    return new SubContainerLazy<Manifest, Effects>(effects, image, mounts, name)
  },

  /**
   * Create a {@link SubContainerEager}, materializing the backing
   * filesystem immediately. Returns `Promise<SubContainerEager>`.
   *
   * Use when you need synchronous access to `rootfs` / `guid` /
   * `subpath()` before running any methods (e.g. mounting paths from
   * outside the container, init-time precheck), or when you want
   * `effects.subcontainer.createFs` failures to surface here instead of at
   * first method call.
   *
   * **Do not pass an eager SubContainer to `Daemons.dynamic`'s `fn`**.
   * Eager handles created inside `fn` are wasted on re-runs that diff to
   * "leave alone" — use {@link SubContainer.of} (lazy) for daemons under
   * `Daemons.dynamic`.
   *
   * @param effects The effects context the subcontainer will run under
   * @param image Image to launch from; see {@link SubContainerImage}
   * @param mounts Mounts applied during construction
   * @param name Debug/identification name (does not affect identity)
   */
  eager<Manifest extends T.SDKManifest, Effects extends T.Effects = T.Effects>(
    effects: Effects,
    image: SubContainerImage<Manifest>,
    mounts: Mounts<Manifest> | null,
    name: string,
  ): Promise<SubContainerEager<Manifest, Effects>> {
    return SubContainerEager._of(
      effects,
      image,
      mounts,
      name,
      Symbol('subcontainer'),
    )
  },

  /**
   * Run a function with an ephemeral, eager subcontainer. The container
   * is created before `fn` runs and destroyed in a `finally` block after.
   * Use for one-off command execution that needs a fresh filesystem.
   *
   * @param effects The effects context the subcontainer will run under
   * @param image Image to launch from; see {@link SubContainerImage}
   * @param mounts Mounts applied during construction
   * @param name Debug/identification name (does not affect identity)
   * @param fn Function to invoke with the eager subcontainer
   * @returns Whatever `fn` returns
   */
  async withTemp<
    Manifest extends T.SDKManifest,
    T_,
    Effects extends T.Effects = T.Effects,
  >(
    effects: Effects,
    image: SubContainerImage<Manifest>,
    mounts: Mounts<Manifest> | null,
    name: string,
    fn: (sub: SubContainerEager<Manifest, Effects>) => Promise<T_>,
  ): Promise<T_> {
    const sub = await SubContainerEager._of(
      effects,
      image,
      mounts,
      name,
      Symbol('subcontainer'),
    )
    try {
      return await fn(sub)
    } finally {
      await sub.destroy()
    }
  },
}

/**
 * Want to limit what we can do in a container, so we want to launch a container with a specific image and the mounts.
 *
 * Eager subcontainer: its filesystem and leader process exist from
 * construction. `rootfs` / `guid` / `subpath()` are synchronous.
 *
 * Construct via {@link SubContainer.eager} or {@link SubContainer.withTemp}.
 */
export class SubContainerEager<
  Manifest extends T.SDKManifest,
  Effects extends T.Effects = T.Effects,
>
  extends Drop
  implements SubContainer<Manifest, Effects>
{
  private destroyed = false
  private destroyRequested = false
  private holdCount = 0
  private teardown: Promise<void> | null = null
  /**
   * Withdraws this container from its creating context's teardown. Until
   * withdrawn, leaving that context calls {@link destroy}, which waits for
   * outstanding holds.
   */
  private releaseContextCleanup = () => {}
  private readonly fileMounts = new FileMounts()
  private sharedMounts = false
  private sharedVolumeDependency = false
  private readonly sharedVolumeQueue = new PathQueue()

  private leader: cp.ChildProcess
  private leaderExited: boolean = false
  private waitProc: () => Promise<null>

  private constructor(
    readonly effects: Effects,
    readonly imageId: keyof Manifest['images'] & T.ImageId,
    readonly rootfs: string,
    readonly guid: T.Guid,
    readonly identity: symbol,
  ) {
    super()
    this.leaderExited = false
    this.leader = cp.spawn(
      'start-container',
      ['subcontainer', 'launch', rootfs],
      {
        killSignal: 'SIGKILL',
        stdio: 'inherit',
      },
    )
    this.leader.on('exit', () => {
      this.leaderExited = true
    })
    this.waitProc = once(
      () =>
        new Promise(async (resolve, reject) => {
          let count = 0
          while (
            !(await fs.stat(`${this.rootfs}/proc/1`).then(x => !!x, False))
          ) {
            if (count++ > TIMES_TO_WAIT_FOR_PROC) {
              console.debug('Failed to start subcontainer', {
                guid: this.guid,
                imageId: this.imageId,
                rootfs: this.rootfs,
              })
              return reject(
                new Error(`Failed to start subcontainer ${this.imageId}`),
              )
            }
            await wait(1)
          }
          resolve(null)
        }),
    )
  }

  /**
   * Internal factory preserving a lazy handle's identity.
   * The creation hook runs before mounting, while context ownership can still change.
   * External callers use {@link SubContainer.eager} or {@link SubContainer.of}.
   */
  static async _of<Manifest extends T.SDKManifest, Effects extends T.Effects>(
    effects: Effects,
    image: SubContainerImage<Manifest>,
    mounts: Mounts<Manifest> | null,
    name: string,
    identity: symbol,
    onCreate?: (sub: SubContainerEager<Manifest, Effects>) => void,
  ): Promise<SubContainerEager<Manifest, Effects>> {
    const { imageId, sharedRun } = image
    const [rootfs, guid] = await effects.subcontainer.createFs(
      subcontainerFsParams(image, name),
    )

    try {
      await fs.mkdir(`${rootfs}/proc`, { recursive: true })
    } catch (e) {
      await effects.subcontainer.destroyFs({ guid })
      throw e
    }

    const res = new SubContainerEager<Manifest, Effects>(
      effects,
      imageId,
      rootfs,
      guid,
      identity,
    )
    res.releaseContextCleanup = onLeaveUntil(effects, () => {
      res.destroy().catch(e => console.error(e))
    })

    try {
      onCreate?.(res)
      if (mounts) {
        await res.mount(mounts)
      }
      const shared = ['dev', 'sys']
      if (!!sharedRun) {
        shared.push('run')
      }

      await fs.mkdir(`${rootfs}/etc`, { recursive: true })
      await fs.rm(`${rootfs}/etc/resolv.conf`, { force: true })
      await fs.copyFile('/etc/resolv.conf', `${rootfs}/etc/resolv.conf`)

      for (const dirPart of shared) {
        const from = `/${dirPart}`
        const to = `${rootfs}/${dirPart}`
        await fs.mkdir(from, { recursive: true })
        await fs.mkdir(to, { recursive: true })
        await execFile('mount', ['--rbind', from, to])
      }

      return res
    } catch (e) {
      await res._destroyImmediate()
      throw e
    }
  }

  /**
   * Resolve a path within this subcontainer's rootfs (synchronous on eager).
   *
   * @param path Path relative to the rootfs (e.g. `"/etc/config.json"` or `"data/file"`)
   */
  subpath(path: string): string {
    return path.startsWith('/')
      ? `${this.rootfs}${path}`
      : `${this.rootfs}/${path}`
  }

  /**
   * Apply filesystem mounts (volumes, assets, dependencies) to
   * this subcontainer.
   *
   * @param mounts The Mounts configuration to apply
   * @returns This subcontainer instance for chaining
   */
  async mount(mounts: Mounts<Manifest>): Promise<this> {
    for (let mount of mounts.build()) {
      let { options, mountpoint } = mount
      const path = mountpoint.startsWith('/')
        ? `${this.rootfs}${mountpoint}`
        : `${this.rootfs}/${mountpoint}`
      if (options.type === 'volume') {
        const subpath = options.subpath
          ? options.subpath.startsWith('/')
            ? options.subpath
            : `/${options.subpath}`
          : '/'
        const from = `/media/startos/volumes/${options.volumeId}${subpath}`

        const isFile = await bind(
          from,
          path,
          options.filetype,
          options.idmap,
          options.readonly,
        )
        if (isFile) {
          await this.shareMounts()
          let staged = false
          await this.fileMounts.add(from, path, async signal => {
            if (!staged) {
              await attachBind(
                from,
                path,
                true,
                options.idmap,
                options.readonly,
                true,
                signal,
              )
              staged = true
            }
            await execFile('umount', ['--lazy', path], {
              signal,
              killSignal: 'SIGKILL',
            })
            staged = false
          })
        }
      } else if (options.type === 'assets') {
        const subpath = options.subpath
          ? options.subpath.startsWith('/')
            ? options.subpath
            : `/${options.subpath}`
          : '/'
        const from = `/media/startos/assets/${subpath}`

        await bind(from, path, options.filetype, options.idmap, true)
      } else if (options.type === 'shared') {
        const result = await this.tryMountSharedVolume({
          id: options.id,
          mountpoint,
          subpath: options.subpath,
          readonly: options.readonly,
          idmap: options.idmap,
        })
        if (result.kind === 'unavailable') {
          throw new Error(
            `Essential shared volume ${options.id} unavailable (${result.reason}) at ${mountpoint}`,
          )
        }
      } else if (options.type === 'pointer') {
        await prepBind(null, path, 'directory')
        // The host-side mount effect applies the SDK idmap in startd, which
        // holds CAP_SYS_ADMIN over the source superblock's userns — the idmap
        // can't be set from inside the LXC against a host-mounted filesystem.
        await this.effects.mount({
          location: path,
          target: options,
        })
      } else {
        throw new Error(`unknown type ${(options as any).type}`)
      }
    }
    return this
  }

  private async shareMounts(): Promise<void> {
    if (!this.sharedMounts) {
      await execFile('mount', ['--make-rshared', this.rootfs])
      this.sharedMounts = true
    }
  }

  /** @internal Includes unsuccessful optional shared-volume mount attempts. */
  get dependsOnSharedVolumes(): boolean {
    return this.sharedVolumeDependency
  }

  /**
   * Try an optional shared-volume mount. Only source unavailability returns an outcome;
   * authorization, invalid paths, and internal failures reject.
   */
  async tryMountSharedVolume(
    options: SharedVolumeMountOptions,
  ): Promise<T.SharedVolumeMountResult> {
    if (options.mountpoint.split('/').includes('..')) {
      throw new Error(
        'Shared-volume mountpoint must stay within the subcontainer',
      )
    }
    this.sharedVolumeDependency = true
    const release = this.hold()
    const target = posix.join(this.rootfs, options.mountpoint)
    try {
      return await this.sharedVolumeQueue.run(target, async () => {
        await prepBind(null, target, 'directory')
        await this.shareMounts()
        return this.effects.mountSharedVolume({
          ...options,
          idmap: normalizeIdmap(options.idmap),
          subcontainer: this.guid,
        })
      })
    } finally {
      await release()
    }
  }

  /**
   * Take a use-hold on this subcontainer. The container is destroyed
   * when {@link destroy} has been called *and* the last hold is released,
   * in either order.
   *
   * @returns A release function — call it to drop this hold
   * @throws If this subcontainer has already been destroyed
   */
  hold(): () => Promise<void> {
    if (this.destroyed) {
      throw new Error(
        `cannot hold subcontainer ${String(this.identity.description)}: already destroyed`,
      )
    }
    this.holdCount++
    let released = false
    return async () => {
      if (released) return
      released = true
      this.holdCount--
      if (this.holdCount === 0 && this.destroyRequested) {
        await this._destroyImmediate()
      }
    }
  }

  /**
   * Mark this subcontainer for destruction. Fires `destroyFs` immediately
   * if no holds are outstanding; otherwise the final hold-release fires
   * it. Idempotent.
   */
  async destroy(): Promise<void> {
    this.destroyRequested = true
    if (this.holdCount === 0) await this._destroyImmediate()
  }

  /**
   * Detach from the creating context's `onLeaveContext` cleanup, so a
   * context-leave no longer destroys this subcontainer. The caller becomes
   * responsible for calling {@link destroy}. Idempotent.
   */
  detach(): void {
    this.releaseContextCleanup()
  }

  private _destroyImmediate(): Promise<void> {
    return (this.teardown ??= (async () => {
      this.destroyed = true
      this.releaseContextCleanup()
      const guid = this.guid
      await this.fileMounts.close()
      await this.killLeader()
      await this.effects.subcontainer.destroyFs({ guid })
    })())
  }

  private async killLeader(): Promise<null> {
    if (this.leaderExited) return null
    return new Promise<null>((resolve, reject) => {
      try {
        let timeout = setTimeout(() => this.leader.kill('SIGKILL'), 30000)
        this.leader.on('exit', () => {
          clearTimeout(timeout)
          resolve(null)
        })
        if (!this.leader.kill('SIGTERM')) {
          reject(new Error('kill(2) failed'))
        }
      } catch (e) {
        reject(e)
      }
    })
  }

  onDrop(): void {
    if (!this.destroyed && this.holdCount === 0) {
      console.log(`Cleaning up dangling subcontainer ${this.guid}`)
      this._destroyImmediate().catch(e => console.error(e))
    }
  }

  /**
   * Run a command inside this subcontainer.
   * Does NOT throw on non-zero exit (see {@link execFail}).
   * @see {@link SubContainer.exec} for output and cancellation semantics.
   *
   * @param command Argv array representing the command and its arguments
   * @param options Optional environment, user, cwd, stdin input, `timeout` (default 30 s, `null` for no timeout), and `abort`
   */
  async exec(
    command: string[],
    options?: CommandOptions & ExecOptions,
  ): Promise<{
    throw: () => { stdout: string | Buffer; stderr: string | Buffer }
    exitCode: number | null
    exitSignal: NodeJS.Signals | null
    timedOutAfter: number | null
    stdout: string | Buffer
    stderr: string | Buffer
  }> {
    await this.waitProc()
    await this.fileMounts.sync()
    const imageMeta: T.ImageMetadata = await fs
      .readFile(`/media/startos/images/${this.imageId}.json`, {
        encoding: 'utf8',
      })
      .catch(() => '{}')
      .then(JSON.parse)
    const { timeout = 30000, abort, ...spawnOptions } = options ?? {}
    const abortSignal = abort instanceof AbortController ? abort.signal : abort
    const prepared = commandOptions(imageMeta, this.imageId, spawnOptions)
    const drainBudget = socketDrainBudget()
    const child = cp.spawn(
      'start-container',
      ['subcontainer', 'exec', ...prepared.args, this.rootfs, ...command],
      prepared.options,
    )
    return new Promise((resolve, reject) => {
      let killTimeout: NodeJS.Timeout | undefined
      let timedOut = false
      const kill = () => {
        child.kill('SIGKILL')
        child.stdout?.destroy()
        child.stderr?.destroy()
      }
      const cleanup = () => {
        clearTimeout(killTimeout)
        abortSignal?.removeEventListener('abort', kill)
      }
      const fail = (error: Error) => {
        cleanup()
        reject(error)
      }
      child.once('error', fail)
      const stdout = new CapturedOutput(child.stdout)
      const stderr = new CapturedOutput(child.stderr)
      child.once('exit', () => {
        CapturedOutput.drainAll([stdout, stderr], drainBudget)
      })
      child.once('close', (code, signal) => {
        cleanup()
        const result = {
          exitCode: code,
          exitSignal: signal,
          // the deadline can elapse after something else already killed it
          timedOutAfter: timedOut && signal === 'SIGKILL' ? timeout : null,
          stdout: stdout.text(),
          stderr: stderr.text(),
        }
        resolve({
          throw: () =>
            !code && !signal
              ? { stdout: result.stdout, stderr: result.stderr }
              : (() => {
                  throw new ExitError(command[0], result)
                })(),
          ...result,
        })
      })
      child.stdin?.on('error', error => {
        kill()
        fail(error)
      })
      if (timeout !== null && child.pid) {
        killTimeout = setTimeout(() => {
          timedOut = true
          kill()
        }, timeout)
      }
      abortSignal?.addEventListener('abort', kill, { once: true })
      if (abortSignal?.aborted) kill()
      // EOF-reading commands require closed stdin, including empty input.
      // Completion is observed before stdin closes, which can end the command.
      try {
        child.stdin?.end(spawnOptions.input)
      } catch (error) {
        kill()
        fail(error as Error)
      }
    })
  }

  /**
   * Run a command inside this subcontainer, throwing on non-zero exit.
   *
   * @param command Argv array representing the command and its arguments
   * @param options Optional environment, user, cwd, stdin input, `timeout` (default 30 s, `null` for no timeout), and `abort`
   * @throws {@link ExitError} on non-zero exit code or signal termination
   */
  async execFail(
    command: string[],
    options?: CommandOptions & ExecOptions,
  ): Promise<{ stdout: string | Buffer; stderr: string | Buffer }> {
    return this.exec(command, options).then(res => res.throw())
  }

  /**
   * Launch a command as the init (PID 1) process of the subcontainer.
   * Replaces the current leader process.
   *
   * @param command Argv array representing the command and its arguments
   * @param options Optional environment, working directory, and user overrides
   */
  async launch(
    command: string[],
    options?: CommandOptions,
  ): Promise<cp.ChildProcessWithoutNullStreams> {
    await this.waitProc()
    await this.fileMounts.sync()
    const imageMeta: T.ImageMetadata = await fs
      .readFile(`/media/startos/images/${this.imageId}.json`, {
        encoding: 'utf8',
      })
      .catch(() => '{}')
      .then(JSON.parse)
    const prepared = commandOptions(imageMeta, this.imageId, options ?? {})
    await this.killLeader()
    this.leaderExited = false
    this.leader = cp.spawn(
      'start-container',
      ['subcontainer', 'launch', ...prepared.args, this.rootfs, ...command],
      { ...prepared.options, stdio: 'inherit' },
    )
    this.leader.on('exit', () => {
      this.leaderExited = true
    })
    return this.leader as cp.ChildProcessWithoutNullStreams
  }

  /**
   * Spawn a command inside the subcontainer as a non-init process.
   *
   * @param command Argv array representing the command and its arguments
   * @param options Optional environment, working directory, user, and stdio overrides
   */
  async spawn(
    command: string[],
    options: CommandOptions & StdioOptions = { stdio: 'inherit' },
  ): Promise<cp.ChildProcess> {
    await this.waitProc()
    await this.fileMounts.sync()
    const imageMeta: T.ImageMetadata = await fs
      .readFile(`/media/startos/images/${this.imageId}.json`, {
        encoding: 'utf8',
      })
      .catch(() => '{}')
      .then(JSON.parse)
    const prepared = commandOptions(imageMeta, this.imageId, options)
    return cp.spawn(
      'start-container',
      ['subcontainer', 'exec', ...prepared.args, this.rootfs, ...command],
      prepared.options,
    )
  }

  /**
   * Write a file to the subcontainer's filesystem.
   *
   * @param path Path relative to the subcontainer rootfs (e.g. `"/etc/config.json"`)
   * @param data The data to write
   * @param options Optional write options (same as `node:fs/promises` `writeFile`)
   */
  async writeFile(
    path: string,
    data:
      | string
      | NodeJS.ArrayBufferView
      | Iterable<string | NodeJS.ArrayBufferView>
      | AsyncIterable<string | NodeJS.ArrayBufferView>,
    options?: Parameters<typeof fs.writeFile>[2],
  ): Promise<void> {
    const fullPath = this.subpath(path)
    const dir = fullPath.replace(/\/[^/]*\/?$/, '')
    await fs.mkdir(dir, { recursive: true })
    return fs.writeFile(fullPath, data, options)
  }
}

/**
 * Lazy subcontainer: a handle whose backing filesystem is materialized on
 * first use (or explicit {@link SubContainerLazy.eager}). The narrow types
 * for `rootfs` / `guid` / `subpath()` are `Promise<...>`.
 *
 * Construct via {@link SubContainer.of}. Identity is generated at
 * construction and preserved across materialization.
 *
 * Sharing across consumers: pass the same `SubContainerLazy` to multiple
 * `addDaemon` calls. The first consumer to call a method (or `.eager()`)
 * triggers materialization; all consumers end up holding the same
 * underlying {@link SubContainerEager}.
 */
export class SubContainerLazy<
  Manifest extends T.SDKManifest,
  Effects extends T.Effects = T.Effects,
>
  extends Drop
  implements SubContainer<Manifest, Effects>
{
  readonly identity: symbol = Symbol('subcontainer')
  readonly imageId: keyof Manifest['images'] & T.ImageId
  readonly sharedRun: boolean
  readonly layers: VolumePath<Manifest>[]
  readonly persist: VolumePath<Manifest> | null
  readonly name: string
  /** The mounts declared at construction. Read by `Daemons.dynamic`'s configHash. */
  readonly mounts: Mounts<Manifest> | null

  /** @internal Declared or attempted shared-volume dependencies of this container. */
  get dependsOnSharedVolumes(): boolean {
    return (
      !!this.mounts?.sharedVolumes.length ||
      !!this.created?.dependsOnSharedVolumes
    )
  }

  private materialized: Promise<SubContainerEager<Manifest, Effects>> | null =
    null
  private created: SubContainerEager<Manifest, Effects> | null = null
  private destroyRequested = false
  private detachRequested = false
  private holds = new Set<{
    release: (() => Promise<void>) | null
  }>()

  constructor(
    readonly effects: Effects,
    image: SubContainerImage<Manifest>,
    mounts: Mounts<Manifest> | null,
    name: string,
  ) {
    super()
    this.imageId = image.imageId
    this.sharedRun = image.sharedRun ?? false
    this.layers = image.layers ?? []
    this.persist = image.persist ?? null
    this.mounts = mounts
    this.name = name
  }

  /**
   * Materialize the underlying eager subcontainer and return it. Concurrent
   * calls share one attempt; successful materialization is cached, while a
   * failed attempt is logged and retried by the next call. Useful when you
   * need the synchronous `SubContainerEager` interface (e.g. sync `rootfs` /
   * `subpath()`) — for ordinary command execution, just call `.exec()` /
   * `.writeFile()` directly and the lazy handle materializes internally.
   */
  eager(): Promise<SubContainerEager<Manifest, Effects>> {
    return (this.materialized ??= SubContainerEager._of<Manifest, Effects>(
      this.effects,
      {
        imageId: this.imageId,
        sharedRun: this.sharedRun,
        layers: this.layers,
        persist: this.persist,
      },
      this.mounts,
      this.name,
      this.identity,
      eager => {
        this.created = eager
        if (this.detachRequested) eager.detach()
      },
    )
      .catch(e => {
        this.created = null
        this.materialized = null
        logErrorOnce(e)
        throw e
      })
      .then(eager => {
        for (const hold of this.holds) {
          if (!hold.release) hold.release = eager.hold()
        }
        if (this.destroyRequested) eager.destroy().catch(logErrorOnce)
        return eager
      }))
  }

  /** Absolute path to the materialized subcontainer's rootfs. Triggers materialization on first access. */
  get rootfs(): Promise<string> {
    return this.eager().then(e => e.rootfs)
  }

  /** OS-level guid. Triggers materialization on first access. */
  get guid(): Promise<T.Guid> {
    return this.eager().then(e => e.guid)
  }

  /**
   * Resolve a path within the subcontainer's rootfs. Triggers
   * materialization on first call.
   *
   * @param path Path relative to the rootfs
   */
  async subpath(path: string): Promise<string> {
    return (await this.eager()).subpath(path)
  }

  /**
   * Apply filesystem mounts to this subcontainer (materializes on first
   * call). Mounts beyond the ones declared at construction are not part
   * of `Daemons.dynamic`'s `configHash`.
   *
   * @param mounts The Mounts configuration to apply
   * @returns This lazy handle, for chaining
   */
  async mount(mounts: Mounts<Manifest>): Promise<this> {
    await (await this.eager()).mount(mounts)
    return this
  }

  /** Try an optional shared-volume mount, materializing this subcontainer on first use. */
  async tryMountSharedVolume(
    options: SharedVolumeMountOptions,
  ): Promise<T.SharedVolumeMountResult> {
    return (await this.eager()).tryMountSharedVolume(options)
  }

  /**
   * Take a use-hold on this subcontainer. Materializes the underlying
   * eager subcontainer asynchronously and places the hold on it.
   *
   * The returned release function is safe to call before materialization
   * completes; it cancels the pending hold. Failed materializations keep the
   * hold pending for the next attempt.
   *
   * @returns A release function — call it to drop this hold
   */
  hold(): () => Promise<void> {
    const hold = { release: null as (() => Promise<void>) | null }
    this.holds.add(hold)
    this.eager()
      .then(eager => {
        if (this.holds.has(hold) && !hold.release) {
          hold.release = eager.hold()
        }
      })
      .catch(logErrorOnce)
    return async () => {
      if (!this.holds.delete(hold)) return
      if (hold.release) await hold.release()
    }
  }

  /**
   * Mark this subcontainer for destruction. If already materialized, the
   * underlying eager's destroy is invoked (which respects outstanding
   * holds), after any materialization in flight. Otherwise the request is
   * recorded and applied on materialization.
   */
  async destroy(): Promise<void> {
    this.destroyRequested = true
    const eager = await this.materialized?.catch(logErrorOnce)
    await eager?.destroy()
  }

  /**
   * Detach from the creating context's `onLeaveContext` cleanup, including
   * during materialization. The caller owns teardown through {@link destroy}.
   * Idempotent.
   */
  detach(): void {
    this.detachRequested = true
    this.created?.detach()
  }

  /**
   * Run a command inside this subcontainer (materializes on first call).
   * Does NOT throw on non-zero exit (see {@link execFail}).
   *
   * @param command Argv array representing the command and its arguments
   * @param options Optional environment, user, cwd, stdin input, `timeout` (default 30 s, `null` for no timeout), and `abort`
   */
  async exec(
    command: string[],
    options?: CommandOptions & ExecOptions,
  ): Promise<{
    throw: () => { stdout: string | Buffer; stderr: string | Buffer }
    exitCode: number | null
    exitSignal: NodeJS.Signals | null
    timedOutAfter: number | null
    stdout: string | Buffer
    stderr: string | Buffer
  }> {
    return (await this.eager()).exec(command, options)
  }

  /**
   * Run a command inside this subcontainer, throwing on non-zero exit
   * (materializes on first call).
   *
   * @param command Argv array representing the command and its arguments
   * @param options Optional environment, user, cwd, stdin input, `timeout` (default 30 s, `null` for no timeout), and `abort`
   * @throws {@link ExitError} on non-zero exit code or signal termination
   */
  async execFail(
    command: string[],
    options?: CommandOptions & ExecOptions,
  ): Promise<{ stdout: string | Buffer; stderr: string | Buffer }> {
    return (await this.eager()).execFail(command, options)
  }

  /**
   * Launch a command as the init (PID 1) process of the subcontainer
   * (materializes on first call).
   *
   * @param command Argv array representing the command and its arguments
   * @param options Optional environment, working directory, and user overrides
   */
  async launch(
    command: string[],
    options?: CommandOptions,
  ): Promise<cp.ChildProcessWithoutNullStreams> {
    return (await this.eager()).launch(command, options)
  }

  /**
   * Spawn a command inside the subcontainer as a non-init process
   * (materializes on first call).
   *
   * @param command Argv array representing the command and its arguments
   * @param options Optional environment, working directory, user, and stdio overrides
   */
  async spawn(
    command: string[],
    options?: CommandOptions & StdioOptions,
  ): Promise<cp.ChildProcess> {
    return (await this.eager()).spawn(command, options)
  }

  /**
   * Write a file to the subcontainer's filesystem (materializes on first call).
   *
   * @param path Path relative to the subcontainer rootfs (e.g. `"/etc/config.json"`)
   * @param data The data to write
   * @param options Optional write options (same as `node:fs/promises` `writeFile`)
   */
  async writeFile(
    path: string,
    data:
      | string
      | NodeJS.ArrayBufferView
      | Iterable<string | NodeJS.ArrayBufferView>
      | AsyncIterable<string | NodeJS.ArrayBufferView>,
    options?: Parameters<typeof fs.writeFile>[2],
  ): Promise<void> {
    return (await this.eager()).writeFile(path, data, options)
  }

  onDrop(): void {
    this.materialized?.then(e => e.destroy()).catch(logErrorOnce)
  }
}

export type CommandOptions = {
  /** Environment variables to set for this command; `undefined` unsets one */
  env?: { [variable in string]?: string }
  /** the working directory to run this command in */
  cwd?: string
  /** the user to run this command as */
  user?: string
}

export type StdioOptions = {
  stdio?: cp.StdioOptions
}

/** UID/GID mapping for mount id-remapping (see kernel idmappings docs) */
export type IdMap = { fromId: number; toId: number; range: number }

/** An {@link IdMap} as packages write it. */
export type IdMapInput = {
  /** The (starting) id of the data on the filesystem (u) */
  fromId: number
  /** The (starting) id of the data in the mount point (k) */
  toId: number
  /**
   * Optional: the number of incremental ids to map (r)
   *
   * defaults to 1
   * */
  range?: number
}

/** @internal */
export function normalizeIdmap(idmap: IdMapInput[] | undefined): IdMap[] {
  return (idmap ?? []).map(i => ({
    fromId: i.fromId,
    toId: i.toId,
    range: i.range ?? 1,
  }))
}

/** Union of all mount option types supported by the subcontainer runtime */
export type MountOptions =
  | MountOptionsVolume
  | MountOptionsAssets
  | MountOptionsPointer
  | MountOptionsShared

/** A shared-volume directory mount. Names are editable; select by the granted ID. */
export type SharedVolumeMountOptions = Omit<
  Parameters<T.Effects['mountSharedVolume']>[0],
  'subcontainer' | 'idmap'
> & {
  /**
   * Optional UID/GID remapping, as for a dependency mount: `fromId` is the id
   * on disk and `toId` the id this container sees. Shared-volume files are
   * owned by 1000 on disk; a consumer running as another uid maps 1000 to it.
   * Network (CIFS) volumes ignore it.
   */
  idmap?: IdMapInput[]
}

/** An essential shared-volume mount declared by `Mounts`. */
export type MountOptionsShared = Omit<
  SharedVolumeMountOptions,
  'mountpoint' | 'idmap'
> & {
  type: 'shared'
  idmap: IdMap[]
}

/** Mount options for binding a service volume into a subcontainer */
export type MountOptionsVolume = {
  type: 'volume'
  volumeId: string
  subpath: string | null
  readonly: boolean
  filetype: 'file' | 'directory' | 'infer'
  idmap: IdMap[]
}

/** Mount options for binding packaged static assets into a subcontainer */
export type MountOptionsAssets = {
  type: 'assets'
  subpath: string | null
  filetype: 'file' | 'directory' | 'infer'
  idmap: IdMap[]
}

/** Mount options for binding a dependency package's volume into a subcontainer */
export type MountOptionsPointer = {
  type: 'pointer'
  packageId: string
  volumeId: string
  subpath: string | null
  readonly: boolean
  idmap: IdMap[]
}

/** Output captured from one stream of a command run by {@link SubContainerEager.exec}. */
class CapturedOutput {
  private readonly decoder = new StringDecoder('utf8')
  private captured = ''

  constructor(private readonly stream: Readable | null) {
    stream?.on('data', (chunk: Buffer) => this.append(chunk))
  }

  private append(chunk: Buffer) {
    this.captured += this.decoder.write(chunk)
  }

  /** Null for a closed stream or one without a descriptor. */
  private fd(): number | null {
    if (!this.stream || this.stream.destroyed) return null
    // `_handle` is internal to Node; without it `exec` waits for `close`.
    const fd = (this.stream as unknown as { _handle?: { fd?: unknown } })
      ._handle?.fd
    return typeof fd === 'number' && fd >= 0 ? fd : null
  }

  private get drainable(): boolean {
    return !this.stream || this.stream.destroyed || this.fd() !== null
  }

  private drain(budget: number) {
    const fd = this.fd()
    if (fd === null || !this.stream) return
    this.stream.pause()
    while (this.stream.read() !== null) {}
    const buf = Buffer.allocUnsafe(64 * 1024)
    for (let left = budget; left > 0; ) {
      let n: number
      try {
        n = readSync(fd, buf, 0, Math.min(buf.length, left), null)
      } catch (e) {
        if ((e as NodeJS.ErrnoException).code === 'EINTR') continue
        break
      }
      if (n === 0) break
      this.append(buf.subarray(0, n))
      left -= n
    }
    this.stream.destroy()
  }

  static drainAll(outputs: CapturedOutput[], budget: number) {
    if (outputs.every(o => o.drainable)) {
      for (const o of outputs) o.drain(budget)
    }
  }

  text(): string {
    return this.captured + this.decoder.end()
  }
}

function socketDrainBudget(): number {
  const readSocketSetting = (name: string) => {
    try {
      const value = Number(readFileSync(`/proc/sys/net/core/${name}`, 'utf8'))
      return Number.isSafeInteger(value) && value > 0 ? value : null
    } catch {
      return null
    }
  }
  const initialSendBuffer = readSocketSetting('wmem_default')
  const maxSendBufferOption = readSocketSetting('wmem_max')
  const fallback =
    initialSendBuffer === null || maxSendBufferOption === null
      ? 32 * 1024 * 1024
      : 0
  // SO_SNDBUF doubles its input; the last queued skb can overshoot the buffer.
  return Math.max(
    fallback,
    2 * (initialSendBuffer ?? 0),
    4 * (maxSendBufferOption ?? 0),
  )
}

function commandOptions<Options extends CommandOptions>(
  image: T.ImageMetadata,
  imageId: string,
  options: Options,
) {
  const { user, cwd, env, ...spawnOptions } = options
  return {
    args: [
      ...(image.env == null
        ? [`--env-file=/media/startos/images/${imageId}.env`]
        : []),
      `--user=${user || image.user || 'root'}`,
      `--workdir=${cwd || image.workdir || '/'}`,
    ],
    options: {
      ...spawnOptions,
      env: jsonEnv({ ...image.env, ...env }),
    },
  }
}

function wait(time: number) {
  return new Promise(resolve => setTimeout(resolve, time))
}

/**
 * Error thrown when a subcontainer command exits with a non-zero code or
 * signal. Contains the full result including stdout, stderr, exit code,
 * and exit signal.
 */
export class ExitError extends Error {
  constructor(
    readonly command: string,
    readonly result: {
      exitCode: number | null
      exitSignal: T.Signals | null
      timedOutAfter: number | null
      stdout: string | Buffer
      stderr: string | Buffer
    },
  ) {
    let message: string
    if (result.exitCode) {
      message = `${command} failed with exit code ${result.exitCode}: ${result.stderr}`
    } else if (result.timedOutAfter !== null) {
      message = `${command} timed out after ${result.timedOutAfter}ms and was killed with ${result.exitSignal}: ${result.stderr}`
    } else if (result.exitSignal) {
      message = `${command} terminated with signal ${result.exitSignal}: ${result.stderr}`
    } else {
      message = `${command} succeeded: ${result.stdout}`
    }
    super(message)
  }
}
