import { Component, input } from '@angular/core'
import { i18nPipe } from '@start9labs/shared'
import { T } from '@start9labs/start-core'
import { TuiIcon } from '@taiga-ui/core'
import { TuiBadge, TuiTooltip } from '@taiga-ui/kit'

import { VOLUME_STATUSES } from './types'

const APPEARANCES: Record<T.SharedVolumeAvailability, string> = {
  unknown: 'neutral',
  available: 'positive',
  unavailable: 'negative',
}

@Component({
  selector: 'volume-status',
  template: `
    <span tuiBadge [appearance]="appearances[availability()]">
      {{ statuses[availability()] | i18n }}
    </span>
    @if (error(); as error) {
      <tui-icon [tuiTooltip]="tooltip">
        <ng-template #tooltip>{{ error }}</ng-template>
      </tui-icon>
    }
  `,
  styles: `
    :host {
      display: inline-flex;
      align-items: center;
      gap: 0.375rem;
    }

    tui-icon {
      font-size: 1rem;
    }
  `,
  imports: [i18nPipe, TuiBadge, TuiIcon, TuiTooltip],
})
export class VolumeStatus {
  protected readonly statuses = VOLUME_STATUSES
  protected readonly appearances = APPEARANCES

  public readonly availability = input.required<T.SharedVolumeAvailability>()
  public readonly error = input<string | null>(null)
}
