import { inject, Service } from '@angular/core'
import { i18nPipe, TaskService } from '@start9labs/shared'
import { inputSpec, ISB, IST, T } from '@start9labs/start-core'
import { firstValueFrom } from 'rxjs'

import { FormComponent } from 'src/app/routes/portal/components/form.component'
import { ApiService } from 'src/app/services/api/embassy-api.service'
import { FormDialogService } from 'src/app/services/form-dialog.service'
import { configBuilderToSpec } from 'src/app/utils/configBuilderToSpec'

@Service()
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
    await this.open('Edit SMTP server', server, async value => {
      await this.api.rpc.smtp.update({ id, ...this.server(value) })
      if (value.name && value.name !== server.name) {
        await this.api.rpc.smtp.rename({ id, name: value.name })
      }
    })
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

  private async open(
    label: 'Add SMTP server' | 'Edit SMTP server',
    server: T.SmtpServer | undefined,
    save: (value: typeof this.spec._TYPE) => Promise<void>,
  ) {
    const spec = await this.formSpec()
    const { variants } = spec['provider'] as IST.ValueSpecUnion
    const value = server && {
      name: server.name,
      provider: {
        selection:
          server.provider && Object.hasOwn(variants, server.provider)
            ? server.provider
            : 'other',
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
    }
    await firstValueFrom(
      this.formDialog.open(FormComponent, {
        label,
        data: {
          spec,
          value,
          note: server
            ? {
                text: this.i18n.transform(
                  'Leave the password empty to keep it.',
                ),
              }
            : undefined,
          buttons: [
            {
              text: this.i18n.transform('Save'),
              handler: (input: typeof this.spec._TYPE) =>
                this.tasks.run(() => save(input), 'Saving'),
            },
          ],
        },
      }),
      { defaultValue: undefined },
    )
  }
}
