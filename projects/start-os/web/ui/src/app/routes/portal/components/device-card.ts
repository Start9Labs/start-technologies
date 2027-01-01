import { Component, input } from '@angular/core'
import { i18nPipe } from '@start9labs/shared'
import { T } from '@start9labs/start-core'
import { TuiIcon } from '@taiga-ui/core'

const TITLES = {
  bluray: 'Blu-ray drive',
  dvd: 'DVD drive',
  cd: 'CD drive',
} as const

const CONNECTIONS = { usb: 'USB', builtin: 'Built-in' } as const

// A drive in plain words. Its controls are projected after the text.
@Component({
  selector: 'device-card',
  template: `
    <tui-icon icon="@tui.disc-3" aria-hidden="true" />
    <div class="text">
      <strong>
        {{ title() | i18n }}
        @if (device().connection; as connection) {
          · {{ connections[connection] | i18n }}
        }
      </strong>
      <span class="model">{{ device().name }}</span>
      <span [class.g-positive]="device().connected">
        {{ (device().connected ? 'Ready' : 'Unplugged') | i18n }}
      </span>
      @if (device().identifiedByPort) {
        <span class="note">
          {{
            'Recognized by its port because it has no unique serial number. Another such drive in this port gets the same access.'
              | i18n
          }}
        </span>
      }
      <ng-content />
    </div>
    <ng-content select="[action]" />
  `,
  styles: `
    :host {
      display: flex;
      flex-wrap: wrap;
      align-items: center;
      gap: 1rem;
      padding: 0.75rem 0;
    }

    :host:not(:last-of-type) {
      border-block-end: 1px solid var(--tui-border-normal);
    }

    tui-icon {
      font-size: 2rem;
      color: var(--tui-text-secondary);
    }

    .text {
      display: flex;
      flex: 1;
      flex-direction: column;
      min-inline-size: 12rem;
    }

    .model,
    .note {
      color: var(--tui-text-secondary);
    }
  `,
  imports: [TuiIcon, i18nPipe],
})
export class DeviceCard {
  public readonly device = input.required<T.Device>()

  protected readonly connections = CONNECTIONS

  protected title() {
    const format = this.device().format
    return format ? TITLES[format] : 'Disc drive'
  }
}
