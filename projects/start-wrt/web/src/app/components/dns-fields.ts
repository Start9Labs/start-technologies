import { Component, inject, input } from '@angular/core'
import { toSignal } from '@angular/core/rxjs-interop'
import {
  ControlContainer,
  FormGroupDirective,
  ReactiveFormsModule,
} from '@angular/forms'
import { TuiAnimated } from '@taiga-ui/cdk'
import {
  TuiError,
  TuiInput,
  TuiLabel,
  TuiRadio,
  TuiTextfield,
} from '@taiga-ui/core'
import { TuiSwitch } from '@taiga-ui/kit'
import { TuiElasticContainer, TuiForm } from '@taiga-ui/layout'
import { defer, map, startWith } from 'rxjs'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import { DNS_MODES, DnsMode } from 'src/app/utils/dns-form'

/** The controls of `getDnsForm`, inside the form that owns them. */
@Component({
  selector: '[dnsFields]',
  template: `
    <section>
      @for (mode of modes; track mode) {
        <label tuiLabel>
          <input type="radio" tuiRadio formControlName="mode" [value]="mode" />
          {{ dnsFields()[mode] | i18n
          }}{{ $first ? (' (Default)' | i18n) : '' }}
        </label>
      }
    </section>
    <tui-elastic-container>
      @if (custom()) {
        @for (label of ['Primary', 'Secondary', 'Tertiary']; track label) {
          <section tuiAnimated>
            <tui-textfield>
              <label tuiLabel>
                {{ label | i18n }}{{ $first ? '' : (' (optional)' | i18n) }}
              </label>
              <input tuiInput [formControlName]="'custom' + ($index + 1)" />
            </tui-textfield>
            <label tuiLabel>
              <input
                type="checkbox"
                tuiSwitch
                [formControlName]="'custom' + ($index + 1) + 'Tls'"
              />
              {{ 'Secure (DoH)' | i18n }}
            </label>
          </section>
          <tui-error [formControlName]="'custom' + ($index + 1)" />
        }
      }
    </tui-elastic-container>
  `,
  imports: [
    ReactiveFormsModule,
    TuiAnimated,
    TuiElasticContainer,
    TuiError,
    TuiInput,
    TuiLabel,
    TuiRadio,
    TuiSwitch,
    TuiTextfield,
    i18nPipe,
  ],
  viewProviders: [
    { provide: ControlContainer, useExisting: FormGroupDirective },
  ],
  hostDirectives: [TuiForm],
})
export class DnsFields {
  private readonly parent = inject(FormGroupDirective)

  /** Label of each mode. */
  public readonly dnsFields = input.required<Record<DnsMode, string>>()

  protected readonly modes = DNS_MODES
  protected readonly custom = toSignal(
    defer(() =>
      this.parent.form.valueChanges.pipe(startWith(this.parent.form.value)),
    ).pipe(map(({ mode }) => mode === 'custom')),
  )
}
