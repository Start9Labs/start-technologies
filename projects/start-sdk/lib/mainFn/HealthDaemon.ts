import { HealthCheckResult } from '../health/checkFns'
import { withGracePeriod } from '../health/isInGracePeriod'
import { defaultTrigger } from '../trigger/defaultTrigger'
import { Ready } from './Daemons'
import { Daemon } from './Daemon'
import { Effects, SDKManifest } from '@start9labs/start-core/types'
import { asError } from '@start9labs/start-core/util/asError'

export const EXIT_SUCCESS = 'EXIT_SUCCESS' as const

export function healthDisplay(ready: Ready | typeof EXIT_SUCCESS) {
  return ready !== EXIT_SUCCESS && ready.display
    ? { name: ready.display, gracePeriod: ready.gracePeriod }
    : null
}

export class HealthDaemon<Manifest extends SDKManifest> {
  private _health: HealthCheckResult = {
    result: 'starting',
    waiting: true,
    message: null,
  }
  private healthWatchers: Array<() => unknown> = []
  private running = false
  private terminated = false
  private transition: Promise<void> = Promise.resolve()
  private started?: number
  private resolveReady: (() => void) | undefined
  private resolvedReady: boolean = false
  private readyPromise: Promise<void>
  private session: AbortController | null = null
  private sentHealth = false
  private pendingHealthWrites = new Set<Promise<void>>()
  constructor(
    readonly daemon: Daemon<Manifest> | null,
    readonly dependencies: HealthDaemon<Manifest>[],
    readonly id: string,
    readonly ready: Ready | typeof EXIT_SUCCESS,
    readonly effects: Effects,
  ) {
    this.readyPromise = new Promise(
      resolve =>
        (this.resolveReady = () => {
          resolve()
          this.resolvedReady = true
        }),
    )
    this.dependencies.forEach(d =>
      d.addWatcher(() => {
        this.updateStatus().catch(err =>
          console.error(`Daemon ${this.id} status update failed:`, err),
        )
      }),
    )
  }

  async term(termOptions?: {
    signal?: NodeJS.Signals | undefined
    timeout?: number | undefined
  }) {
    this.terminated = true
    this.healthWatchers = []
    this.stopSession()
    await this.transition.catch(() => {})
    this.running = false

    await this.daemon?.term({
      ...termOptions,
    })
  }

  async waitForHealthWrites(): Promise<void> {
    while (this.pendingHealthWrites.size > 0) {
      await Promise.all([...this.pendingHealthWrites])
    }
  }

  /** A report may persist even if its RPC rejects. */
  get mayHaveReportedHealth(): boolean {
    return this.sentHealth
  }

  addWatcher(watcher: () => unknown) {
    this.healthWatchers.push(watcher)
  }

  get health() {
    return Object.freeze(this._health)
  }

  // A draining daemon ignores start(); pauses must finish before resumes.
  private changeRunning(newStatus: boolean): Promise<void> {
    const next = this.transition
      .catch(() => {})
      .then(() => this.applyRunning(newStatus))
    this.transition = next
    return next
  }

  private async applyRunning(newStatus: boolean) {
    if (this.terminated || this.running === newStatus) return

    this.running = newStatus

    if (newStatus) {
      console.debug(`Launching ${this.id}...`)
      this.startSession()
      this.started = performance.now()
      try {
        await this.daemon?.start()
      } catch (e) {
        await this.setHealth({
          result: 'failure',
          message: `${this.id} daemon failed to start: ${asError(e).message}`,
        })
      }
    } else {
      console.debug(`Stopping ${this.id}...`)
      this.stopSession()
      // Dependency loss pauses the daemon without destroying its SubContainer.
      await this.daemon?.stop()
    }
  }

  /** Aborts the health check without waiting for an in-flight `ready.fn`. */
  private stopSession() {
    if (!this.session) return
    this.session.abort()
    this.session = null
    this.resetReady()
  }

  private resetReady() {
    this.resolvedReady = false
    this.readyPromise = new Promise(
      resolve =>
        (this.resolveReady = () => {
          resolve()
          this.resolvedReady = true
        }),
    )
  }

