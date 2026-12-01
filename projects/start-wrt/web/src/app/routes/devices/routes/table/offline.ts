import { Component, inject, input } from '@angular/core'
import { RouterLink } from '@angular/router'
import { TuiTable, TuiTableDirective } from '@taiga-ui/addon-table'
import { TuiButton, TuiLink } from '@taiga-ui/core'
import { TuiChip } from '@taiga-ui/kit'
import { Placeholder } from 'src/app/components/placeholder'
import { DataUsageMbPipe } from 'src/app/routes/devices/data-usage.pipe'
import { DevicesService } from 'src/app/routes/devices/service'
import { DEVICE_SORTERS, DeviceTableItem } from 'src/app/routes/devices/utils'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'

@Component({
  selector: 'table[devicesOffline]',
  template: `
    <caption [style.background]="'var(--tui-background-neutral-2)'">
      {{ 'Offline' | i18n }}
    </caption>
    <thead>
      <tr>
        <th tuiTh [sorter]="sorters.name">{{ 'Name' | i18n }}</th>
        <th tuiTh [sorter]="sorters.mac">{{ 'MAC' | i18n }}</th>
        <th tuiTh [sorter]="sorters.ip">{{ 'IP' | i18n }}</th>
        <th tuiTh [sorter]="sorters.data">{{ 'Data (MB)' | i18n }}</th>
        <th tuiTh></th>
      </tr>
    </thead>
    <tbody>
      @for (
        item of devicesOffline() | tuiTableSort;
        track item.mac ?? item.ipv4
      ) {
        <tr>
          <td tuiTd>
            @if (item.mac) {
              <a tuiLink routerLink="device" [queryParams]="{ mac: item.mac }">
                <strong>{{ item.name }}</strong>
              </a>
            } @else {
              <strong>{{ item.name }}</strong>
            }
          </td>
          <td tuiTd>{{ item.mac || '-' }}</td>
          <td tuiTd>
            @if (item.ipv4) {
              <div
                tuiChip
                size="xs"
                [iconStart]="item.ipv4Static ? '@tui.lock' : ''"
              >
                {{ item.ipv4 }}
              </div>
            }
            @if (item.ipv6) {
              <div tuiChip size="xs">
                {{ item.ipv6 }}
              </div>
            }
          </td>
          <td tuiTd>
            @if (item.dataUsage | dataUsageMb; as formatted) {
              {{ formatted }}
            } @else {
              <span class="g-secondary">—</span>
            }
          </td>
          <td tuiTd class="actions">
            @if (item.mac) {
              <button
                appearance="secondary"
                size="xs"
                tuiButton
                (click)="onForget(item.mac)"
              >
                {{ 'Forget' | i18n }}
              </button>
            }
          </td>
        </tr>
      } @empty {
        <tr>
          <td colspan="5">
            <app-placeholder icon="@tui.screen-share-off">
              {{ 'No offline devices' | i18n }}
            </app-placeholder>
          </td>
        </tr>
      }
    </tbody>
  `,
  styles: `
    .actions {
      text-align: right;

      button + button {
        margin-left: 0.5rem;
      }
    }
  `,
  imports: [
    RouterLink,
    TuiTable,
    TuiButton,
    TuiChip,
    TuiLink,
    Placeholder,
    DataUsageMbPipe,
    i18nPipe,
  ],
  host: { class: 'g-table' },
  hostDirectives: [TuiTableDirective],
})
export class DevicesOffline {
  private readonly service = inject(DevicesService)

  protected readonly sorters = DEVICE_SORTERS

  readonly devicesOffline = input<readonly DeviceTableItem[]>([])

  constructor() {
    inject<TuiTableDirective<DeviceTableItem>>(TuiTableDirective).sorter.set(
      DEVICE_SORTERS.name,
    )
  }

  async onForget(mac: string) {
    await this.service.forget(mac)
  }
}
