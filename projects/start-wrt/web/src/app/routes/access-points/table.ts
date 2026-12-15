import { DatePipe } from '@angular/common'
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
import { i18nKey } from 'src/app/i18n/i18n.providers'
import { AccessPoint, ApUpdateStage } from 'src/app/services/api/api.service'

import { AccessPointsService } from './service'

const BAND = { '2g': '2.4 GHz', '5g': '5 GHz', '6g': '6 GHz' } as const

const STAGE = {
  downloading: 'Downloading',
  sending: 'Sending to the access point',
  installing: 'Installing',
  restarting: 'Restarting',
} as const satisfies Record<ApUpdateStage, i18nKey>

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
            <div class="g-secondary">{{ item.mgmtAddress }}</div>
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
            @if (item.generationApplied) {
              <div class="g-secondary">
                {{ 'Generation' | i18n }} {{ item.generationApplied }}
              </div>
            }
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
                    @if (update.stage === 'downloading') {
                      {{ 'Downloading' | i18n }} v{{ update.target }}...
                    } @else {
                      {{ 'Waiting to update' | i18n }}
                    }
                  }
                  @case ('updating') {
                    {{ 'Updating to' | i18n }} v{{ update.target }}...
                    @if (update.stage; as stage) {
                      <div>{{ STAGE[stage] | i18n }}</div>
                    }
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
            @for (row of clientsByProfile(item); track row.key) {
              <div class="g-secondary">
                @if (row.profile) {
                  {{ row.profile }}:
                }
                {{ row.count }} {{ row.via | i18n }}
              </div>
            }
            @if (!item.live && item.lastSeen) {
              <div class="g-secondary">
                {{ 'Last seen' | i18n }}
                {{ item.lastSeen * 1000 | date: 'short' }}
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
    DatePipe,
    i18nPipe,
  ],
})
export class AccessPointsTable {
  protected readonly STAGE = STAGE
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
    return this.profileName(vlan)
  }

  clientsByProfile(item: AccessPoint) {
    const rows = new Map<
      string,
      { key: string; profile: string | null; via: i18nKey; count: number }
    >()
    for (const c of item.clients) {
      const via = c.via.startsWith('Wi-Fi') ? 'on Wi-Fi' : 'on Ethernet'
      const key = `${c.vlan} ${via}`
      const row = rows.get(key) ?? {
        key,
        profile: c.vlan === null ? null : this.profileName(c.vlan),
        via,
        count: 0,
      }
      row.count++
      rows.set(key, row)
    }
    return [...rows.values()]
  }

  private profileName(vlan: number): string {
    return (
      this.service.profiles().find(p => p.vlan_tag === vlan)?.fullname ??
      `VLAN ${vlan}`
    )
  }

  onPortChange(item: AccessPoint, port: string, vlan: number | null) {
    if ((item.ports[port] ?? null) === vlan) return
    this.service.setPort(item.name, port, vlan)
  }

  remove(item: AccessPoint) {
    this.dialogs
      .open<boolean>(TUI_CONFIRM, {
        label: this.i18n.transform('Remove Access Point'),
        data: {
          content: this.i18n.transform(
            'It stops serving its devices and waits to be adopted again with the same adoption code, or its sticker Wi-Fi password. If you no longer have the code, factory reset it to show a new one on its setup page. A factory reset is also the only way to use it as a main router.',
          ),
          yes: this.i18n.transform('Remove'),
          no: this.i18n.transform('Cancel'),
        },
      })
      .pipe(filter(Boolean))
      .subscribe(() => this.service.remove(item.name))
  }
}
