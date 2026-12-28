import { Component, computed, effect, inject } from '@angular/core'
import { toSignal } from '@angular/core/rxjs-interop'
import { NonNullableFormBuilder, ReactiveFormsModule } from '@angular/forms'
import { TuiResponsiveDialogService } from '@taiga-ui/addon-mobile'
import { tuiMarkControlAsTouchedAndValidate } from '@taiga-ui/cdk'
import { TuiDataList, TuiTextfield, TuiTitle } from '@taiga-ui/core'
import { TuiChevron, TuiSelect } from '@taiga-ui/kit'
import { TuiHeader } from '@taiga-ui/layout'
import { DnsFields } from 'src/app/components/dns-fields'
import { Footer } from 'src/app/components/footer'
import { Form } from 'src/app/components/form'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import { provideTranslatedValidationErrors } from 'src/app/i18n/validation-errors'
import { OutboundService } from 'src/app/routes/outbound/service'
import { ApiService, SystemOutbound } from 'src/app/services/api/api.service'
import { confirmVpnExposedPort } from 'src/app/services/vpn-exposed-port'
import {
  DNS_VALIDATION_ERRORS,
  dnsServersToForm,
  formToDnsServers,
  getDnsForm,
  updateDnsValidators,
} from 'src/app/utils/dns-form'
import { gatewayLabel, WAN } from 'src/app/utils/gateway'
import { publishedPortsOf } from 'src/app/utils/published-ports-of'
import { CustomValidators } from 'src/app/utils/validators'
import { OutboundTrafficService } from './service'

@Component({
  template: `
    <header tuiHeader>
      <hgroup tuiTitle>
        <h2>{{ 'Outbound Traffic' | i18n }}</h2>
        <p tuiSubtitle>
          {{
            'How the router reaches the Internet for its own traffic, such as update checks. Profiles set to use the system gateway follow it.'
              | i18n
          }}
        </p>
      </hgroup>
    </header>
    <form
      [formGroup]="form"
      [formLoading]="!service.data() || !vpns.data()"
      (reset.prevent)="reset(service.data())"
      (ngSubmit)="save()"
    >
      <section>
        <div>
          <tui-textfield
            tuiChevron
            [stringify]="stringify"
            [tuiTextfieldCleaner]="false"
          >
            <label tuiLabel>{{ 'Gateway' | i18n }}</label>
            <input tuiSelect formControlName="gateway" />
            <tui-data-list *tuiDropdown>
              @for (gateway of gateways(); track gateway) {
                <button tuiOption [value]="gateway">
                  {{ stringify(gateway) }}
                </button>
              }
            </tui-data-list>
          </tui-textfield>
          <small class="g-secondary">
            {{
              (gateway() === wan
                ? 'WAN is your regular Internet connection.'
                : 'If this VPN goes down, this traffic stops instead of using your WAN. Time sync always uses the WAN.'
              ) | i18n
            }}
          </small>
        </div>
      </section>
      <header tuiHeader="h6">
        <hgroup tuiTitle>
          <h3>{{ 'DNS' | i18n }}</h3>
          <p tuiSubtitle>
            {{ 'Used for the router’s own lookups only.' | i18n }}
          </p>
        </hgroup>
      </header>
      <div [dnsFields]="labels" [mode]="mode()"></div>
      @if (service.data() && vpns.data()) {
        <footer appFooter></footer>
      }
    </form>
  `,
  host: { class: 'g-page' },
  imports: [
    ReactiveFormsModule,
    TuiChevron,
    TuiDataList,
    TuiHeader,
    TuiSelect,
    TuiTextfield,
    TuiTitle,
    DnsFields,
    Footer,
    Form,
    i18nPipe,
  ],
  providers: [
    OutboundTrafficService,
    OutboundService,
    provideTranslatedValidationErrors(DNS_VALIDATION_ERRORS),
  ],
})
export default class OutboundTraffic {
  private readonly api = inject(ApiService)
  private readonly dialogs = inject(TuiResponsiveDialogService)
  private readonly builder = inject(NonNullableFormBuilder)
  private readonly i18n = inject(i18nPipe)
  private readonly dns = [CustomValidators.ipv4()]

  protected readonly service = inject(OutboundTrafficService)
  protected readonly vpns = inject(OutboundService)
  protected readonly wan = WAN
  protected readonly labels = { isp: 'Use gateway DNS', custom: 'Static' }
  protected readonly form = this.builder.group({
    gateway: WAN,
    ...getDnsForm(this.builder, this.dns).controls,
  })

  protected readonly gateway = toSignal(
    this.form.controls.gateway.valueChanges,
    { initialValue: WAN },
  )
  protected readonly mode = toSignal(this.form.controls.mode.valueChanges, {
    initialValue: this.form.controls.mode.value,
  })

  protected readonly gateways = computed(() => [
    WAN,
    ...(this.vpns.data() ?? []).filter(v => v.enabled).map(v => v.id),
  ])

  protected readonly stringify = (gateway: string): string =>
    gatewayLabel(gateway, this.vpns.data() ?? [], this.i18n)

  constructor() {
    effect(() => {
      const data = this.service.data()
      if (this.form.pristine) this.reset(data)
    })
    effect(() => updateDnsValidators(this.form, this.mode(), this.dns))
  }

  protected reset(data?: SystemOutbound): void {
    if (!data) return
    this.form.reset({
      gateway: data.gateway,
      mode: data.dns.length ? 'custom' : 'isp',
      ...dnsServersToForm(data.dns),
    })
  }

  protected async save(): Promise<void> {
    if (this.form.invalid) {
      tuiMarkControlAsTouchedAndValidate(this.form)
      return
    }
    const { gateway, ...dns } = this.form.getRawValue()
    if (!(await this.confirmExposure(gateway))) return
    const saved = await this.service.save({
      gateway,
      dns: dns.mode === 'custom' ? formToDnsServers(dns) : [],
    })
    if (saved) this.form.markAsPristine()
  }

  private async confirmExposure(gateway: string): Promise<boolean> {
    if (gateway === WAN || gateway === this.service.data()?.gateway) return true
    const exposed = await this.followersWithPorts().catch(() => [])
    return confirmVpnExposedPort(this.dialogs, this.i18n, {
      profile: exposed.map(({ fullname }) => fullname).join(', '),
      vpn: this.stringify(gateway),
      labels: exposed.flatMap(({ labels }) => labels),
    })
  }

  private async followersWithPorts() {
    const [ids, devices, ports] = await Promise.all([
      this.api.profilesList(),
      this.api.devicesList(),
      this.api.publishedPortsList(),
    ])
    const profiles = await Promise.all(ids.map(id => this.api.profileGet(id)))
    return profiles
      .filter(p => p.outbound === null)
      .map(p => ({
        fullname: p.fullname,
        labels: publishedPortsOf(p, profiles, devices, ports),
      }))
      .filter(({ labels }) => labels.length)
  }
}
