import { Component, effect, inject } from '@angular/core'
import { NonNullableFormBuilder, ReactiveFormsModule } from '@angular/forms'
import { tuiMarkControlAsTouchedAndValidate } from '@taiga-ui/cdk'
import { TuiTitle } from '@taiga-ui/core'
import { TuiHeader } from '@taiga-ui/layout'
import { DnsList } from 'src/app/components/dns-list'
import { Footer } from 'src/app/components/footer'
import { Form } from 'src/app/components/form'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import { WanDnsMode, WanDnsResponse } from 'src/app/services/api/api.service'
import { provideFormService } from 'src/app/services/form.service'
import { dnsListForm, fillDnsList, toDnsList } from 'src/app/utils/dns'
import { DnsService } from './service'
import { DNS_MODES } from './utils'

@Component({
  template: `
    <header tuiHeader="h6">
      <h2 tuiTitle>{{ 'Settings' | i18n }}</h2>
    </header>
    <form
      [formGroup]="form"
      [formLoading]="!service.data()"
      (reset.prevent)="fill(service.data())"
      (ngSubmit)="onSave()"
    >
      <app-dns-list [form]="form" [modes]="modes" />
      @if (service.data()) {
        <footer appFooter></footer>
      }
    </form>
  `,
  host: { class: 'g-page' },
  imports: [
    ReactiveFormsModule,
    TuiHeader,
    TuiTitle,
    DnsList,
    Footer,
    Form,
    i18nPipe,
  ],
  providers: [provideFormService(DnsService)],
})
export default class Dns {
  private readonly builder = inject(NonNullableFormBuilder)
  protected readonly service = inject(DnsService)
  protected readonly form = dnsListForm(this.builder, 'isp')
  protected readonly modes = DNS_MODES

  constructor() {
    effect(() => {
      const data = this.service.data()
      if (data && this.form.pristine) this.fill(data)
    })
  }

  protected fill(data?: WanDnsResponse) {
    if (!data) return
    fillDnsList(
      this.builder,
      this.form,
      { ...data, enabled: data.mode === 'custom' },
      'isp',
    )
  }

  async onSave() {
    if (this.form.invalid) {
      tuiMarkControlAsTouchedAndValidate(this.form)
      return
    }
    const { method, dnssec, servers } = toDnsList(this.form.getRawValue())
    const mode = this.form.controls.mode.value as WanDnsMode
    if (await this.service.save({ mode, method, dnssec, servers })) {
      this.form.markAsPristine()
    }
  }
}
