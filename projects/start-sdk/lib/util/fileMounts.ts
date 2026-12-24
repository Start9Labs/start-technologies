import { filePath, withFileQueue } from './fileAccess'
import { PathQueue } from './PathQueue'

const mounts = new Map<string, Set<FileMount>>()

type FileMount = {
  active: boolean
  refresh: (signal: AbortSignal) => Promise<void>
  pending: Set<Promise<void>>
}

type Registration = { path: string; mount: FileMount }

async function track(mount: FileMount, pending: Promise<void>): Promise<void> {
  mount.pending.add(pending)
  try {
    await pending
  } finally {
    mount.pending.delete(pending)
  }
}

function unregister({ path, mount }: Registration): void {
  mount.active = false
  const set = mounts.get(path)
  set?.delete(mount)
  if (!set?.size) mounts.delete(path)
}

export function hasFileMounts(path: string): boolean {
  return mounts.has(path)
}

/** The caller must hold the source's `withFileQueue` through refresh. */
export async function refreshFileMounts(
  path: string,
  signal: AbortSignal,
): Promise<void> {
  for (const mount of mounts.get(path) ?? []) {
    if (mount.active) await mount.refresh(signal)
  }
}

/**
 * Links volume files to their startd attachments without inspecting the mountpoint.
 * Refreshes run in the mountpoint's queue after mounts already queued there.
 */
export class FileMounts {
  private readonly registrations = new Map<string, Registration>()

  constructor(private readonly queue = new PathQueue()) {}

  /** Stops refreshing the target. The caller must hold the target's queue. */
  retire(target: string): void {
    const registration = this.registrations.get(target)
    if (!registration) return
    this.registrations.delete(target)
    unregister(registration)
  }

  /**
   * Replaces the target's registration and reconciles it.
   * `refresh` resolves false when startd has no current file watch for the attachment.
   * The caller must hold the target's queue.
   */
  async add(
    source: string,
    target: string,
    refresh: () => Promise<boolean>,
  ): Promise<void> {
    this.retire(target)
    const path = await filePath(source)
    const mount: FileMount = {
      active: true,
      pending: new Set(),
      refresh: signal =>
        track(
          mount,
          this.queue.run(target, () => requestRefresh(signal)),
        ),
    }
    const requestRefresh = async (signal: AbortSignal) => {
      if (!mount.active) return
      signal.throwIfAborted()
      if (
        !(await refresh()) &&
        this.registrations.get(target)?.mount === mount
      ) {
        this.retire(target)
      }
    }
    let set = mounts.get(path)
    if (!set) {
      set = new Set()
      mounts.set(path, set)
    }
    set.add(mount)
    this.registrations.set(target, { path, mount })
    await track(mount, requestRefresh(new AbortController().signal))
  }

  async sync(): Promise<void> {
    for (const { path, mount } of [...this.registrations.values()]) {
      await track(
        mount,
        withFileQueue(path, async (_, signal) => {
          if (mount.active) await mount.refresh(signal)
        }),
      )
    }
  }

  async close(): Promise<void> {
    const registrations = [...this.registrations.values()]
    this.registrations.clear()
    registrations.forEach(unregister)
    await Promise.all(
      registrations.flatMap(({ mount }) =>
        [...mount.pending].map(pending => pending.catch(() => {})),
      ),
    )
  }
}
