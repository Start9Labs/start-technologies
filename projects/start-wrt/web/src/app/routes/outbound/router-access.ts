import { Component, input } from '@angular/core'
import { toObservable, toSignal } from '@angular/core/rxjs-interop'
import { FormControl, ReactiveFormsModule } from '@angular/forms'
import { tuiControlValue } from '@taiga-ui/cdk'
import { TuiLabel, TuiNotification } from '@taiga-ui/core'
import { TuiSwitch } from '@taiga-ui/kit'
import { combineLatest, map, switchMap } from 'rxjs'

import { i18nPipe } from 'src/app/i18n/i18n.pipe'

@Component({
  selector: 'fieldset[vpnRouterAccess]',
  template: `
    <legend>{{ 'Router access' | i18n }}</legend>
    @let controls = vpnRouterAccess();
    <label tuiLabel>
      <input tuiSwitch type="checkbox" [formControl]="controls.admin_web" />
      {{ 'Allow access to the web interface' | i18n }}
    </label>
    <label tuiLabel>
      <input tuiSwitch type="checkbox" [formControl]="controls.admin_ssh" />
      {{ 'Allow SSH access' | i18n }}
    </label>
    @if (showWarning()) {
      <div tuiNotification size="s" appearance="warning">
        {{
          "Anyone this VPN's server lets through can reach these, including the server's operator. Allow them only on a VPN server you control, such as StartTunnel."
            | i18n
        }}
      </div>
    }
  `,
  imports: [
    ReactiveFormsModule,
    TuiLabel,
    TuiNotification,
    TuiSwitch,
    i18nPipe,
  ],
})
export class RouterAccess {
  public readonly vpnRouterAccess = input.required<{
    admin_web: FormControl<boolean>
    admin_ssh: FormControl<boolean>
  }>()

  protected readonly showWarning = toSignal(
    toObservable(this.vpnRouterAccess).pipe(
      switchMap(({ admin_web, admin_ssh }) =>
        combineLatest([
          tuiControlValue<boolean>(admin_web),
          tuiControlValue<boolean>(admin_ssh),
        ]),
      ),
      map(([web, ssh]) => web || ssh),
    ),
    { initialValue: false },
  )
}
