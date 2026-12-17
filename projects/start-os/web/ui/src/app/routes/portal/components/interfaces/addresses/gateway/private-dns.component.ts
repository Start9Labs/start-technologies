import { Component, computed, inject, signal } from '@angular/core'
import { ErrorService, i18nPipe } from '@start9labs/shared'
import { T, utils } from '@start9labs/start-core'
import { TuiButton, TuiDialogContext, TuiIcon, TuiLoader } from '@taiga-ui/core'
import { TuiButtonLoading } from '@taiga-ui/kit'
import { injectContext, PolymorpheusComponent } from '@taiga-ui/polymorpheus'
import { PatchDB } from 'patch-db-client'
import { firstValueFrom } from 'rxjs'
import { TableComponent } from 'src/app/routes/portal/components/table.component'
import { ApiService } from 'src/app/services/api/embassy-api.service'
import { DataModel } from 'src/app/services/patch-db/data-model'
import { toAuthorityName } from 'src/app/utils/acme'
import { DnsGateway } from './domain-validation.component'

export type PrivateDnsValidationData = {
  gateway: DnsGateway
  fqdn: string
  // The domain's ACME authority, which validates it over the internet.
  acme: T.AcmeProvider | null
  initialResults?: {
    configured: boolean
    acme: T.PrivateAcmeChecks | null
  }
}

/**
 * Whether an authority can validate a private domain: its certificate has
 * life left, or public DNS names the WAN IP of a gateway that forwards the
 * challenge port.
 */
export function privateAcmePass(
  checks: T.PrivateAcmeChecks | null,
  gateways: Record<string, T.NetworkInterfaceInfo>,
): boolean {
  if (!checks) return false
  if (!checks.challenge) return true
  return Object.entries(checks.challenge).some(([id, res]) => {
    const wanIp = gateways[id]?.ipInfo?.wanIp
    return !!wanIp && checks.dns.ipv4 === wanIp && !!res.port?.openExternally
  })
}

@Component({
  selector: 'private-dns-validation',
  template: `
    @let gatewayName =
      context.data.gateway.name || context.data.gateway.ipInfo.name;
    @let internalIp = lanIp || ('Error' | i18n);

    <h2>{{ 'DNS Server Config' | i18n }}</h2>
    @if (isWireguard) {
      <p>
        {{ 'Gateway' | i18n }} "{{ gatewayName }}"
        {{ 'must be configured to use' | i18n }}
        {{ internalIp }}
        ({{ 'the address of this server on the tunnel' | i18n }})
        {{ 'as its DNS server' | i18n }}.
        {{
          'In StartTunnel, set the DNS for this subnet to this server.' | i18n
        }}
        {{ 'Or enable DNS Injection for this device on the gateway.' | i18n }}
      </p>
    } @else {
      <p>
        {{ 'Gateway' | i18n }} "{{ gatewayName }}"
        {{ 'must be configured to use' | i18n }}
        {{ internalIp }}
        ({{ 'the LAN IP address of this server' | i18n }})
        {{ 'as its DNS server' | i18n }}.
      </p>
    }

    <div class="desktop">
      <table [appTable]="[null, 'Gateway', 'DNS Server', null]">
        <tr>
          <td class="status">
            @if (loading()) {
              <tui-loader size="s" />
            } @else if (pass() === true) {
              <tui-icon class="g-positive" icon="@tui.check" />
            } @else if (pass() === false) {
              <tui-icon class="g-negative" icon="@tui.x" />
            } @else {
              <tui-icon class="g-secondary" icon="@tui.minus" />
            }
          </td>
          <td>{{ gatewayName }}</td>
          <td>{{ internalIp }}</td>
          <td>
            <button
              tuiButton
              size="s"
              [loading]="loading()"
              (click)="testDns()"
            >
              {{ 'Test' | i18n }}
            </button>
          </td>
        </tr>
      </table>
    </div>
    <div class="mobile">
      <div class="card">
        <div class="card-status">
          @if (loading()) {
            <tui-loader size="s" />
          } @else if (pass() === true) {
            <tui-icon class="g-positive" icon="@tui.check" />
          } @else if (pass() === false) {
            <tui-icon class="g-negative" icon="@tui.x" />
          } @else {
            <tui-icon class="g-secondary" icon="@tui.minus" />
          }
        </div>
        <div class="card-fields">
          <div class="field">
            <span class="field-label">{{ 'Gateway' | i18n }}</span>
            <span>{{ gatewayName }}</span>
          </div>
          <div class="field">
            <span class="field-label">{{ 'DNS Server' | i18n }}</span>
            <span>{{ internalIp }}</span>
          </div>
        </div>
        <button tuiButton size="s" [loading]="loading()" (click)="testDns()">
          {{ 'Test' | i18n }}
        </button>
      </div>
    </div>

    @if (context.data.acme; as acme) {
      <h2>{{ 'Certificate Authority Access' | i18n }}</h2>
      <p>
        {{ authorityName(acme) }}
        {{
          'validates this domain over the internet. Its public DNS record must point to the WAN IP of one of your gateways, and that gateway must forward port 443 to this server.'
            | i18n
        }}
      </p>
      <p class="acme-result">
        @if (acmeLoading()) {
          <tui-loader size="s" />
        } @else if (acmePass() === true) {
          <tui-icon class="g-positive" icon="@tui.check" />
        } @else if (acmePass() === false) {
          <tui-icon class="g-negative" icon="@tui.x" />
        } @else {
          <tui-icon class="g-secondary" icon="@tui.minus" />
        }
        <button
          tuiButton
          size="s"
          [loading]="acmeLoading()"
          (click)="testAcme(acme)"
        >
          {{ 'Test' | i18n }}
        </button>
      </p>
    }

    @if (!isManualMode) {
      <footer class="g-buttons padding-top">
        <button
          tuiButton
          appearance="flat"
          [disabled]="allPass()"
          (click)="context.completeWith()"
        >
          {{ 'Later' | i18n }}
        </button>
        <button
          tuiButton
          [disabled]="!allPass()"
          (click)="context.completeWith()"
        >
          {{ 'Done' | i18n }}
        </button>
      </footer>
    }
  `,
  styles: `
    h2 {
      margin: 2rem 0 0 0;
    }

    p {
      margin-top: 0.5rem;
    }

    tui-icon {
      font-size: 1rem;
      vertical-align: text-bottom;
    }

    .status {
      width: 3.2rem;
    }

    .acme-result {
      display: flex;
      align-items: center;
      gap: 1rem;
    }

    .padding-top {
      padding-top: 2rem;
    }

    td:last-child {
      text-align: end;
    }

    footer {
      margin-top: 1.5rem;
    }

    .mobile {
      display: none;
    }

    .card {
      display: flex;
      align-items: center;
      gap: 1rem;
      padding: 1rem;
      border: 1px solid var(--tui-border-normal);
      border-radius: var(--tui-radius-l);
      margin-top: 1rem;
    }

    .card-status {
      flex-shrink: 0;
      width: 1.5rem;
      text-align: center;
    }

    .card-fields {
      flex: 1;
      min-width: 0;
    }

    .field {
      display: flex;
      gap: 0.5rem;
    }

    .field-label {
      color: var(--tui-text-secondary);
      font: var(--tui-typography-body-s);

      &::after {
        content: ':';
      }
    }

    :host-context(tui-root._mobile) {
      .desktop {
        display: none;
      }

      .mobile {
        display: block;
      }
    }
  `,
  imports: [
    TuiButton,
    i18nPipe,
    TableComponent,
    TuiButtonLoading,
    TuiIcon,
    TuiLoader,
  ],
})
export class PrivateDnsValidationComponent {
  private readonly errorService = inject(ErrorService)
  private readonly api = inject(ApiService)
  private readonly patch = inject<PatchDB<DataModel>>(PatchDB)