  private startSession() {
    this.session?.abort()

    const abort = new AbortController()

    const reportExitHealth = (health: HealthCheckResult) => {
      this.setHealth(health).catch(err =>
        console.error(`Daemon ${this.id} exit health update failed:`, err),
      )
    }

    this.daemon?.onExit(success => {
      if (abort.signal.aborted) return
      if (success && this.ready === 'EXIT_SUCCESS') {
        reportExitHealth({ result: 'success', message: null })
      } else if (!success) {
        const cause = this.daemon?.lastExitError?.message
        reportExitHealth({
          result: 'failure',
          message: cause
            ? `${this.id} daemon crashed: ${cause}`
            : `${this.id} daemon crashed`,
        })
      } else if (!this.daemon?.isOneshot()) {
        reportExitHealth({
          result: 'failure',
          message: `${this.id} daemon exited`,
        })
      }
    })

    if (this.ready !== 'EXIT_SUCCESS')
      void this.runHealthCheckLoop(abort.signal)

    this.session = abort
  }

  private async runHealthCheckLoop(signal: AbortSignal): Promise<void> {
    if (this.ready === 'EXIT_SUCCESS') return
    const trigger = (this.ready.trigger ?? defaultTrigger)(() => ({
      lastResult: this._health.result,
      lastWaiting: 'waiting' in this._health && this._health.waiting,
    }))

    const next = () =>
      new Promise<IteratorResult<unknown, unknown>>((resolve, reject) => {
        const stop = () => resolve({ done: true, value: undefined })
        if (signal.aborted) return stop()
        signal.addEventListener('abort', stop, { once: true })
        trigger.next().then(
          res => {
            signal.removeEventListener('abort', stop)
            resolve(res)
          },
          err => {
            signal.removeEventListener('abort', stop)
            reject(err)
          },
        )
      })

    try {
      for (let res = await next(); !res.done; res = await next()) {
        const response: HealthCheckResult = await Promise.resolve(
          this.ready.fn(signal),
        ).catch(err => {
          return {
            result: 'failure' as const,
            message: 'message' in err ? err.message : String(err),
          }
        })

        if (signal.aborted) break
        await this.setHealth(response)
      }
    } catch (err) {
      if (!signal.aborted) {
        console.error(`Daemon ${this.id} health check failed: ${err}`)
      }
    }
  }

  onReady() {
    return this.readyPromise
  }

  get isReady() {
    return this.resolvedReady
  }

  private async setHealth(health: HealthCheckResult) {
    if (this.terminated) return
    const changed = this._health.result !== health.result
    this._health = health
    if (this.resolveReady && health.result === 'success') {
      this.resolveReady()
    }
    if (changed) this.healthWatchers.forEach(watcher => watcher())
    const display = healthDisplay(this.ready)
    if (!display) return
    const displayedHealth = withGracePeriod(
      health,
      this.started,
      display.gracePeriod,
    )
    if (displayedHealth.result === 'failure') {
      console.error(`Health Check ${this.id} failed:`, health.message)
    }
    this.sentHealth = true
    const rpc = this.effects.setHealth({
      ...displayedHealth,
      id: this.id,
      name: display.name,
    })
    const tracked = Promise.resolve(rpc).then(
      () => {},
      () => {},
    )
    this.pendingHealthWrites.add(tracked)
    tracked.finally(() => this.pendingHealthWrites.delete(tracked))
    await rpc
  }

  async updateStatus() {
    if (this.terminated) return
    const healths = this.dependencies.map(d => ({
      health: d.running && d._health,
      id: d.id,
      display: healthDisplay(d.ready)?.name,
    }))
    const waitingOn = healths.filter(
      h => !h.health || h.health.result !== 'success',
    )
    if (waitingOn.length)
      console.debug(`daemon ${this.id} waiting on ${waitingOn.map(w => w.id)}`)
    if (waitingOn.length) {
      const waitingOnNames = waitingOn.flatMap(w =>
        w.display ? [w.display] : [],
      )
      const message = waitingOnNames.length ? waitingOnNames.join(', ') : null
      await this.setHealth({ result: 'starting', waiting: true, message })
    } else {
      await this.setHealth({ result: 'starting', message: null })
    }
    await this.changeRunning(!waitingOn.length)
  }
}
