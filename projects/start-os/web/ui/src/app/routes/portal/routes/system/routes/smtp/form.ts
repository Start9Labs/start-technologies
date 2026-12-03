import { inject, Service } from '@angular/core'
import { i18nPipe, TaskService } from '@start9labs/shared'
import { inputSpec, ISB, IST, T } from '@start9labs/start-core'
import { toSignal } from '@angular/core/rxjs-interop'
import { firstValueFrom, from, map } from 'rxjs'

import { FormComponent } from 'src/app/routes/portal/components/form.component'
import { ApiService } from 'src/app/services/api/embassy-api.service'
import { FormDialogService } from 'src/app/services/form-dialog.service'
import { configBuilderToSpec } from 'src/app/utils/configBuilderToSpec'

/** The preset, and region where it has them, a host belongs to; anything else is "other". */
function presetFor(
  host: string,
  variants: IST.ValueSpecUnion['variants'],
): { preset: string; region?: string } {
  const normalized = host.trim().toLowerCase()
  const fixes = (spec: IST.InputSpec) => {
    const field = spec['host']
    return field?.type === 'text' && field.default === normalized
  }
  for (const [preset, { spec }] of Object.entries(variants)) {
    if (fixes(spec)) return { preset }
    const regions = spec['region']
    if (regions?.type !== 'union') continue
    const region = Object.entries(regions.variants).find(([, v]) =>
      fixes(v.spec),
    )
    if (region) return { preset, region: region[0] }
  }
  return { preset: 'other' }
}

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
      variants: inputSpec.constants.systemSmtpProviderVariants,
    }),
  })

  private readonly providers = toSignal(
    from(this.formSpec()).pipe(
      map(spec => (spec['provider'] as IST.ValueSpecUnion).variants),
    ),
    { initialValue: {} as IST.ValueSpecUnion['variants'] },
  )

  /** The display name of the preset the server's host belongs to. */
  providerName({ host }: T.SmtpServer) {
    return this.providers()[presetFor(host, this.providers()).preset]?.name
  }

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

  private formSpec() {
    return configBuilderToSpec(this.spec)
  }

  private server({ provider: { value } }: typeof this.spec._TYPE) {
    return {
      host: 'region' in value ? value.region.value.host : value.host,
      username: value.username,
      password: value.password || null,
      security: value.security.selection,
      port: Number(value.security.value.port),
    }
  }

  private async open(
    label: 'Add SMTP server' | 'Edit SMTP server',
    server: T.SmtpServer | undefined,
    save: (value: typeof this.spec._TYPE) => Promise<void>,
  ) {
    const spec = await this.formSpec()
    const { variants } = spec['provider'] as IST.ValueSpecUnion
    const preset = server && presetFor(server.host, variants)
    const value = server && {
      name: server.name,
      provider: {
        selection: preset!.preset,
        value: {
          ...(preset!.region
            ? {
                region: {
                  selection: preset!.region,
                  value: { host: server.host },
                },
              }
            : { host: server.host }),
          security: {
            selection: server.security,
            value: { port: String(server.port) },
          },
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
