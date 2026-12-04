import { Component, computed, inject, input, viewChild } from '@angular/core'
import { toObservable, toSignal } from '@angular/core/rxjs-interop'
import {
  DocsLinkDirective,
  escapeHtml,
  i18nPipe,
  TaskService,
} from '@start9labs/shared'
import { ISB } from '@start9labs/start-core'
import { tuiControlValue } from '@taiga-ui/cdk'
import { TuiButton, TuiTitle } from '@taiga-ui/core'
import { TuiHeader } from '@taiga-ui/layout'
import { PatchDB } from 'patch-db-client'
import { combineLatest, distinctUntilChanged, map, of, switchMap } from 'rxjs'

import { FormComponent } from 'src/app/routes/portal/components/form.component'
import { FORM_LIVE_FOOTNOTE } from 'src/app/routes/portal/components/form/live-footnote'
import { senderAddress } from 'src/app/routes/portal/routes/system/routes/smtp/sender'
import { SMTP_LINK } from 'src/app/routes/portal/routes/system/system.const'
import { ApiService } from 'src/app/services/api/embassy-api.service'
import { DataModel } from 'src/app/services/patch-db/data-model'
import { configBuilderToSpec } from 'src/app/utils/configBuilderToSpec'
import { getManifest } from 'src/app/utils/get-package-data'

const NEW_SERVER_LINK = `~${SMTP_LINK.join('/')}`

@Component({
  template: `
    <section>
      <header tuiHeader="body-l">
        <h2 tuiTitle>{{ 'Email' | i18n }}</h2>
        <a
          tuiIconButton
          size="xs"
          docsLink
          path="/start-os/smtp.html"
          appearance="icon"
          iconStart="@tui.book-open-text"
        >
          {{ 'Documentation' | i18n }}
        </a>
      </header>
      @if (email(); as config) {
        @for (form of [config]; track form.assignmentKey) {
          <app-form
            [spec]="form.spec"
            [value]="form.value"
            [buttons]="form.buttons"
          ></app-form>
        }
      }
    </section>
  `,
  styles: `
    section {
      max-inline-size: 24rem;
    }

    header {
      margin-block-end: 1rem;
    }
  `,
  host: { class: 'g-subpage' },
  providers: [
    {
      provide: FORM_LIVE_FOOTNOTE,
      useFactory: () => {
        const page = inject(ServiceEmail)
        return (path: readonly string[]) =>
          path.join('.') === 'smtp.value.name' ? page.previewText() : null
      },
    },
  ],
  imports: [
    DocsLinkDirective,
    i18nPipe,
    TuiButton,
    TuiHeader,
    TuiTitle,
    FormComponent,
  ],
})
export default class ServiceEmail {
  private readonly api = inject(ApiService)
  private readonly tasks = inject(TaskService)
  private readonly i18n = inject(i18nPipe)
  private readonly patch = inject<PatchDB<DataModel>>(PatchDB)

  public readonly pkgId = input.required<string>()

  private readonly appForm = viewChild(FormComponent)
  private readonly previewAddress = toSignal(
    toObservable(this.appForm).pipe(
      switchMap(form =>
        form
          ? tuiControlValue(form.form).pipe(map(value => this.address(value)))
          : of(null),
      ),
    ),
    { initialValue: null },
  )
  readonly previewText = computed(() => {
    const address = this.previewAddress()
    return (
      address &&
      `${this.i18n.transform('Recipients see')} <b>${escapeHtml(address)}</b>`
    )
  })

  protected readonly email = toSignal(
    toObservable(this.pkgId).pipe(
      switchMap(pkgId =>
        combineLatest([
          this.patch.watch$('smtpServers'),
          this.patch.watch$('packageData', pkgId),
        ]).pipe(
          map(([servers, pkg]) => {
            const assigned = Object.entries(servers).find(
              ([, server]) => server.assignments[pkgId],
            )
            return {
              pkgId,
              title: pkg ? getManifest(pkg).title : '',
              options: this.serverOptions(servers),
              id: assigned?.[0] ?? null,
              from: assigned?.[1].assignments[pkgId]?.from ?? null,
            }
          }),
        ),
      ),
      distinctUntilChanged((a, b) => JSON.stringify(a) === JSON.stringify(b)),
      switchMap(async ({ pkgId, title, options, id, from }) => {
        const spec = this.spec(options, title)
        return {
          assignmentKey: JSON.stringify([pkgId, id, from]),
          spec: await configBuilderToSpec(spec),
          value: {
            smtp: id
              ? {
                  selection: 'enabled' as const,
                  value: {
                    server: id,
                    domain: from?.domain ?? '',
                    account: from?.account ?? '',
                    name: from?.name ?? '',
                  },
                }
              : { selection: 'disabled' as const, value: {} },
          },
          buttons: [
            {
              text: this.i18n.transform('Save'),
              handler: (input: typeof spec._TYPE) =>
                this.tasks.run(() => this.save(pkgId, input), 'Saving'),
            },
          ],
        }
      }),
    ),
  )

  private serverOptions(servers: DataModel['smtpServers']) {
    return {
      ...Object.fromEntries(
        Object.entries(servers).map(([id, { name }]) => [id, name]),
      ),
      [NEW_SERVER_LINK]: this.i18n.transform('New SMTP server'),
    }
  }

  private spec(values: Record<string, string>, title: string) {
    return ISB.InputSpec.of({
      smtp: ISB.Value.union({
        name: this.i18n.transform('SMTP'),
        default: 'disabled',
        variants: ISB.Variants.of({
          disabled: {
            name: this.i18n.transform('Disabled'),
            spec: ISB.InputSpec.of({}),
          },
          enabled: {
            name: this.i18n.transform('Enabled'),
            spec: ISB.InputSpec.of({
              server: ISB.Value.select({
                name: this.i18n.transform('SMTP server'),
                default: null,
                values,
              }),
              domain: ISB.Value.text({
                name: this.i18n.transform('From domain'),
                description: this.i18n.transform(
                  'The part of the address after the @, such as `example.com` in `no-reply@example.com`. Your SMTP provider must allow sending from it.',
                ),
                required: true,
                default: null,
                placeholder: 'example.com',
              }),
              account: ISB.Value.text({
                name: this.i18n.transform('From account'),
                description: this.i18n.transform(
                  'The part of the address before the @, such as `no-reply` in `no-reply@example.com`.',
                ),
                required: true,
                default: null,
                placeholder: 'no-reply',
              }),
              name: ISB.Value.text({
                name: this.i18n.transform('From name'),
                description: this.i18n.transform(
                  'Optional. The name recipients see beside the address, such as the name of this service.',
                ),
                required: false,
                default: null,
                placeholder: title,
              }),
            }),
          },
        }),
      }),
    })
  }

  private address(value: unknown) {
    const { smtp } = value as Partial<ReturnType<ServiceEmail['spec']>['_TYPE']>
    if (smtp?.selection !== 'enabled') return null
    const { account, domain, name } = smtp.value
    const trimmedAccount = account?.trim()
    const trimmedDomain = domain?.trim()
    return trimmedAccount && trimmedDomain
      ? senderAddress({
          account: trimmedAccount,
          domain: trimmedDomain,
          name: name?.trim() || null,
        })
      : null
  }

  private save(
    packageId: string,
    { smtp }: ReturnType<ServiceEmail['spec']>['_TYPE'],
  ) {
    if (smtp.selection === 'disabled') {
      return this.api.rpc.smtp.unassign({ packageId })
    }
    const { server, ...from } = smtp.value
    return this.api.rpc.smtp.assign({ id: server, packageId, from })
  }
}
