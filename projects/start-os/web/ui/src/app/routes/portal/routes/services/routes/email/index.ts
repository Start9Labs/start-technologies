import { Component, inject, input, viewChild } from '@angular/core'
import {
  takeUntilDestroyed,
  toObservable,
  toSignal,
} from '@angular/core/rxjs-interop'
import { Router } from '@angular/router'
import { DocsLinkDirective, i18nPipe, TaskService } from '@start9labs/shared'
import { ISB, T } from '@start9labs/start-core'
import { TuiButton, TuiTitle } from '@taiga-ui/core'
import { TuiHeader } from '@taiga-ui/layout'
import { PatchDB } from 'patch-db-client'
import {
  combineLatest,
  distinctUntilChanged,
  EMPTY,
  filter,
  map,
  switchMap,
} from 'rxjs'

import { FormComponent } from 'src/app/routes/portal/components/form.component'
import { senderAddress } from 'src/app/routes/portal/routes/system/routes/smtp/sender'
import { SMTP_LINK } from 'src/app/routes/portal/routes/system/system.const'
import { ApiService } from 'src/app/services/api/embassy-api.service'
import { DataModel } from 'src/app/services/patch-db/data-model'
import { configBuilderToSpec } from 'src/app/utils/configBuilderToSpec'
import { getManifest } from 'src/app/utils/get-package-data'

const NEW_SERVER = '__new__'
const DOMAIN =
  '^(?=.{1,253}$)(?:[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?\\.)+[a-zA-Z]{2,63}$'
const ACCOUNT =
  "^[a-zA-Z0-9!#$%&'*+/=?^_`{|}~-]+(?:\\.[a-zA-Z0-9!#$%&'*+/=?^_`{|}~-]+)*$"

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
        @for (form of [config]; track form.key) {
          <app-form
            #appForm
            [spec]="form.spec"
            [value]="form.value"
            [buttons]="form.buttons"
          >
            @if (preview(appForm.form.value); as address) {
              <p class="preview">
                {{ 'Recipients see' | i18n }}
                <b>{{ address }}</b>
              </p>
            }
          </app-form>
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

    app-form {
      --app-form-footer-gap: 2rem;
      position: relative;
      display: block;
    }

    .preview {
      position: absolute;
      inset-inline: 0;
      margin: 0;
      transform: translateY(-2.25rem);
      color: var(--tui-text-secondary);
      overflow-wrap: anywhere;

      b {
        color: var(--tui-text-primary);
      }
    }
  `,
  host: { class: 'g-subpage' },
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
  private readonly router = inject(Router)

  public readonly pkgId = input.required<string>()

  private readonly form = viewChild(FormComponent)

  constructor() {
    toObservable(this.form)
      .pipe(
        switchMap(form => form?.form.valueChanges ?? EMPTY),
        filter(
          value =>
            (value as { smtp?: { value?: { server?: string } } }).smtp?.value
              ?.server === NEW_SERVER,
        ),
        takeUntilDestroyed(),
      )
      .subscribe(() => this.router.navigate(SMTP_LINK))
  }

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
              servers: Object.fromEntries(
                Object.entries(servers).map(([id, { name }]) => [id, name]),
              ),
              id: assigned?.[0] ?? null,
              from: assigned?.[1].assignments[pkgId]?.from ?? null,
            }
          }),
        ),
      ),
      distinctUntilChanged((a, b) => JSON.stringify(a) === JSON.stringify(b)),
      switchMap(async ({ pkgId, title, servers, id, from }) => {
        const spec = this.spec(servers, title)
        return {
          key: JSON.stringify([pkgId, servers, id, from]),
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

  private spec(servers: Record<string, string>, title: string) {
    const values: Record<string, string> = {
      ...servers,
      [NEW_SERVER]: this.i18n.transform('New SMTP server'),
    }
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
                default: Object.keys(servers)[0] ?? '',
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
                patterns: [
                  {
                    regex: DOMAIN,
                    description: this.i18n.transform('Must be a valid domain'),
                  },
                ],
              }),
              account: ISB.Value.text({
                name: this.i18n.transform('From account'),
                description: this.i18n.transform(
                  'The part of the address before the @, such as `no-reply` in `no-reply@example.com`.',
                ),
                required: true,
                default: null,
                placeholder: 'no-reply',
                patterns: [
                  {
                    regex: ACCOUNT,
                    description: this.i18n.transform(
                      'Must be a valid account name',
                    ),
                  },
                ],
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

  /** The address the form describes, once its parts are valid. */
  protected preview(value: unknown) {
    const from = this.sender(value)
    return from && senderAddress(from)
  }

  private sender(value: unknown): T.SmtpSender | null {
    const { smtp } = value as {
      smtp?: { selection: string; value: Record<string, string | null> }
    }
    if (smtp?.selection !== 'enabled') return null
    const domain = smtp.value['domain']?.trim() ?? ''
    const account = smtp.value['account']?.trim() ?? ''
    return new RegExp(DOMAIN).test(domain) && new RegExp(ACCOUNT).test(account)
      ? { name: smtp.value['name']?.trim() || null, account, domain }
      : null
  }

  private async save(packageId: string, value: unknown) {
    const { smtp } = value as {
      smtp: { selection: string; value: { server: string } }
    }
    const from = this.sender(value)
    if (smtp.selection === 'enabled' && from) {
      await this.api.rpc.smtp.assign({
        id: smtp.value.server,
        packageId,
        from,
      })
    } else {
      await this.api.rpc.smtp.unassign({ packageId })
    }
  }
}
