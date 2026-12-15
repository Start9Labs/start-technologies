import { Component, computed, inject, signal } from '@angular/core'
import { toSignal } from '@angular/core/rxjs-interop'
import {
  AbstractControl,
  NonNullableFormBuilder,
  ReactiveFormsModule,
  ValidationErrors,
  Validators,
} from '@angular/forms'
import { tuiMarkControlAsTouchedAndValidate } from '@taiga-ui/cdk'
import {
  TuiButton,
  TuiDialogContext,
  TuiError,
  TuiIcon,
  TuiInput,
  TuiLabel,
  TuiLink,
  TuiTextfield,
  TuiTitle,
} from '@taiga-ui/core'
import { TuiButtonLoading, TuiPassword } from '@taiga-ui/kit'
import { TuiForm, TuiHeader } from '@taiga-ui/layout'
import { injectContext, PolymorpheusComponent } from '@taiga-ui/polymorpheus'
import { provideHelp } from 'src/app/help/help'
import { ModalHelp } from 'src/app/help/modal-help'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import {
  fill,
  provideTranslatedValidationErrors,
} from 'src/app/i18n/validation-errors'
import { ActionService } from 'src/app/services/action.service'
import {
  AccessPointCandidate,
  ApiService,
} from 'src/app/services/api/api.service'
import { RpcError } from 'src/app/services/rpc.service'

export interface AdoptData {
  candidate: AccessPointCandidate
  /** Saved configurations: names of access points out of contact. */
  saved: string[]
}

function nameCharacters({ value }: AbstractControl): ValidationErrors | null {
  if (/[A-Z]/.test(value)) return { uppercase: true }
  if (/[^a-z0-9-]/.test(value)) return { characters: true }
  return null
}

@Component({
  template: `
    <form tuiForm="m" [formGroup]="form" (submit.prevent)="adopt()">
      <header tuiHeader>
        <hgroup tuiTitle>
          <h2 [id]="context.id">{{ 'Adopt Access Point' | i18n }}</h2>
          <p>
            {{ candidate.model || candidate.address }}
            @if (candidate.lanMac) {
              · {{ 'MAC' | i18n }} {{ candidate.lanMac }}
            }
            · {{ candidate.version }}
          </p>
        </hgroup>
      </header>
      <tui-textfield>
        <label tuiLabel>{{ 'Name' | i18n }}</label>
        <input
          tuiInput
          formControlName="name"
          placeholder="garage"
          autocomplete="off"
        />
      </tui-textfield>
      <tui-error formControlName="name" />
      <p class="g-secondary">
        {{
          'A short name: up to 11 lowercase letters, digits and dashes.' | i18n
        }}
      </p>
      @if (context.data.saved.length) {
        <p class="g-secondary">
          {{ 'Or take over a saved configuration:' | i18n }}
          @for (name of context.data.saved; track name) {
            <button
              tuiLink
              type="button"
              (click)="form.controls.name.setValue(name)"
            >
              {{ name }}
            </button>
          }
        </p>
      }
      <tui-textfield>
        <label tuiLabel>
          {{
            (candidate.hasSticker ? 'Sticker Wi-Fi password' : 'Adoption code')
              | i18n
          }}
        </label>
        <input
          tuiInput
          type="password"
          formControlName="secret"
          autocomplete="one-time-code"
        />
        <tui-icon tuiPassword />
      </tui-textfield>
      <tui-error formControlName="secret" />
      <p class="g-secondary">
        @if (candidate.hasSticker) {
          {{
            'The Wi-Fi password printed on the router you are adopting.' | i18n
          }}
        } @else {
          {{ 'The code shown on the router you are adopting.' | i18n }}
          {{
            'A router that was an access point before keeps the code it had then, unless it was factory reset.'
              | i18n
          }}
        }
      </p>
      <tui-error [error]="error()" />
      <footer>
        <span class="g-secondary">{{ outcome() }}</span>
        <button
          tuiButton
          appearance="flat"
          type="button"
          (click)="context.$implicit.complete()"
        >
          {{ 'Cancel' | i18n }}
        </button>
        <button tuiButton [loading]="adopting()">{{ 'Adopt' | i18n }}</button>
      </footer>
    </form>
  `,
  styles: `
    footer span {
      margin-inline-end: auto;
      align-self: center;
    }
  `,
  hostDirectives: [ModalHelp],
  providers: [
    provideHelp('/access-points/dialog'),
    provideTranslatedValidationErrors({
      required: 'Required',
      maxlength: 'Use 11 characters or fewer',
      uppercase: 'Use lowercase letters',
      characters: 'Use only letters, digits and dashes',
    }),
  ],
  imports: [
    ReactiveFormsModule,
    TuiForm,
    TuiHeader,
    TuiTitle,
    TuiTextfield,
    TuiLabel,
    TuiInput,
    TuiError,
    TuiIcon,
    TuiPassword,
    TuiButton,
    TuiButtonLoading,
    TuiLink,
    i18nPipe,
  ],
})
export class AdoptDialog {
  private readonly api = inject(ApiService)
  private readonly actions = inject(ActionService)
  private readonly i18n = inject(i18nPipe)

  protected readonly context =
    injectContext<TuiDialogContext<void, AdoptData>>()
  protected readonly candidate = this.context.data.candidate

  protected readonly form = inject(NonNullableFormBuilder).group({
    name: ['', [Validators.required, Validators.maxLength(11), nameCharacters]],
    secret: ['', Validators.required],
  })

  protected readonly name = toSignal(this.form.controls.name.valueChanges, {
    initialValue: '',
  })
  protected readonly outcome = computed(() =>
    this.context.data.saved.includes(this.name())
      ? fill(this.i18n.transform('Takes over the saved settings of {name}'), {
          name: this.name(),
        })
      : this.i18n.transform('Adopts a new access point'),
  )
  protected readonly adopting = signal(false)
  protected readonly error = signal<string | null>(null)

  async adopt() {
    tuiMarkControlAsTouchedAndValidate(this.form)
    if (this.form.invalid || this.adopting()) return
    this.adopting.set(true)
    this.error.set(null)
    try {
      const { name, secret } = this.form.getRawValue()
      const adopted = await this.actions.run(
        () =>
          this.api.accessPointAdopt({
            address: this.candidate.address,
            name,
            secret,
          }),
        {
          loading: this.i18n.transform('Adopting...'),
          success: this.i18n.transform('Access point adopted'),
          rethrow: e => e instanceof RpcError,
        },
      )
      if (adopted) this.context.completeWith()
    } catch (e) {
      const rpc = e as RpcError
      this.error.set(rpc.details || rpc.message)
    } finally {
      this.adopting.set(false)
    }
  }
}

export const ADOPT_DIALOG = new PolymorpheusComponent(AdoptDialog)
