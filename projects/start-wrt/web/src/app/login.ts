import {
  Component,
  DOCUMENT,
  inject,
  linkedSignal,
  signal,
} from '@angular/core'
import { FormsModule } from '@angular/forms'
import { Router } from '@angular/router'
import { AuthKeyService, CaWizard, CLI_ENROLL } from '@start9labs/shared'
import { TuiResponsiveDialogService } from '@taiga-ui/addon-mobile'
import {
  TuiButton,
  TuiError,
  TuiInput,
  TuiLink,
  TuiTextfield,
} from '@taiga-ui/core'
import { TuiButtonLoading } from '@taiga-ui/kit'
import { ApiService } from 'src/app/services/api/api.service'
import { AuthService } from 'src/app/services/auth.service'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import { i18nKey } from 'src/app/i18n/i18n.providers'
import { RpcError } from 'src/app/services/rpc.service'
import { MASK_AS_HTTPS } from 'src/app/utils/workspace-config'

@Component({
  template: `
    @if (showWizard) {
      <ca-wizard product="start-wrt" />
    } @else {
      <img alt="Start9" src="assets/favicon.svg" />
      <form (ngSubmit)="login()">
        <tui-textfield>
          <input
            tuiInput
            type="password"
            [placeholder]="'Enter password' | i18n"
            [disabled]="loading()"
            [ngModelOptions]="{ standalone: true }"
            [(ngModel)]="password"
          />
          <button
            tuiIconButton
            appearance="action"
            iconStart="@tui.log-in"
            [disabled]="!password().length"
            [loading]="loading()"
          >
            {{ 'Login' | i18n }}
          </button>
        </tui-textfield>
        <tui-error [error]="(error() | i18n) || null" />
        @if (rateLimited()) {
          <button tuiLink type="button" (click)="enroll()">
            {{ 'Sign in from the command line' | i18n }}
          </button>
        }
      </form>
    }
  `,
  styles: `
    :host {
      box-sizing: border-box;
      height: 100%;
      overflow-y: auto;
      padding: 1rem;
      display: grid;
      grid-template-columns: min(100%, max(70%, 40rem));
      grid-auto-rows: max-content;
      justify-content: center;
      justify-items: center;
      align-content: safe center;
      gap: 2rem;
    }

    img {
      width: 5rem;
      height: 5rem;
    }

    form {
      width: 18rem;
    }

    :host-context(body:not([tuiTheme])) {
      img {
        filter: invert(1);
      }
    }
  `,
  imports: [
    FormsModule,
    TuiButton,
    TuiTextfield,
    TuiError,
    TuiButtonLoading,
    TuiInput,
    TuiLink,
    CaWizard,
    i18nPipe,
  ],
})
export default class Login {
  private readonly auth = inject(AuthService)
  private readonly router = inject(Router)
  private readonly api = inject(ApiService)
  private readonly authKeys = inject(AuthKeyService)
  private readonly document = inject(DOCUMENT)
  private readonly dialogs = inject(TuiResponsiveDialogService)
  private readonly i18n = inject(i18nPipe)

  protected readonly showWizard =
    !inject(MASK_AS_HTTPS) &&
    this.document.location.protocol === 'http:' &&
    this.document.location.hostname !== 'localhost'

  protected readonly password = signal('')
  protected readonly loading = signal(false)
  protected readonly error = linkedSignal<string, i18nKey | null>({
    source: () => this.password(),
    computation: () => null,
  })
  protected readonly rateLimited = linkedSignal({
    source: () => this.password(),
    computation: () => false,
  })

  protected async login() {
    this.loading.set(true)
    try {
      const key = await this.authKeys.create()
      try {
        await this.api.login({
          password: this.password(),
          pubkey: key.pubkeyPem,
        })
      } catch (e) {
        await this.authKeys.rollback()
        throw e
      }
      this.signedIn()
    } catch (e) {
      this.rateLimited.set(e instanceof RpcError && e.code === 37)
      this.error.set(
        e instanceof RpcError && e.code === 7
          ? 'Password is invalid'
          : (((e as { message?: string }).message || String(e)) as i18nKey),
      )
    } finally {
      this.loading.set(false)
    }
  }

  protected enroll() {
    this.dialogs
      .open<boolean>(CLI_ENROLL, {
        label: this.i18n.transform('Enroll this browser'),
        data: {
          command: 'startwrt-cli auth key add',
          probe: () => this.api.checkEnrollment(),
        },
      })
      .subscribe(enrolled => {
        if (enrolled) this.signedIn()
      })
  }

  private signedIn() {
    this.auth.authenticated.set(true)
    this.router.navigate(['.'])
  }
}
