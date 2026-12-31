import { inject, Injectable, signal } from '@angular/core'
import { TuiNotificationService } from '@taiga-ui/core'
import {
  ApiService,
  SystemInfoRes,
  SystemUpdateStream,
  VersionInfo,
} from './api/api.service'
import { AuthService } from './auth.service'
import {
  ConnectionService,
  isNetworkError,
  PROBE_TIMEOUT_MS,
} from './connection.service'
import { RpcSocketService, pauseFor } from '@start9labs/shared'
import { StaleUiService } from './stale-ui.service'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import { i18nKey } from 'src/app/i18n/i18n.providers'
import { fill } from 'src/app/i18n/validation-errors'

const UPDATED_TO_KEY = 'startwrt.updated-to'

@Injectable({
  providedIn: 'root',
})
export class SystemService {
  private readonly api = inject(ApiService)
  private readonly auth = inject(AuthService)
  private readonly alerts = inject(TuiNotificationService)
  private readonly connection = inject(ConnectionService)
  private readonly sockets = inject(RpcSocketService)
  private readonly staleUi = inject(StaleUiService)
  private readonly i18n = inject(i18nPipe)
  private targetVersion = ''

  readonly info = signal<SystemInfoRes | null>(null)
  readonly newerVersions = signal<VersionInfo[]>([])
  readonly updateAvailable = signal(false)
  readonly updating = signal(false)
  readonly reconnecting = signal(false)

  constructor() {
    // Idle pages still need a stale-UI check.
    setInterval(() => {
      if (
        document.visibilityState === 'hidden' ||
        this.updating() ||
        this.reconnecting() ||
        this.connection.unreachable()
      ) {
        return
      }
      // Silent: form pollers and user actions own unreachable reporting.
      this.refresh().catch(() => {})
    }, 30_000)
  }

  async init(): Promise<void> {
    const updatedTo = sessionStorage.getItem(UPDATED_TO_KEY)
    if (updatedTo) {
      sessionStorage.removeItem(UPDATED_TO_KEY)
      this.alerts
        .open(
          fill(this.i18n.transform('Updated to v{version}'), {
            version: updatedTo,
          }),
          { appearance: 'positive' },
        )
        .subscribe()
    }

    try {
      const [info, newerVersions] = await Promise.all([
        this.api.systemInfo(),
        this.api.systemNewerVersions(),
      ])

      this.setInfo(info)
      this.newerVersions.set(newerVersions)
      this.updateAvailable.set(newerVersions.length > 0)
    } catch (e) {
      console.error('Failed to fetch system info:', e)
    }
  }

  async refresh(): Promise<void> {
    this.setInfo(await this.api.systemInfo())
  }

  private setInfo(info: SystemInfoRes): void {
    this.info.set(info)
    this.staleUi.check(info)
  }

  async startUpdate(targetVersion: string): Promise<void> {
    this.targetVersion = targetVersion
    this.updating.set(true)
    // The update dialog owns recovery while background probes are suppressed.
    this.connection.suppress()

    let stream: SystemUpdateStream
    try {
      stream = await this.api.systemUpdate({ targetVersion })
    } catch (e) {
      if (isNetworkError(e)) {
        this.awaitVersion()
        return
      }
      this.updating.set(false)
      this.connection.resume()
      void this.init()
      throw e
    }
    const { target } = stream.initial
    if (!target) {
      this.updating.set(false)
      this.connection.resume()
      return
    }
    this.targetVersion = target
    void this.observeUpdate(stream.items)
  }

  /** A dropped stream starts recovery; a verified response confirms the update. */
  private async observeUpdate(
    items: SystemUpdateStream['items'],
  ): Promise<void> {
    try {
      for await (const _ of items);
      this.awaitVersion()
    } catch (error) {
      if (isNetworkError(error)) this.awaitVersion()
      else {
        this.updating.set(false)
        this.connection.resume()
        this.showUpdateError('Update failed — check device logs')
      }
    }
  }

  private awaitVersion(): void {
    this.updating.set(false)
    this.reconnecting.set(true)
    void this.pollForReconnect()
  }

  private showUpdateError(message: i18nKey): void {
    this.alerts
      .open(this.i18n.transform(message), { appearance: 'negative' })
      .subscribe()
    void this.init()
  }

  private async pollForReconnect(): Promise<void> {
    try {
      for (let i = 0; i < 60; i++) {
        await pauseFor(5_000)
        const info = await this.api.systemInfo(PROBE_TIMEOUT_MS).catch(e => {
          if (isNetworkError(e)) this.sockets.disconnect()
          return null
        })
        // An old-version reply cannot distinguish a pending update from a failure.
        if (info?.version !== this.targetVersion) continue

        if (this.staleUi.isStale(info)) {
          sessionStorage.setItem(UPDATED_TO_KEY, this.targetVersion)
          window.location.reload()
          return
        }
        this.alerts
          .open(
            fill(this.i18n.transform('Updated to v{version}'), {
              version: this.targetVersion,
            }),
            { appearance: 'positive' },
          )
          .subscribe()
        this.auth.setUnverified()
        return
      }
      this.showUpdateError('Could not confirm the update — check device logs')
    } finally {
      this.reconnecting.set(false)
      this.connection.resume()
    }
  }
}
