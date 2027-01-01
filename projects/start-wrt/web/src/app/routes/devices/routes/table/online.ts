import { Component, inject, input } from '@angular/core'
import { RouterLink } from '@angular/router'
import { TuiTable, TuiTableDirective } from '@taiga-ui/addon-table'
import { TuiLink } from '@taiga-ui/core'
import { TuiChip, TuiFormatNumberPipe } from '@taiga-ui/kit'
import { Placeholder } from 'src/app/components/placeholder'
import { DEVICE_SORTERS, DeviceTableItem } from 'src/app/routes/devices/utils'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'

@Component({
  selector: 'table[devicesOnline]',
  template: `
    <caption [style.background]="'var(--tui-status-positive-pale)'">
      {{ 'Online' | i18n }}
    </caption>
    <thead>
      <tr>
        <th tuiTh [sorter]="sorters.name">{{ 'Name' | i18n }}</th>
        <th tuiTh [sorter]="sorters.connection">
          {{ 'Connection' | i18n }}
        </th>
        <th tuiTh [sorter]="sorters.securityProfile">
          {{ 'Security Profile' | i18n }}
        </th>
        <th tuiTh [sorter]="sorters.mac">{{ 'MAC' | i18n }}</th>
        <th tuiTh [sorter]="sorters.ip">{{ 'IP' | i18n }}</th>
        <th tuiTh [sorter]="sorters.data" [style.min-width.rem]="6">
          {{ 'Data' | i18n }}
        </th>
        <th tuiTh [style.min-width.rem]="9">{{ 'Speed' | i18n }}</th>
        <th tuiTh></th>
      </tr>
    </thead>
    <tbody>
      @for (
        item of devicesOnline() | tuiTableSort;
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
          <td tuiTd>
            <div
              tuiChip
              size="xs"
              [iconStart]="getConnectionIcon(item.connection)"
            >
              {{ item.connection }}
            </div>
          </td>
          <td tuiTd>
            <a tuiLink routerLink="/profiles">
              {{ item.securityProfile || '-' }}
            </a>
          </td>
          <td tuiTd>{{ item.mac || '-' }}</td>
          <td tuiTd>
            @if (item.ipv4) {
              <div
                tuiChip
                size="xs"
                [iconStart]="
                  !item.mac ? '@tui.shield' : item.ipv4Static ? '@tui.lock' : ''
                "
              >
                {{ item.ipv4 }}
              </div>
            }
            @if (item.ipv6) {
              <div tuiChip size="xs">
                {{ item.ipv6 }}
              </div>
            }
            @if (!item.mac) {
              <small class="g-secondary">
                {{ 'Inbound VPN address' | i18n }}
              </small>
            }
          </td>
          <td tuiTd class="number">
            {{ item.dataUsage ?? 0 | tuiFormatNumber: dataFormat }}
            <small class="g-secondary">GB</small>
          </td>
          <td tuiTd class="number">
            @if (item.speed?.up != null) {
              <div tuiChip size="xs" iconStart="@tui.arrow-up">
                <span>
                  {{ item.speed.up | tuiFormatNumber: speedFormat }}
                  <small class="g-secondary">MB/s</small>
                </span>
              </div>
            }
            @if (item.speed?.down != null) {
              <div tuiChip size="xs" iconStart="@tui.arrow-down">
                <span>
                  {{ item.speed.down | tuiFormatNumber: speedFormat }}
                  <small class="g-secondary">MB/s</small>
                </span>
              </div>
            }
          </td>
          <td tuiTd></td>
        </tr>
      } @empty {
        <tr>
          <td colspan="8">
            <app-placeholder icon="@tui.monitor-smartphone">
              {{ 'No online devices' | i18n }}
            </app-placeholder>
          </td>
        </tr>
      }
    </tbody>
  `,
  styles: `
    .number {
      font-variant-numeric: tabular-nums;
      white-space: nowrap;
    }
  `,
  imports: [
    RouterLink,
    TuiTable,
    TuiFormatNumberPipe,
    TuiChip,
    TuiLink,
    Placeholder,
    i18nPipe,
  ],
  host: { class: 'g-table' },
  hostDirectives: [TuiTableDirective],
})
export class DevicesOnline {
  protected readonly sorters = DEVICE_SORTERS
  protected readonly dataFormat = {
    minimumFractionDigits: 1,
    maximumFractionDigits: 1,
  }
  protected readonly speedFormat = {
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  }

  readonly devicesOnline = input<readonly DeviceTableItem[]>([])

  constructor() {
    inject<TuiTableDirective<DeviceTableItem>>(TuiTableDirective).sorter.set(
      DEVICE_SORTERS.name,
    )
  }

  protected getConnectionIcon(connection?: string): string {
    if (!connection) return '@tui.monitor'
    const lower = connection.toLowerCase()
    if (lower.includes('ethernet') || lower.includes('eth')) {
      return '@tui.cable'
    }
    if (lower.includes('wi-fi') || lower.includes('wifi')) {
      return '@tui.wifi'
    }
    if (lower.startsWith('vpn')) {
      return '@tui.shield'
    }
    return '@tui.monitor'
  }
}
