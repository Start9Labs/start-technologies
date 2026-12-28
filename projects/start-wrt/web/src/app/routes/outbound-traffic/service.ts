import { inject, Injectable } from '@angular/core'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import { ApiService, SystemOutbound } from 'src/app/services/api/api.service'
import { FormService } from 'src/app/services/form.service'

@Injectable()
export class OutboundTrafficService extends FormService<SystemOutbound> {
  private readonly api = inject(ApiService)
  private readonly i18n = inject(i18nPipe)

  load(): Promise<SystemOutbound> {
    return this.api.outboundGet()
  }

  async store(data: SystemOutbound): Promise<void> {
    await this.api.outboundSet(data)
  }

  override save(data: SystemOutbound): Promise<boolean> {
    return this.actions.run(
      async () => {
        await this.store(data)
        await this.refreshAndWait()
      },
      {
        loading: this.i18n.transform('Applying outbound settings...'),
        success: this.i18n.transform('Outbound settings applied'),
        restart: true,
      },
    )
  }
}
