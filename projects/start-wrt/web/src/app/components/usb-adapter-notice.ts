import { Component, inject } from '@angular/core'
import { RouterLink } from '@angular/router'
import { TuiLink, TuiNotification, TuiTitle } from '@taiga-ui/core'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import { SystemService } from 'src/app/services/system.service'

@Component({
  selector: 'app-usb-adapter-notice',
  template: `
    @if (system.info()?.usbAdapterHeld) {
      <div tuiNotification appearance="warning">
        <div tuiTitle>
          {{
            'A USB Ethernet adapter has no network until you choose its Security Profile.'
              | i18n
          }}
          <div tuiSubtitle>
            <a tuiLink routerLink="/ethernet">
              {{ 'Choose a profile' | i18n }}
            </a>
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
export class UsbAdapterNotice {
  protected readonly system = inject(SystemService)
}
