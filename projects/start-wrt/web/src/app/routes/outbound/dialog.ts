import { Component, computed, effect, inject, signal } from '@angular/core'
import { takeUntilDestroyed, toSignal } from '@angular/core/rxjs-interop'
import { NonNullableFormBuilder, ReactiveFormsModule } from '@angular/forms'
import { TuiAnimated } from '@taiga-ui/cdk'
import {
  TuiButton,
  TuiDialogContext,
  TuiError,
  TuiInput,
  TuiNotification,
  TuiTextfield,
  tuiTextfieldOptionsProvider,
  TuiTitle,
} from '@taiga-ui/core'
import {
  fill,
  provideTranslatedValidationErrors,
} from 'src/app/i18n/validation-errors'
import {
  TuiChevron,
  TuiDataListWrapper,
  TuiFiles,
  TuiSelect,
  TuiTextarea,
} from '@taiga-ui/kit'
import { TuiForm } from '@taiga-ui/layout'
import { injectContext, PolymorpheusComponent } from '@taiga-ui/polymorpheus'
import { filter, map, startWith, switchMap } from 'rxjs'
import { provideHelp } from 'src/app/help/help'
import { ModalHelp } from 'src/app/help/modal-help'
import { DnsList } from 'src/app/components/dns-list'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import {
  fillDnsList,
  plainServers,
  toDnsList,
  tunnelDefault,
  tunnelList,
} from 'src/app/utils/dns'
import {
  AddClientDialogData,
  allTraffic,
  configAllowedIps,
  configDnsServers,
  configHasIpv4,
  configHasIpv6,
  fileExtensionValidator,
  getAddOutboundVpnForm,
  OUTBOUND_VALIDATION_ERRORS,
  restrictsTraffic,
  withAllowedIps,
} from './utils'

@Component({
  template: `
    <form
      tuiForm="m"
      [style.margin-top.rem]="1"
      [formGroup]="form"
      (submit.prevent)="save()"
    >
      <tui-textfield>
        <label tuiLabel>{{ 'Label' | i18n }}</label>
        <input
          tuiInput
          [placeholder]="'e.g. Mullvad Sweden' | i18n"
          formControlName="label"
        />
      </tui-textfield>
      <tui-error formControlName="label" />
      @if (!config().trim()) {
        <label tuiInputFiles class="g-action" [style.min-block-size.rem]="6">
          <input tuiInputFiles accept=".conf" [formControl]="file" />
          <ng-template>
            <div>
              {{ 'Drop WireGuard' | i18n }}
              <b>.conf</b>
              {{ 'file here' | i18n }}
              <div>{{ 'or click to browse' | i18n }}</div>
            </div>
          </ng-template>
        </label>
      }
      <tui-error [formControl]="file" />
      <tui-textfield>
        <label tuiLabel>{{ 'WireGuard config' | i18n }}</label>
        <textarea
          tuiTextarea
          formControlName="config"
          spellcheck="false"
          autocomplete="off"
          [placeholder]="placeholder"
          [minRows]="4"
          [maxRows]="16"
        ></textarea>
      </tui-textfield>
      <tui-error formControlName="config" />
      @if (restricted()) {
        <div tuiNotification appearance="warning" tuiAnimated>
          <div tuiTitle>
            {{ restrictedTitle() }}
            <div tuiSubtitle>
              {{
                "Profiles routed through this VPN can't reach the rest of the internet."
                  | i18n
              }}
            </div>
          </div>
          <button
            tuiButton
            type="button"
            size="s"
            appearance="secondary"
            (click)="allowAll()"
          >
            {{ 'Route all traffic through this VPN' | i18n }}
          </button>
        </div>
      }
      <tui-textfield tuiChevron [stringify]="stringifyTarget">
        <label tuiLabel>{{ 'Connects via' | i18n }}</label>
        <input tuiSelect formControlName="target" />
        <tui-data-list-wrapper *tuiDropdown [items]="context.data.targets" />
      </tui-textfield>
      <fieldset>
        <legend>{{ 'DNS' | i18n }}</legend>
        <app-dns-list
          [form]="form.controls.dns"
          [whenEmpty]="tunnelDefault(ipv4())"
        />
      </fieldset>
      <footer>
        <button
          tuiButton
          type="button"
          appearance="flat"
          (click)="context.$implicit.complete()"
        >
          {{ 'Cancel' | i18n }}
        </button>
        <button tuiButton [disabled]="!dnsValid()">
          {{ 'Add VPN' | i18n }}
        </button>
      </footer>
    </form>
  `,
  hostDirectives: [ModalHelp],
  providers: [
    provideHelp('/outbound/dialog'),
    tuiTextfieldOptionsProvider({ cleaner: signal(false) }),
    provideTranslatedValidationErrors(OUTBOUND_VALIDATION_ERRORS),
  ],
  imports: [
    TuiForm,
    TuiTextfield,
    TuiError,
    ReactiveFormsModule,
    TuiFiles,
    TuiTextarea,
    TuiNotification,
    TuiTitle,
    TuiAnimated,
    TuiSelect,
    TuiDataListWrapper,
    TuiChevron,
    TuiButton,
    TuiInput,
    DnsList,
    i18nPipe,
  ],
})
class AddClient {
  private readonly i18n = inject(i18nPipe)
  protected readonly context =
    injectContext<TuiDialogContext<any, AddClientDialogData>>()
  private readonly builder = inject(NonNullableFormBuilder)
  protected readonly form = getAddOutboundVpnForm(
    this.builder,
    this.context.data.existingLabels,
  )
  protected readonly tunnelDefault = tunnelDefault
  protected readonly dnsValid = toSignal(
    this.form.controls.dns.statusChanges.pipe(map(s => s !== 'INVALID')),
    { initialValue: true },
  )

