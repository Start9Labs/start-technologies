import { NgTemplateOutlet } from '@angular/common'
import { Component, computed, DestroyRef, inject, signal } from '@angular/core'
import { FormsModule } from '@angular/forms'
import { Router } from '@angular/router'
import { getErrorMessage, pauseFor } from '@start9labs/shared'
import {
  TuiButton,
  TuiCheckbox,
  TuiLabel,
  TuiLink,
  TuiLoader,
  TuiNotification,
  TuiScrollbar,
  TuiTitle,
} from '@taiga-ui/core'
import { TuiCardLarge, TuiHeader, TuiList } from '@taiga-ui/layout'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import { AdoptStatusRes, ApiService } from 'src/app/services/api/api.service'
import { AuthService } from 'src/app/services/auth.service'
import {
  ConnectionService,
  isNetworkError,
  PROBE_TIMEOUT_MS,
} from 'src/app/services/connection.service'
import { LUCI_URL } from 'src/app/utils/luci'

type Step = 'review' | 'applying' | 'done'

const APPLY_TIMEOUT_MS = 20_000
/** Counted from Confirm. */
const APPLY_GRACE_MS = 60_000
const POLL_INTERVAL_MS = 3000

@Component({
  template: `
    <tui-scrollbar>
      <section tuiCardLarge>
        <img alt="StartWRT" src="assets/favicon.svg" />

        @switch (step()) {
          @case ('review') {
            <header tuiHeader>
              <hgroup tuiTitle>
                <h2>{{ 'Set up StartWRT' | i18n }}</h2>
                <p tuiSubtitle>
                  {{
                    'StartWRT is installed but is not managing this router yet. Review what it will change, then confirm.'
                      | i18n
                  }}
                </p>
              </hgroup>
            </header>

            @if (loading()) {
              <tui-loader />
            } @else if (loadError()) {
              <div tuiNotification appearance="negative">
                {{ 'Could not load the adoption preview' | i18n }}:
                {{ loadError() }}
              </div>
            } @else if (status(); as status) {
              @if (status.changes.length) {
                <h3 tuiTitle>{{ 'StartWRT will change' | i18n }}</h3>
                <ul tuiList="s">
                  @for (change of status.changes; track $index) {
                    <li>
                      <code class="g-secondary">{{ change.file }}</code>
                      {{ change.what }}
                    </li>
                  }
                </ul>
              } @else {
                <div tuiNotification appearance="positive">
                  {{
                    'Nothing to change — this router already satisfies everything StartWRT needs.'
                      | i18n
                  }}
                </div>
              }

              @for (warning of status.warnings; track $index) {
                <div tuiNotification appearance="info">{{ warning }}</div>
              }

              @if (status.conflicts.length) {
                <h3 tuiTitle>
                  {{ "Conflicts with this router's configuration" | i18n }}
                </h3>
                @for (conflict of status.conflicts; track $index) {
                  <div
                    tuiNotification
                    [appearance]="conflict.remedy ? 'warning' : 'negative'"
                  >
                    <dl tuiList="s">
                      <dt>{{ 'Found' | i18n }}</dt>
                      <dd>
                        <code class="g-secondary">{{ conflict.file }}</code>
                        {{ conflict.found }}
                      </dd>
                      <dt>{{ 'StartWRT needs' | i18n }}</dt>
                      <dd>{{ conflict.requirement }}</dd>
                      <dt>{{ 'If you continue' | i18n }}</dt>
                      <dd>
                        {{
                          conflict.remedy ||
                            ("No automatic fix — change the router's configuration and check again."
                              | i18n)
                        }}
                      </dd>
                    </dl>
                  </div>
                }
                @if (!status.blocked) {
                  <label tuiLabel>
                    <input type="checkbox" tuiCheckbox [(ngModel)]="resolve" />
                    {{
                      "Replace the conflicting settings with StartWRT's" | i18n
                    }}
                  </label>
                  @if (willReaddress()) {
                    <ng-container
                      *ngTemplateOutlet="
                        moving;
                        context: { $implicit: status.lan }
                      "
                    />
                  }
                }
              }
            }

            @if (applyError()) {
              <div tuiNotification appearance="negative">
                {{ applyError() }}
              </div>
            }

            <footer>
              <a tuiButton appearance="flat" [href]="luciUrl">
                {{ 'Keep using LuCI' | i18n }}
              </a>
              <span>
                <button
                  tuiButton
                  appearance="secondary"
                  [disabled]="loading()"
                  (click)="load()"
                >
                  {{ 'Check again' | i18n }}
                </button>
                <button
                  tuiButton
                  appearance="primary"
                  [disabled]="!canApply()"
                  (click)="apply()"
                >
                  {{ 'Confirm' | i18n }}
                </button>
              </span>
            </footer>
          }
          @case ('applying') {
            <header tuiHeader>
              <h2 tuiTitle>{{ 'Applying...' | i18n }}</h2>
            </header>
            <tui-loader />
            @if (readdressed()) {
              <ng-container
                *ngTemplateOutlet="moving; context: { $implicit: lan() }"
              />
            }
          }
          @case ('done') {
            <header tuiHeader>
              <hgroup tuiTitle>
                <h2>{{ 'StartWRT is now managing this router.' | i18n }}</h2>
                @if (readdressed()) {
                  <p tuiSubtitle>
                    {{
                      'The LAN address changed. Reconnect to the network, then open the address below.'
                        | i18n
                    }}
                  </p>
                  <p tuiSubtitle>
                    <a tuiLink [href]="'http://' + lan() + '/'">
                      http://{{ lan() }}/
                    </a>
                  </p>
                }
              </hgroup>
            </header>
            @if (!readdressed()) {
              <footer>
                <button tuiButton appearance="primary" (click)="enter()">
                  {{ 'Open StartWRT' | i18n }}
                </button>
              </footer>
            }
          }
        }
      </section>
    </tui-scrollbar>

    <ng-template #moving let-lan>
      <div tuiNotification appearance="warning">
        <p>
          {{
            'Confirming changes the LAN address, so this connection will drop. Afterwards, reconnect to the network and open the address below.'
              | i18n
          }}
        </p>
        <a tuiLink [href]="'http://' + lan + '/'">http://{{ lan }}/</a>
      </div>
    </ng-template>
  `,
  styles: `
    :host {
      display: block;
      block-size: 100%;
    }

    tui-scrollbar {
      block-size: 100%;
    }

    section {
      inline-size: min(36rem, 100vw - 2rem);
      margin: 2rem auto;
    }

    img {
      inline-size: 5rem;
      block-size: 5rem;
      margin-inline: auto;
    }

    footer {
      display: flex;
      flex-wrap: wrap;
      justify-content: space-between;
      gap: 0.5rem;
    }

    footer span {
      display: flex;
      flex-wrap: wrap;
      justify-content: flex-end;
      gap: 0.5rem;
      margin-inline-start: auto;
    }

    :host-context(body:not([tuiTheme])) img {
      filter: invert(1);
    }
  `,
  imports: [
    FormsModule,
    NgTemplateOutlet,
    TuiButton,
    TuiCardLarge,
    TuiCheckbox,
    TuiHeader,
    TuiLabel,
    TuiLink,
    TuiList,
    TuiLoader,
    TuiNotification,
    TuiScrollbar,
    TuiTitle,
    i18nPipe,
  ],
})
export default class Adopt {
  private readonly api = inject(ApiService)
  private readonly auth = inject(AuthService)
  private readonly connection = inject(ConnectionService)
  private readonly destroyRef = inject(DestroyRef)
  private readonly i18n = inject(i18nPipe)
  private readonly router = inject(Router)

