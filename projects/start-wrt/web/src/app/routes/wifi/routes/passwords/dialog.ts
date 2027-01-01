import { Component, computed, inject, signal } from '@angular/core'
import { toSignal } from '@angular/core/rxjs-interop'
import {
  NonNullableFormBuilder,
  ReactiveFormsModule,
  Validators,
} from '@angular/forms'
import { RouterLink } from '@angular/router'
import { tuiMarkControlAsTouchedAndValidate } from '@taiga-ui/cdk'
import {
  TuiAppearance,
  TuiButton,
  TuiDataList,
  TuiDialogContext,
  TuiError,
  TuiIcon,
  TuiInput,
  TuiNotification,
  TuiTextfield,
  tuiTextfieldOptionsProvider,
} from '@taiga-ui/core'
import { TuiChevron, TuiPassword, TuiSelect } from '@taiga-ui/kit'
import { TuiForm } from '@taiga-ui/layout'
import { injectContext, PolymorpheusComponent } from '@taiga-ui/polymorpheus'
import { provideHelp } from 'src/app/help/help'
import { ModalHelp } from 'src/app/help/modal-help'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import {
  ApiService,
  type ProfileId,
  type WifiPassword,
} from 'src/app/services/api/api.service'
import {
  DEFAULT_PROFILE_NAME,
  resolveWifiPasswordProfile,
  type WifiPasswordEntry,
} from './entry'

interface WifiPasswordDialogData {
  profiles: ProfileId[]
  entry?: WifiPasswordEntry
}

@Component({
  template: `
    <form tuiForm="m" [formGroup]="form" (submit.prevent)="save()">
      <tui-textfield>
        <label tuiLabel>{{ 'Label' | i18n }}</label>
        <input
          tuiInput
          [placeholder]="'Name for this Wi-Fi network' | i18n"
          formControlName="label"
        />
      </tui-textfield>
      <tui-error formControlName="label" />
      <tui-textfield>
        <label tuiLabel>{{ 'Password' | i18n }}</label>
        <input tuiInput formControlName="password" type="password" />
        <tui-icon tuiPassword />
        <button
          tuiIconButton
          type="button"
          iconStart="@tui.refresh-cw"
          size="s"
          (click)="generatePassword()"
        >
          {{ 'Generate' | i18n }}
        </button>
      </tui-textfield>
      <tui-error formControlName="password" />
      @if (passwordChanged()) {
        <div tuiNotification appearance="info">
          {{
            'Changing this password may briefly disconnect all Wi-Fi devices. Devices using the old password must reconnect with the new one.'
              | i18n
          }}
        </div>
      }
      <tui-textfield tuiChevron>
        <label tuiLabel>{{ 'Security Profile' | i18n }}</label>
        <input tuiSelect formControlName="profile" />
        <tui-data-list *tuiDropdown>
          <tui-opt-group>
            <button tuiOption [value]="defaultProfileName">
              {{ defaultProfileName | i18n }}
            </button>
            @for (item of profiles; track item.vlan_tag) {
              <button tuiOption [value]="item.fullname">
                {{ item.fullname }}
              </button>
            }
          </tui-opt-group>
          <tui-opt-group>
            <a
              tuiOption
              tuiAppearance="action"
              routerLink="profiles"
              iconStart="@tui.user-lock"
              (click)="context.$implicit.complete()"
            >
              {{ 'Manage profiles' | i18n }}
            </a>
          </tui-opt-group>
        </tui-data-list>
      </tui-textfield>
      <tui-error formControlName="profile" />
      @if (profileChanged()) {
        <div tuiNotification appearance="info">
          {{
            'Moving this password to another profile briefly disconnects all Wi-Fi devices. Devices using it reconnect on the new profile.'
              | i18n
          }}
        </div>
      }
      <footer>
        <button
          tuiButton
          type="button"
          appearance="flat"
          (click)="context.$implicit.complete()"
        >
          {{ 'Cancel' | i18n }}
        </button>
        <button tuiButton>{{ 'Save' | i18n }}</button>
      </footer>
    </form>
  `,
  hostDirectives: [ModalHelp],
  providers: [
    provideHelp('/wifi/passwords/dialog'),
    tuiTextfieldOptionsProvider({ cleaner: signal(false) }),
  ],
  imports: [
    ReactiveFormsModule,
    TuiForm,
    TuiTextfield,
    TuiError,
    TuiButton,
    TuiInput,
    TuiIcon,
    TuiPassword,
    TuiSelect,
    TuiChevron,
    TuiNotification,
    TuiDataList,
    TuiAppearance,
    RouterLink,
    i18nPipe,
  ],
})
class AddWifiPassword {
  protected readonly context =
    injectContext<TuiDialogContext<WifiPassword, WifiPasswordDialogData>>()

  private readonly api = inject(ApiService)
  private readonly entry = this.context.data.entry
  protected readonly defaultProfileName = DEFAULT_PROFILE_NAME
  protected readonly profiles = this.context.data.profiles

  protected readonly form = inject(NonNullableFormBuilder).group({
    label: [this.entry?.label ?? '', Validators.required],
    password: [
      this.entry?.password ?? '',
      [Validators.required, Validators.minLength(8)],
    ],
    profile: [this.entry?.profileName ?? '', Validators.required],
  })

  private readonly password = toSignal(
    this.form.controls.password.valueChanges,
    { initialValue: this.form.controls.password.value },
  )

  private readonly profileName = toSignal(
    this.form.controls.profile.valueChanges,
    { initialValue: this.form.controls.profile.value },
  )

  private readonly selectedProfile = computed(() =>
    resolveWifiPasswordProfile(this.profileName(), this.profiles, this.entry),
  )

  protected readonly passwordChanged = computed(
    () => !!this.entry && this.password() !== this.entry.password,
  )

  protected readonly profileChanged = computed(
    () =>
      !!this.entry &&
      !this.passwordChanged() &&
      this.selectedProfile() !== this.entry.profile,
  )

  constructor() {
    if (!this.entry) {
      this.api.wifiGeneratePassword().then(password => {
        this.form.controls.password.setValue(password)
      })
    }
  }

  protected async generatePassword(): Promise<void> {
    this.form.controls.password.setValue(await this.api.wifiGeneratePassword())
  }

  protected save(): void {
    tuiMarkControlAsTouchedAndValidate(this.form)

    if (this.form.valid) {
      const { label, password } = this.form.getRawValue()
      this.context.completeWith({
        label,
        password,
        profile: this.selectedProfile(),
      })
    }
  }
}

export const ADD_WIFI_PASSWORD = new PolymorpheusComponent(AddWifiPassword)
