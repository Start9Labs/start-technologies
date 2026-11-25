import { inject, Injectable } from '@angular/core'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import { ApiService, WanDnsResponse } from 'src/app/services/api/api.service'
import { FormService } from 'src/app/services/form.service'

@Injectable()
export class DnsService extends FormService<WanDnsResponse> {
  private readonly api = inject(ApiService)
  private readonly i18n = inject(i18nPipe)

  load(): Promise<WanDnsResponse> {
    return this.api.wanDnsGet()
  }

  async store(data: WanDnsResponse): Promise<void> {
    await this.api.wanDnsSet(data)
  }

  override async save(data: WanDnsResponse): Promise<boolean> {
    return this.actions.run(() => this.store(data), {
      loading: this.i18n.transform('Applying WAN settings...'),
      success: this.i18n.transform('WAN settings applied'),
      restart: true,
    })
  }
}
