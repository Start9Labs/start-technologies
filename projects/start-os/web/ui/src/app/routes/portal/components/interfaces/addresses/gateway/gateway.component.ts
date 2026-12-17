import { Component, computed, inject, input } from '@angular/core'
import {
  DialogService,
  i18nKey,
  i18nPipe,
  TaskService,
} from '@start9labs/shared'
import { ISB, T, utils } from '@start9labs/start-core'
import { TuiButton, TuiIcon } from '@taiga-ui/core'
import { PatchDB } from 'patch-db-client'
import { firstValueFrom } from 'rxjs'
import {
  FormComponent,
  FormNote,
} from 'src/app/routes/portal/components/form.component'
import { PlaceholderComponent } from 'src/app/routes/portal/components/placeholder.component'
import { TableComponent } from 'src/app/routes/portal/components/table.component'
import { ApiService } from 'src/app/services/api/embassy-api.service'
import { FormDialogService } from 'src/app/services/form-dialog.service'
import { DataModel } from 'src/app/services/patch-db/data-model'
import { certProviderOptions, isAcmeProvider } from 'src/app/utils/acme'
import { configBuilderToSpec } from 'src/app/utils/configBuilderToSpec'
import {
  GatewayAddressGroup,
  MappedServiceInterface,
} from '../../interface.service'
import { DomainHealthService } from './domain-health.service'
import { DOMAIN_TYPE_PICKER, DomainType } from './domain-type-picker.component'
import { GatewayItemComponent } from './item.component'

const KEEP_PROVIDER = ''

@Component({
  selector: 'section[gatewayGroup]',
  template: `
    <header>
      @switch (gatewayGroup().deviceType) {
        @case ('ethernet') {
          <tui-icon icon="@tui.ethernet-port" />
        }
        @case ('wireless') {
          <tui-icon icon="@tui.wifi" />
        }
        @case ('wireguard') {
          <tui-icon icon="@tui.shield" />
        }
      }
      {{ gatewayGroup().gatewayName }}
      <button
        tuiButton
        iconStart="@tui.plus"
        [style.margin-inline-start]="'auto'"
        (click)="openDomainTypePicker()"
      >
        {{ 'Add Domain' | i18n }}
      </button>
    </header>
    <table [appTable]="header()">
      @for (address of gatewayGroup().addresses; track $index) {
        <tr
          [address]="address"
          [showCert]="showCert()"
          [packageId]="packageId()"
          [value]="value()"
          [gatewayId]="gatewayGroup().gatewayId"
        ></tr>
      } @empty {
        <tr>
          <td [attr.colspan]="header().length">
            <app-placeholder icon="@tui.list-x">
              {{ 'No addresses' | i18n }}
            </app-placeholder>
          </td>
        </tr>
      }
    </table>
  `,
  styles: `
    :host ::ng-deep {
      th:first-child {
        width: 5rem;
      }
    }

    @media (max-width: 450px) {
      header button {
        font-size: 0;
        gap: 0;
      }
    }
  `,
  host: { class: 'g-card' },
  imports: [
    TuiButton,
    TuiIcon,
    TableComponent,
    PlaceholderComponent,
    i18nPipe,
    GatewayItemComponent,
  ],
})
export class GatewayComponent {
  private readonly patch = inject<PatchDB<DataModel>>(PatchDB)
  private readonly formDialog = inject(FormDialogService)
  private readonly dialog = inject(DialogService)
  private readonly tasks = inject(TaskService)
  private readonly api = inject(ApiService)
  private readonly i18n = inject(i18nPipe)
  private readonly domainHealth = inject(DomainHealthService)

  readonly gatewayGroup = input.required<GatewayAddressGroup>()
  readonly packageId = input('')
  readonly value = input<MappedServiceInterface | undefined>()

  readonly showCert = computed(
    () =>
      this.value()?.gatewayGroups.some(g =>
        g.addresses.some(a => a.certificate !== '-'),
      ) ?? false,
  )

  readonly header = computed<Array<i18nKey | null>>(() => [
    null,
    'Access',
    'Type',
    ...(this.showCert() ? ['Certificate provider' as const] : []),
    'Transport',
    'URL',
    null,
  ])

  readonly count = computed(() => this.gatewayGroup().addresses[0]?.count ?? 1)

  openDomainTypePicker() {
    this.dialog
      .openComponent<DomainType>(DOMAIN_TYPE_PICKER, {
        label: 'Add Domain',
        size: 'l',
      })
      .subscribe(type => {
        if (type === 'public') {
          this.addPublicDomain()
        } else if (type === 'private') {
          this.addPrivateDomain()
        }
      })
  }

