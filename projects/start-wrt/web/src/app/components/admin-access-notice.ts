import { Component, inject } from '@angular/core'
import { RouterLink } from '@angular/router'
import { TuiLink, TuiNotification, TuiTitle } from '@taiga-ui/core'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import { SystemService } from 'src/app/services/system.service'

@Component({
  selector: 'app-admin-access-notice',
  template: `
    @if (system.info()?.awaitsAdmin) {
      <div tuiNotification appearance="warning">
        <div tuiTitle>
          {{
            'No Wi-Fi password or Ethernet port is assigned to the Admin profile, so every device on your network can open this interface.'
              | i18n
          }}
          <div tuiSubtitle>
            {{
              'Add an Admin Wi-Fi password or assign an Ethernet port to Admin. From then on, only Admin devices can manage the router.'
                | i18n
            }}
          </div>
          <div tuiSubtitle>
            <a tuiLink routerLink="/wifi/passwords">{{ 'Wi-Fi' | i18n }}</a>
            ·
            <a tuiLink routerLink="/ethernet">{{ 'Ethernet' | i18n }}</a>
          </div>
        </div>
      </div>
    }
  `,
  styles: `
    [tuiNotification] {
      margin: 1rem 1.5rem 0;
    }
  `,
  imports: [RouterLink, TuiLink, TuiNotification, TuiTitle, i18nPipe],
})
export class AdminAccessNotice {
  protected readonly system = inject(SystemService)
}
