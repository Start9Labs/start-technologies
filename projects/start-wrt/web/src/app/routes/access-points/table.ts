import { Component, inject, input } from '@angular/core'
import { FormsModule } from '@angular/forms'
import { TuiResponsiveDialogService } from '@taiga-ui/addon-mobile'
import { TuiTable, TuiTableDirective } from '@taiga-ui/addon-table'
import { TuiButton, TuiDataList, TuiDropdown, TuiLink } from '@taiga-ui/core'
import {
  TUI_CONFIRM,
  TuiBadge,
  TuiButtonSelect,
  TuiChevron,
} from '@taiga-ui/kit'
import { filter } from 'rxjs'
import { Placeholder } from 'src/app/components/placeholder'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import { AccessPoint } from 'src/app/services/api/api.service'

import { AccessPointsService } from './service'

const BAND = { '2g': '2.4 GHz', '5g': '5 GHz', '6g': '6 GHz' } as const

@Component({
  selector: '[accessPoints]',
  template: `
    <thead>
      <tr>
        <th tuiTh [sorter]="'name' | tuiSorter">{{ 'Name' | i18n }}</th>
        <th tuiTh>{{ 'Status' | i18n }}</th>
        <th tuiTh>{{ 'Version' | i18n }}</th>
        <th tuiTh>{{ 'Trunk port' | i18n }}</th>
        <th tuiTh>{{ 'Radios' | i18n }}</th>
        <th tuiTh>{{ 'Ports' | i18n }}</th>
        <th tuiTh>{{ 'Devices' | i18n }}</th>
        <th tuiTh [style.width.rem]="3"></th>
      </tr>
    </thead>
    <tbody>
      @for (item of accessPoints() | tuiTableSort; track item.name) {
        <tr>
          <td tuiTd>
            <strong>{{ item.name }}</strong>
          </td>
          <td tuiTd>
            @if (!item.live) {
              <span tuiBadge size="s" appearance="negative">
                {{ 'Out of contact' | i18n }}
              </span>
            } @else if (item.dark) {
              <span tuiBadge size="s" appearance="warning">
                {{ 'Not serving' | i18n }}
              </span>
              @if (item.needsUpdate) {
                <div class="g-secondary">{{ 'Update required' | i18n }}</div>
              }
            } @else {
              <span tuiBadge size="s" appearance="positive">
                {{ 'In contact' | i18n }}
              </span>
            }
            <div class="g-secondary">
              {{ 'Generation' | i18n }} {{ item.generationApplied }}
            </div>
          </td>
          <td tuiTd>
            {{ item.version || '—' }}
            @if (item.needsUpdate) {
              <span tuiBadge size="s" appearance="negative">
                {{ 'Update required' | i18n }}
              </span>
            } @else if (item.behind) {
              <span tuiBadge size="s" appearance="warning">
                {{ 'Update available' | i18n }}
              </span>
            } @else if (item.newer) {
              <span tuiBadge size="s" appearance="neutral">
                {{ 'Newer than the main router' | i18n }}
              </span>
            }
            @if (item.update; as update) {
              <div class="g-secondary">
                @switch (update.state) {
                  @case ('queued') {
                    {{ 'Waiting to update' | i18n }}
                  }
                  @case ('updating') {
                    {{ 'Updating to' | i18n }} v{{ update.target }}...
                  }
                  @case ('failed') {
                    {{ 'Update failed' | i18n }}: {{ update.message }}
                  }
                }
              </div>
            }
          </td>
          <td tuiTd>{{ item.port || '—' }}</td>
          <td tuiTd>
            @for (radio of radios(item); track radio.name) {
              <div>{{ radio.name }}: {{ radio.text }}</div>
            } @empty {
              <span class="g-secondary">—</span>
            }
          </td>
          <td tuiTd>
            @for (port of accessPorts(item); track port) {
              <div>
                {{ port }}:
                <button
                  tuiLink
                  tuiChevron
                  tuiButtonSelect
                  tuiDropdownAlign="start"
                  [textContent]="portLabel(item, port)"
                  [ngModel]="item.ports[port] ?? null"
                  (ngModelChange)="onPortChange(item, port, $event)"
                >
                  <tui-data-list *tuiDropdown>
                    <button tuiOption [value]="null">{{ 'Off' | i18n }}</button>
                    @for (p of service.profiles(); track p.vlan_tag) {
                      <button tuiOption [value]="p.vlan_tag">
                        {{ p.fullname }}
                      </button>
                    }
                  </tui-data-list>
                </button>
              </div>
            } @empty {
              <span class="g-secondary">—</span>
            }
          </td>
          <td tuiTd>
            {{ item.clients.length }}
            @for (row of wifiByProfile(item); track row.name) {
              <div class="g-secondary">
                {{ row.name }}: {{ row.count }} {{ 'on Wi-Fi' | i18n }}
              </div>
            }
          </td>
          <td tuiTd>
            <button
              tuiIconButton
              size="xs"
              iconStart="@tui.ellipsis-vertical"
              appearance="icon"
              tuiDropdownAlign="end"
              tuiDropdownAuto
              tuiDropdown
            >
              {{ 'Actions' | i18n }}
              <tui-data-list
                *tuiDropdown="let close"
                size="s"
                (click)="close()"
              >
                @if (service.updatable(item)) {
                  <button
                    tuiOption
                    iconEnd="@tui.download"
                    (click)="service.update([item.name])"
                  >
                    {{ 'Update' | i18n }}
                  </button>
                }
                <button
                  tuiOption
                  iconEnd="@tui.trash"
                  class="g-negative"
                  (click)="remove(item)"
                >
                  {{ 'Remove' | i18n }}
                </button>
              </tui-data-list>
            </button>
          </td>
        </tr>
      } @empty {
        <tr>
          <td tuiTd colspan="8">
            <app-placeholder icon="@tui.radio">
              {{ 'No access points yet' | i18n }}
            </app-placeholder>
          </td>
        </tr>
      }
    </tbody>
  `,
  hostDirectives: [TuiTableDirective],
  host: { class: 'g-table' },
  imports: [
    TuiTable,
    TuiBadge,
    TuiButton,
    TuiLink,
    TuiChevron,
    TuiButtonSelect,
    TuiDataList,
    TuiDropdown,
    FormsModule,
    Placeholder,
    i18nPipe,
  ],
})
export class AccessPointsTable {
  protected readonly service = inject(AccessPointsService)
  private readonly dialogs = inject(TuiResponsiveDialogService)
  private readonly i18n = inject(i18nPipe)

