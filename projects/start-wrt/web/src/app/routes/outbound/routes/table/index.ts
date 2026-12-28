import { Component, inject } from '@angular/core'
import { FormsModule } from '@angular/forms'
import { RouterLink } from '@angular/router'
import { TuiResponsiveDialogService } from '@taiga-ui/addon-mobile'
import { TuiTable } from '@taiga-ui/addon-table'
import { TuiButton, TuiHint, TuiLink, TuiTitle } from '@taiga-ui/core'
import { TuiSkeleton, TuiSwitch } from '@taiga-ui/kit'
import { TuiHeader } from '@taiga-ui/layout'
import { Placeholder } from 'src/app/components/placeholder'
import { ADD_CLIENT } from 'src/app/routes/outbound/dialog'
import { OutboundService } from 'src/app/routes/outbound/service'
import { removalBlocker, vpnUsers } from 'src/app/routes/outbound/utils'
import { OutboundVpn } from 'src/app/services/api/api.service'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'

@Component({
  template: `
    <header tuiHeader>
      <hgroup tuiTitle>
        <h2>{{ 'Outbound VPNs' | i18n }}</h2>
      </hgroup>
      <aside tuiAccessories>
        @if (service.data()) {
          <button tuiButton iconStart="@tui.plus" (click)="add()">
            {{ 'Add' | i18n }}
          </button>
        }
      </aside>
    </header>
    <table tuiTable size="m" class="g-table" [tuiSkeleton]="!service.data()">
      <thead tuiThead>
        <tr>
          <th tuiTh [sorter]="'label' | tuiSorter">{{ 'Label' | i18n }}</th>
          <th tuiTh [sorter]="'target' | tuiSorter">
            {{ 'Connects via' | i18n }}
          </th>
          <th tuiTh>{{ 'Used by' | i18n }}</th>
          <th tuiTh [sorter]="'enabled' | tuiSorter">{{ 'Enable' | i18n }}</th>
        </tr>
      </thead>
      <tbody>
        @for (item of service.data() | tuiTableSort; track item.id) {
          <tr>
            <td tuiTd>
              <a tuiLink routerLink="vpn" [queryParams]="{ id: item.id }">
                <b>{{ item.label }}</b>
              </a>
            </td>
            <td tuiTd>{{ item.target }}</td>
            <td tuiTd>
              @if (users(item); as users) {
                <a
                  tuiLink
                  [routerLink]="
                    item.used_by_router ? '/outbound-traffic' : '/profiles'
                  "
                >
                  {{ users }}
                </a>
              } @else {
                -
              }
            </td>
            <td tuiTd>
              <input
                type="checkbox"
                tuiSwitch
                size="s"
                [showIcons]="false"
                [ngModel]="item.enabled"
                [disabled]="!!blocker(item)"
                [tuiHint]="blocker(item)"
                (click)="
                  $event.preventDefault();
                  service.setEnabled(item.id, !item.enabled)
                "
              />
            </td>
          </tr>
        } @empty {
          <tr>
            <td tuiTd colspan="4">
              <app-placeholder icon="@tui.hat-glasses">
                {{ 'No Outbound VPN Clients configured' | i18n }}
              </app-placeholder>
            </td>
          </tr>
        }
      </tbody>
    </table>
  `,
  styles: `
    :host {
      max-width: 50rem;
    }

    td:last-child {
      text-align: center;
    }
  `,
  host: { class: 'g-page' },
  imports: [
    RouterLink,
    FormsModule,
    TuiHeader,
    TuiTitle,
    TuiTable,
    TuiButton,
    TuiHint,
    TuiLink,
    TuiSkeleton,
    TuiSwitch,
    Placeholder,
    i18nPipe,
  ],
})
export default class OutboundTable {
  private readonly dialogs = inject(TuiResponsiveDialogService)
  private readonly i18n = inject(i18nPipe)
  protected readonly service = inject(OutboundService)

  protected blocker(item: OutboundVpn): string | null {
    return item.enabled
      ? removalBlocker(item, this.service.data() ?? [], this.i18n)
      : null
  }

  protected users(item: OutboundVpn): string {
    return vpnUsers(item, this.i18n).join(', ')
  }

  protected add() {
    const existing = this.service.data() ?? []
    const data = {
      // Only enabled VPNs are chainable — see getSafeTargets. existingLabels
      // stays unfiltered: a disabled VPN's label is still taken, and that list
      // drives duplicate-name validation.
      targets: [
        'Internet',
        ...existing.filter(v => v.enabled).map(v => v.label),
      ],
      existingLabels: existing.map(v => v.label),
    }

    this.dialogs
      .open<any>(ADD_CLIENT, {
        label: this.i18n.transform('Add Outbound VPN'),
        data,
      })
      .subscribe(async ({ label, target, config, dns }) => {
        await this.service.create({ label, target, config, dns })
      })
  }
}