  readonly context =
    injectContext<TuiDialogContext<void, PrivateDnsValidationData>>()

  get lanIp() {
    return this.context.data.gateway.ipInfo.subnets
      .map(s => utils.IpNet.parse(s))
      .find(s => s.isIpv4())?.address
  }

  get isWireguard(): boolean {
    return this.context.data.gateway.ipInfo.deviceType === 'wireguard'
  }

  readonly loading = signal(false)
  readonly pass = signal<boolean | undefined>(undefined)

  readonly acmeLoading = signal(false)
  readonly acmePass = signal<boolean | undefined>(undefined)
  readonly allPass = computed(
    () =>
      this.pass() === true &&
      (!this.context.data.acme || this.acmePass() === true),
  )

  readonly isManualMode = !this.context.data.initialResults

  readonly authorityName = toAuthorityName

  constructor() {
    const initial = this.context.data.initialResults
    if (initial) {
      this.pass.set(initial.configured)
      if (this.context.data.acme) {
        this.setAcmePass(initial.acme)
      }
    }
  }

  async testAcme(acme: T.AcmeProvider) {
    this.acmeLoading.set(true)

    try {
      this.setAcmePass(
        await this.api.rpc.net.acme.checkPrivateDomain({
          fqdn: this.context.data.fqdn,
          acme,
        }),
      )
    } catch (e) {
      this.errorService.handleError(e)
    } finally {
      this.acmeLoading.set(false)
    }
  }

  private async setAcmePass(checks: T.PrivateAcmeChecks | null) {
    const network = await firstValueFrom(
      this.patch.watch$('serverInfo', 'network'),
    )
    this.acmePass.set(privateAcmePass(checks, network.gateways))
  }

  async testDns() {
    this.loading.set(true)

    try {
      const result = await this.api.rpc.net.gateway.checkDns({
        gateway: this.context.data.gateway.id,
        fqdn: this.context.data.fqdn,
      })

      this.pass.set(result)
    } catch (e: any) {
      this.errorService.handleError(e)
    } finally {
      this.loading.set(false)
    }
  }
}

export const PRIVATE_DNS_VALIDATION = new PolymorpheusComponent(
  PrivateDnsValidationComponent,
)
