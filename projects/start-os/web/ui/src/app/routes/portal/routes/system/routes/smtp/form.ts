import { inject, Injectable } from '@angular/core'
import { i18nPipe, TaskService } from '@start9labs/shared'
import { inputSpec, ISB, IST, T } from '@start9labs/start-core'

import { FormComponent } from 'src/app/routes/portal/components/form.component'
import { ApiService } from 'src/app/services/api/embassy-api.service'
import { FormDialogService } from 'src/app/services/form-dialog.service'
import { configBuilderToSpec } from 'src/app/utils/configBuilderToSpec'

const PROVIDER_HOSTS: Record<string, string> = {
  'smtp.forwardemail.net': 'forwardemail',
  'smtp.gmail.com': 'gmail',
  'smtp.mailgun.org': 'mailgun',
  'smtp.protonmail.ch': 'protonmail',
  'smtp.sendgrid.net': 'sendgrid',
}

const providerOf = ({ provider, host }: T.SmtpServer) =>
  provider ||
  PROVIDER_HOSTS[host] ||
  (host.endsWith('.amazonaws.com') ? 'ses' : 'other')

@Injectable({ providedIn: 'root' })
export class SmtpServerForm {
  private readonly api = inject(ApiService)
  private readonly tasks = inject(TaskService)
  private readonly formDialog = inject(FormDialogService)
  private readonly i18n = inject(i18nPipe)

  private readonly spec = ISB.InputSpec.of({
    name: ISB.Value.text({
      name: this.i18n.transform('Label'),
      description: this.i18n.transform(
        'A label to easily identify this server. Defaults to its host.',
      ),
      required: false,
      default: null,
    }),
    provider: ISB.Value.union({
      name: this.i18n.transform('Provider'),
      default: 'gmail',
      variants: inputSpec.constants.smtpProviderVariants,
    }),
  })

  /** Adds a server; resolves to its id, or `null` when cancelled. */
  async add(): Promise<string | null> {
    let id: string | null = null
    await this.open('Add SMTP server', undefined, async value => {
      id = await this.api.rpc.smtp.add({
        name: value.name || '',
        ...this.server(value),
      })
    })
    return id
  }

  async edit(id: string, server: T.SmtpServer) {
    await this.open(
      'Edit SMTP server',
      {
        name: server.name,
        provider: {
          selection: providerOf(server),
          value: {
            host: server.host,
            security: {
              selection: server.security,
              value: { port: String(server.port) },
            },
            from: server.from,
            username: server.username,
            password: null,
          },
        },
      },
      async value => {
        const { password, ...rest } = this.server(value)
        await this.api.rpc.smtp.update({ id, ...rest, password })
        if (value.name && value.name !== server.name) {
          await this.api.rpc.smtp.rename({ id, name: value.name })
        }
      },
    )
  }

  private async formSpec() {
    const spec = await configBuilderToSpec(this.spec)
    const provider = spec['provider'] as IST.ValueSpecUnion
    for (const { spec: fields } of Object.values(provider.variants)) {
      Object.assign(fields['from']!, {
        name: this.i18n.transform('Default from'),
        description: this.i18n.transform(
          'Services send from this address unless they set their own.',
        ),
      })
    }
    return spec
  }

  private server({ provider }: typeof this.spec._TYPE) {
    const { security, password, ...rest } = provider.value
    return {
      ...rest,
      password: password || null,
      security: security.selection,
      port: Number(security.value.port),
      provider: provider.selection === 'other' ? null : provider.selection,
    }
  }

  private open(
    label: 'Add SMTP server' | 'Edit SMTP server',
    value: object | undefined,
    save: (value: typeof this.spec._TYPE) => Promise<void>,
  ) {
    return new Promise<void>(async resolve => {
      this.formDialog
        .open(FormComponent, {
          label,
          data: {
            spec: await this.formSpec(),
            value,
            note: value
              ? {
                  text: this.i18n.transform(
                    'Leave the password empty to keep it.',
                  ),
                }
              : undefined,
            buttons: [
              {
                text: this.i18n.transform('Save'),
                handler: async (input: typeof this.spec._TYPE) =>
                  this.tasks.run(() => save(input), 'Saving'),
              },
            ],
          },
        })
        .subscribe({ complete: resolve })
    })
  }
}
