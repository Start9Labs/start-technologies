import { NgTemplateOutlet } from '@angular/common'
import { Component, inject, Input, OnInit } from '@angular/core'
import { FormGroup, ReactiveFormsModule } from '@angular/forms'
import { RouterModule } from '@angular/router'
import { IST, T } from '@start9labs/start-core'
import {
  tuiMarkControlAsTouchedAndValidate,
  TuiValueChanges,
} from '@taiga-ui/cdk'
import { TuiButton, TuiDialogContext, TuiNotification } from '@taiga-ui/core'
import { TuiConfirmService } from '@taiga-ui/kit'
import { injectContext } from '@taiga-ui/polymorpheus'
import { Operation } from 'fast-json-patch'
import { FormGroupComponent } from 'src/app/routes/portal/components/form/containers/group.component'
import { InvalidService } from 'src/app/routes/portal/components/form/containers/control.directive'
import { FormService, trim } from 'src/app/services/form.service'

export interface ActionButton<T> {
  text: string
  /** May destroy the form before native button activation. */
  handler?: (value: T) => Promise<boolean | void> | void
  link?: string
  appearance?: string
}

export interface FormNote {
  text: string
  items?: string[]
  appearance?: string
  top?: boolean
}

export interface FormContext<Value> {
  spec: IST.InputSpec
  buttons: ActionButton<Value>[]
  /** Missing initial fields use the specification's defaults. */
  value?: T.DeepPartial<Value>
  operations?: Operation[]
  note?: FormNote
}

@Component({
  selector: 'app-form',
  template: `
    <form
      [formGroup]="form"
      (submit.capture.prevent)="(0)"
      (reset.capture.prevent.stop)="onReset()"
      (tuiValueChanges)="markAsDirty()"
    >
      @if (note?.top) {
        <ng-container [ngTemplateOutlet]="noteTemplate" />
      }
      <form-group [spec]="spec" />
      @if (note && !note.top) {
        <ng-container [ngTemplateOutlet]="noteTemplate" />
      }
      <footer>
        <ng-content />
        @for (button of buttons; track $index) {
          @if (button.handler) {
            <button
              tuiButton
              [appearance]="
                button.appearance || ($last ? 'primary' : 'flat-grayscale')
              "
              [type]="$last ? 'submit' : 'button'"
              (click.prevent)="onClick(button.handler)"
            >
              {{ button.text }}
            </button>
          } @else {
            <a
              tuiButton
              appearance="flat-grayscale"
              [routerLink]="button.link"
              (click)="close()"
            >
              {{ button.text }}
            </a>
          }
        }
      </footer>
    </form>
    <ng-template #noteTemplate>
      @if (note; as note) {
        <div
          tuiNotification
          class="note"
          [class._top]="note.top"
          [appearance]="note.appearance || 'warning'"
        >
          {{ note.text }}
          @if (note.items?.length) {
            <ul>
              @for (item of note.items; track $index) {
                <li>{{ item }}</li>
              }
            </ul>
          }
        </div>
      }
    </ng-template>
  `,
  host: { '[class._dialog]': '!!context' },
  styles: `
    .note {
      margin-top: 1rem;

      &._top {
        margin: 0 0 1rem;
      }
    }

    .note ul {
      margin: 0.25rem 0 0;
      padding-inline-start: 1.5rem;
      list-style: disc;
    }

    footer {
      display: flex;
      justify-content: flex-end;
      padding: 1rem 0;
      margin-block-start: 1rem;
      gap: 1rem;
    }

    :host(._dialog) footer {
      position: sticky;
      bottom: 0;
      z-index: 10;
      margin: 1rem -1px -1rem;
      background: var(--tui-background-elevation-1);
      box-shadow: inset 0 1px var(--tui-background-neutral-1);
    }
  `,
  imports: [
    NgTemplateOutlet,
    ReactiveFormsModule,
    RouterModule,
    TuiValueChanges,
    TuiButton,
    TuiNotification,
    FormGroupComponent,
  ],
  providers: [InvalidService],
})
export class FormComponent<
  Value extends Record<string, any>,
> implements OnInit {
  private readonly confirm = inject(TuiConfirmService, { optional: true })
  private readonly formService = inject(FormService)
  private readonly invalidService = inject(InvalidService)
  protected readonly context = injectContext<
    TuiDialogContext<void, FormContext<Value>>
  >({ optional: true })

  @Input() spec = this.context?.data.spec || {}
  @Input() buttons = this.context?.data.buttons || []
  @Input() operations = this.context?.data.operations || []
  @Input() value: FormContext<Value>['value'] = this.context?.data.value
  @Input() note = this.context?.data.note

  form = new FormGroup({})
  private opening: Record<string, unknown> = {}

  ngOnInit() {
    this.form = this.formService.createForm(this.spec, this.value)
    this.process(this.operations)
    this.opening = this.form.getRawValue()
  }

  onReset() {
    this.form = this.formService.createForm(
      this.spec,
      this.formService.getResetValue(this.spec, this.opening),
    )
    tuiMarkControlAsTouchedAndValidate(this.form)
    this.markAsDirty()
  }

  async onClick(handler: Required<ActionButton<Value>>['handler']) {
    trim(this.form)
    tuiMarkControlAsTouchedAndValidate(this.form)
    this.invalidService.scrollIntoView()

    if (this.form.valid && (await handler(this.form.value as Value))) {
      this.close()
    }
  }

  markAsDirty() {
    this.confirm?.markAsDirty()
  }

  close() {
    this.context?.$implicit.complete()
  }

  private process(operations: Operation[]) {
    operations.forEach(operation => {
      const path = operation.path.substring(1).split('/')
      const [field = ''] = path
      if (this.spec[field]?.type === 'acknowledgement') return
      const control = this.form.get(path)

      if (!control || !control.parent) return

      if (operation.op === 'add' || operation.op === 'replace') {
        control.markAsDirty()
        control.markAsTouched()
        control.setValue(operation.value)
      }

      control.parent.markAsDirty()
      control.parent.markAsTouched()
    })
  }
}