  async addPrivateDomain() {
    const iface = this.value()
    const network = await firstValueFrom(
      this.patch.watch$('serverInfo', 'network'),
    )

    const addSpec = ISB.InputSpec.of({
      fqdn: ISB.Value.text({
        name: this.i18n.transform('Domain'),
        description: this.i18n.transform(
          'Enter a fully qualified domain name. Since the domain is for private use, it can be any domain you want, even one you do not control.',
        ),
        required: true,
        default: null,
        patterns: [utils.Patterns.domain],
      }).map(f => f.toLowerCase()),
      ...(iface?.anyAddSsl
        ? {
            certProvider: this.certProviderSpec(network, KEEP_PROVIDER, {
              [KEEP_PROVIDER]: this.i18n.transform(
                'Keep the current provider (Root CA for a new domain)',
              )!,
            }),
          }
        : {}),
    })

    this.formDialog.open(FormComponent, {
      label: 'New private domain',
      size: 's',
      data: {
        spec: await configBuilderToSpec(addSpec),
        note: this.getSharedHostNote(),
        buttons: [
          {
            text: this.i18n.transform('Save')!,
            handler: async (input: typeof addSpec._TYPE) =>
              this.savePrivateDomain(input.fqdn, input.certProvider),
          },
        ],
      },
    })
  }

  async addPublicDomain() {
    const iface = this.value()
    if (!iface) return

    const network = await firstValueFrom(
      this.patch.watch$('serverInfo', 'network'),
    )

    const addSpec = ISB.InputSpec.of({
      fqdn: ISB.Value.text({
        name: this.i18n.transform('Domain'),
        description: this.i18n.transform(
          'Enter a fully qualified domain name. For example, if you control domain.com, you could enter domain.com or subdomain.domain.com or another.subdomain.domain.com.',
        ),
        required: true,
        default: null,
        patterns: [utils.Patterns.domain],
      }).map(f => f.toLowerCase()),
      ...(iface.anyAddSsl
        ? {
            certProvider: this.certProviderSpec(
              network,
              Object.keys(network.acme)[0] || 'local',
            ),
          }
        : {}),
    })

    this.formDialog.open(FormComponent, {
      label: 'Add public domain',
      size: 's',
      data: {
        spec: await configBuilderToSpec(addSpec),
        note: this.getSharedHostNote(),
        buttons: [
          {
            text: this.i18n.transform('Save')!,
            handler: (input: typeof addSpec._TYPE) =>
              this.savePublicDomain(input.fqdn, input.certProvider),
          },
        ],
      },
    })
  }

  private async savePrivateDomain(
    fqdn: string,
    selected: string = KEEP_PROVIDER,
  ): Promise<boolean> {
    // An omitted provider keeps the one the name already has.
    const certProvider = selected === KEEP_PROVIDER ? undefined : selected
    const iface = this.value()
    const gatewayId = this.gatewayGroup().gatewayId

    return this.tasks.run(async () => {
      const res = this.packageId()
        ? await this.api.rpc.package.host.address.domain.private.add({
            fqdn,
            gateway: gatewayId,
            certProvider,
            package: this.packageId(),
            host: iface?.addressInfo.hostId || '',
          })
        : await this.api.rpc.server.host.address.domain.private.add({
            fqdn,
            gateway: gatewayId,
            certProvider,
          })

      const hostname = utils.interfaceDomainName(iface?.addressInfo, fqdn)
      await this.domainHealth.checkPrivateDomain(
        gatewayId,
        hostname,
        isAcmeProvider(res.certProvider) ? res.certProvider : null,
        hostname === fqdn ? res : undefined,
      )
    }, 'Saving')
  }

  private getSharedHostNote(): FormNote | undefined {
    const names = this.value()?.sharedHostNames
    if (!names?.length) return undefined

    return {
      text: this.i18n.transform(
        'Domain will also apply to the following interfaces:',
      )!,
      items: names,
    }
  }

  private certProviderSpec(
    network: T.NetworkInfo,
    defaultProvider: string,
    extra: Record<string, string> = {},
  ) {
    return ISB.Value.select({
      name: this.i18n.transform('Certificate provider'),
      description: this.i18n.transform(
        'Select who issues the SSL/TLS certificates for this domain: the root CA of this server, a Certificate Authority, or certificates you imported',
      ),
      values: { ...extra, ...certProviderOptions(network) },
      default: defaultProvider,
    })
  }

  private async savePublicDomain(
    fqdn: string,
    certProvider?: T.CertProvider,
  ): Promise<boolean> {
    const iface = this.value()
    const gatewayId = this.gatewayGroup().gatewayId
    const params = {
      fqdn,
      gateway: gatewayId,
      certProvider,
      internalPort: iface?.addressInfo.internalPort || 80,
    }

    return this.tasks.run(async () => {
      // Watch the service across the add request: if it is down for any of it
      // (restarted by the change, or already stopped), nothing was listening, so
      // the backend's port/firewall probes say nothing (see DomainHealthService).
      const watch = this.domainHealth.watchServiceStatus(this.packageId())
      try {
        let res
        if (this.packageId()) {
          res = await this.api.rpc.package.host.address.domain.public.add({
            ...params,
            package: this.packageId(),
            host: iface?.addressInfo.hostId || '',
          })
        } else {
          res = await this.api.rpc.server.host.address.domain.public.add(params)
        }

        const hostname = utils.interfaceDomainName(iface?.addressInfo, fqdn)
        await this.domainHealth.checkPublicDomain(
          hostname,
          gatewayId,
          hostname === fqdn ? res : res.port.port,
          this.count(),
          {
            packageId: this.packageId(),
            addSsl: iface?.addSsl ?? false,
            acme:
              iface?.addSsl && certProvider && isAcmeProvider(certProvider)
                ? certProvider
                : null,
            watch,
          },
        )
      } finally {
        watch.stop()
      }
    }, 'Saving')
  }
}