  protected readonly file = this.builder.control<File | null>(
    null,
    fileExtensionValidator(['conf']),
  )
  protected readonly placeholder =
    '[Interface]\nPrivateKey = …\nAddress = …\n\n[Peer]\nPublicKey = …\nAllowedIPs = 0.0.0.0/0, ::/0\nEndpoint = …'

  protected readonly config = toSignal(
    this.form.controls.config.valueChanges.pipe(
      startWith(this.form.controls.config.value),
    ),
    { requireSync: true },
  )

  protected readonly ipv4 = computed(
    () => !this.config() || configHasIpv4(this.config()),
  )
  private readonly ipv6 = computed(() => configHasIpv6(this.config()))
  private readonly allowedIps = computed(() => configAllowedIps(this.config()))
  protected readonly restricted = computed(
    () =>
      restrictsTraffic(this.allowedIps(), this.ipv4(), this.ipv6()) &&
      this.form.controls.config.valid,
  )
  protected readonly restrictedTitle = computed(() =>
    fill(this.i18n.transform('This VPN carries only {ranges}'), {
      ranges: this.allowedIps().join(', ') || '—',
    }),
  )
  /** The servers that the config's `DNS =` line names, as a key that changes only with them. */
  private readonly dnsSeed = computed(() =>
    JSON.stringify([configDnsServers(this.config()), this.ipv4()]),
  )

  // Translates the 'Internet' option; user VPN labels pass through unchanged.
  protected readonly stringifyTarget = (v: string): string =>
    this.i18n.transform(v)

  constructor() {
    effect(() => {
      const [servers, ipv4] = JSON.parse(this.dnsSeed()) as [string[], boolean]
      fillDnsList(
        this.builder,
        this.form.controls.dns,
        tunnelList(plainServers(servers), ipv4),
        'custom',
      )
    })
    this.file.valueChanges
      .pipe(
        filter((file): file is File => !!file && this.file.valid),
        switchMap(file => file.text()),
        takeUntilDestroyed(),
      )
      .subscribe(text => {
        this.form.controls.config.setValue(text)
        this.form.controls.config.markAsTouched()
        this.file.reset()
      })
  }

  protected allowAll() {
    const control = this.form.controls.config
    control.setValue(
      withAllowedIps(control.value, allTraffic(this.ipv4(), this.ipv6())),
    )
  }

  protected save(): void {
    if (this.form.invalid) {
      this.form.markAllAsTouched()
      return
    }
    const { dns, ...value } = this.form.getRawValue()
    this.context.completeWith({ ...value, dns: toDnsList(dns) })
  }
}

export const ADD_CLIENT = new PolymorpheusComponent(AddClient)