  protected readonly luciUrl = LUCI_URL
  protected readonly step = signal<Step>('review')
  protected readonly status = signal<AdoptStatusRes | null>(null)
  protected readonly loading = signal(true)
  protected readonly loadError = signal('')
  protected readonly applyError = signal('')
  protected readonly resolve = signal(false)
  protected readonly lan = signal('')
  protected readonly readdressed = signal(false)

  protected readonly willReaddress = computed(() => {
    const status = this.status()
    return (
      !!status &&
      this.resolve() &&
      !!status.lan &&
      status.lan !== status.currentLan
    )
  })

  protected readonly canApply = computed(() => {
    const status = this.status()
    return (
      !this.loading() &&
      !this.loadError() &&
      !!status &&
      !status.blocked &&
      (!status.conflicts.length || this.resolve())
    )
  })

  constructor() {
    this.load()
  }

  protected async load(): Promise<void> {
    this.loading.set(true)
    this.loadError.set('')
    this.applyError.set('')
    this.resolve.set(false)
    this.status.set(null)
    try {
      const status = await this.api.adoptStatus()
      if (!status.guest) return this.enter()
      if (status.adopted) return await this.untilServing()
      this.status.set(status)
    } catch (e: unknown) {
      this.loadError.set(getErrorMessage(e))
    } finally {
      this.loading.set(false)
    }
  }

  protected async apply(): Promise<void> {
    const status = this.status()
    if (this.step() !== 'review' || !status || !this.canApply()) return
    const deadline = Date.now() + APPLY_GRACE_MS
    this.lan.set(status.lan || '')
    this.readdressed.set(this.willReaddress())
    this.step.set('applying')
    try {
      const { lan } = await this.api.adoptApply(
        { resolveConflicts: this.resolve(), plan: status.plan },
        APPLY_TIMEOUT_MS,
      )
      this.lan.set(lan || '')
      this.readdressed.set(!!lan && lan !== status.currentLan)
    } catch (e: unknown) {
      const refusal = isNetworkError(e)
        ? await this.unfinished(deadline)
        : getErrorMessage(e)
      if (refusal) {
        this.step.set('review')
        await this.load()
        this.applyError.set(refusal)
        return
      }
    }
    this.step.set('done')
  }

  protected enter(): void {
    this.auth.guest.set(false)
    this.router.navigate(['/'])
  }

  /** An adopted router serves the app once its post-adopt reconcilers have run. */
  private async untilServing(): Promise<void> {
    while (!this.destroyRef.destroyed) {
      try {
        const { guest } = await this.api.setupStatus(PROBE_TIMEOUT_MS)
        if (!guest) return this.enter()
      } catch {}
      await pauseFor(POLL_INTERVAL_MS)
    }
  }

  /** Empty once the router reports the apply finished. */
  private async unfinished(deadline: number): Promise<string> {
    const readdressed = this.readdressed()
    while (!this.destroyRef.destroyed) {
      let answered = false
      try {
        const { guest } = await this.api.setupStatus(PROBE_TIMEOUT_MS)
        if (!guest) return ''
        answered = true
      } catch (e: unknown) {
        if (isNetworkError(e)) {
          this.connection.reportUnreachable(
            readdressed
              ? {
                  message: this.i18n.transform(
                    'Reconnecting to the new address…',
                  ),
                }
              : {},
          )
        }
      }
      // A client waiting for its new lease outlasts the deadline.
      if (Date.now() > deadline && (answered || !readdressed)) {
        return this.i18n.transform(
          'The router did not finish applying the changes. Review them again, then confirm.',
        )
      }
      await pauseFor(POLL_INTERVAL_MS)
    }
    return ''
  }
}