  readonly accessPoints = input<AccessPoint[]>([])

  radios(item: AccessPoint): { name: string; text: string }[] {
    return (item.inventory?.radios ?? []).map(r => ({
      name: r.name,
      text: r.bands.map(b => BAND[b as keyof typeof BAND] ?? b).join(', '),
    }))
  }

  accessPorts(item: AccessPoint): string[] {
    return (item.inventory?.ports ?? []).filter(p => !p.uplink).map(p => p.name)
  }

  portLabel(item: AccessPoint, port: string): string {
    const vlan = item.ports[port]
    if (vlan === null || vlan === undefined) return this.i18n.transform('Off')
    return (
      this.service.profiles().find(p => p.vlan_tag === vlan)?.fullname ??
      `VLAN ${vlan}`
    )
  }

  wifiByProfile(item: AccessPoint): { name: string; count: number }[] {
    const counts = new Map<number, number>()
    for (const c of item.clients) {
      if (c.via.startsWith('Wi-Fi') && c.vlan !== null) {
        counts.set(c.vlan, (counts.get(c.vlan) ?? 0) + 1)
      }
    }
    return [...counts].map(([vlan, count]) => ({
      name:
        this.service.profiles().find(p => p.vlan_tag === vlan)?.fullname ??
        `VLAN ${vlan}`,
      count,
    }))
  }

  onPortChange(item: AccessPoint, port: string, vlan: number | null) {
    if ((item.ports[port] ?? null) === vlan) return
    this.service.setPorts(item.name, { ...item.ports, [port]: vlan })
  }

  remove(item: AccessPoint) {
    this.dialogs
      .open<boolean>(TUI_CONFIRM, {
        label: this.i18n.transform('Remove Access Point'),
        data: {
          content: this.i18n.transform(
            'It stops serving its devices and waits to be adopted again.',
          ),
          yes: this.i18n.transform('Remove'),
          no: this.i18n.transform('Cancel'),
        },
      })
      .pipe(filter(Boolean))
      .subscribe(() => this.service.remove(item.name))
  }
}
