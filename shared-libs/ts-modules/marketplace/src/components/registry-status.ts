import { Component, computed, input, Pipe } from '@angular/core'
import { i18nKey, i18nPipe } from '@start9labs/shared'
import type { T } from '@start9labs/start-core'
import { TuiIcon, tuiAppearance } from '@taiga-ui/core'
import { TuiBadge, TuiTooltip } from '@taiga-ui/kit'

const registryStates = {
  connecting: {
    label: 'Connecting',
    appearance: 'info',
    color: 'var(--tui-status-info)',
  },
  connected: {
    label: 'Connected',
    appearance: 'positive',
    color: 'var(--tui-status-positive)',
  },
  error: {
    label: 'Unreachable',
    appearance: 'warning',
    color: 'var(--tui-status-warning)',
  },
} as const satisfies Record<
  T.RegistryStatus,
  { label: i18nKey; appearance: string; color: string }
>

@Pipe({ name: 'registryState' })
export class RegistryStatePipe {
  transform(status: T.RegistryStatus) {
    return registryStates[status]
  }
}

@Component({
  selector: 'span[marketplaceRegistryStatus]',
  host: { tuiBadge: '' },
  hostDirectives: [TuiBadge],
  template: `
    {{ states[status()].label | i18n }}
  `,
  imports: [i18nPipe],
})
export class RegistryStatus {
  private readonly appearance = tuiAppearance(
    computed(() => registryStates[this.status()].appearance),
  )
  protected readonly states = registryStates
  public readonly status = input.required<T.RegistryStatus>({
    alias: 'marketplaceRegistryStatus',
  })
}

@Component({
  selector: 'marketplace-registry-status',
  template: `
    <span [marketplaceRegistryStatus]="status()"></span>
    @if (status() === 'error') {
      <tui-icon [tuiTooltip]="details" />
      <ng-template #details>
        {{ error() || ('Error details are not available' | i18n) }}
      </ng-template>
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
  imports: [RegistryStatus, TuiIcon, TuiTooltip, i18nPipe],
})
export class RegistryConnectionStatus {
  public readonly status = input.required<T.RegistryStatus>()
  public readonly error = input('', {
    transform: (error: string | null | undefined) => error ?? '',
  })
}
