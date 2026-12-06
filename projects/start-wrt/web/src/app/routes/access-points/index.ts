import { Component, computed, inject } from '@angular/core'
import { TuiResponsiveDialogService } from '@taiga-ui/addon-mobile'
import { TuiButton, TuiCell, TuiTitle } from '@taiga-ui/core'
import { TuiSkeleton } from '@taiga-ui/kit'
import { TuiHeader } from '@taiga-ui/layout'
import { provideFormService } from 'src/app/services/form.service'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import { AccessPointCandidate } from 'src/app/services/api/api.service'

import { ADOPT_DIALOG, AdoptResult } from './dialog'
import { AccessPointsService } from './service'
import { AccessPointsTable } from './table'

@Component({
  template: `
    <header tuiHeader>
      <hgroup tuiTitle>
        <h2>{{ 'Access Points' | i18n }}</h2>
      </hgroup>
      @if (updatable()) {
        <aside tuiAccessories>
          <button
            tuiButton
            iconStart="@tui.download"
            (click)="service.update([])"
          >
            {{ 'Update all' | i18n }}
          </button>
        </aside>
      }
    </header>
    <table
      [tuiSkeleton]="!service.data()"
      [accessPoints]="service.data() || []"
    ></table>
    <header tuiHeader="h6">
      <hgroup tuiTitle>
        <h3>{{ 'Waiting to be adopted' | i18n }}</h3>
        <p tuiSubtitle>
          {{
            'Routers in the access point role that are cabled to a trunk port and waiting to be adopted.'
              | i18n
          }}
        </p>
      </hgroup>
    </header>
    @for (candidate of service.candidates(); track candidate.address) {
      <div tuiCell>
        <span tuiTitle>
          {{ candidate.model || candidate.address }}
          <span tuiSubtitle>
            @if (candidate.lanMac) {
              {{ 'MAC' | i18n }} {{ candidate.lanMac }} ·
            }
            {{ 'Version' | i18n }} {{ candidate.version }} ·
            {{
              (candidate.hasSticker
                ? 'Sticker Wi-Fi password'
                : 'Adoption code'
              ) | i18n
            }}
          </span>
        </span>
        <button tuiButton size="s" (click)="adopt(candidate)">
          {{ 'Adopt' | i18n }}
        </button>
      </div>
    } @empty {
      <p class="g-secondary">{{ 'No routers are waiting.' | i18n }}</p>
    }
  `,
  host: { class: 'g-page' },
  providers: [provideFormService(AccessPointsService)],
  imports: [
    TuiHeader,
    TuiTitle,
    TuiButton,
    TuiCell,
    TuiSkeleton,
    AccessPointsTable,
    i18nPipe,
  ],
})
export default class AccessPoints {
  private readonly dialogs = inject(TuiResponsiveDialogService)

  protected readonly service = inject(AccessPointsService)
  protected readonly updatable = computed(() =>
    (this.service.data() || []).some(item => this.service.updatable(item)),
  )

  adopt(candidate: AccessPointCandidate) {
    this.dialogs
      .open<AdoptResult>(ADOPT_DIALOG, {
        size: 's',
        data: { candidate, saved: this.service.saved() },
      })
      .subscribe(({ name, secret }) =>
        this.service.adopt({ address: candidate.address, name, secret }),
      )
  }
}
