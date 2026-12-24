import { WA_IS_MOBILE } from '@ng-web-apis/platform'
import { Component, inject } from '@angular/core'
import { FormsModule, NgModel } from '@angular/forms'
import { Router, RouterLink } from '@angular/router'
import { MarkdownPipe, SafeLinksDirective } from '@start9labs/shared'
import { IST } from '@start9labs/start-core'
import { TuiDataList, TuiIcon, TuiInput } from '@taiga-ui/core'
import { NgDompurifyPipe } from '@taiga-ui/dompurify'
import {
  TuiChevron,
  TuiFluidTypography,
  tuiFluidTypographyOptionsProvider,
  TuiSelect,
  TuiTooltip,
} from '@taiga-ui/kit'

import { Control } from './control'
import { HintPipe } from '../pipes/hint.pipe'

@Component({
  selector: 'form-select',
  template: `
    <tui-textfield
      tuiChevron
      [tuiTextfieldCleaner]="false"
      [stringify]="stringify"
      [disabledItemHandler]="disabledItemHandler"
      [invalid]="control.invalid()"
      (tuiActiveZoneChange)="!$event && control.onTouched()"
    >
      @if (spec.name) {
        <label tuiLabel>{{ spec.name }} *</label>
      }
      @if (mobile) {
        <select
          #select="ngModel"
          tuiSelect
          data-bwignore
          data-1p-ignore
          data-lpignore="true"
          [disabled]="disabled"
          [readonly]="readOnly"
          [placeholder]="spec.name"
          [items]="items"
          [ngModel]="value"
          (ngModelChange)="onNativeChange($event, select)"
        ></select>
      } @else {
        <input
          tuiSelect
          data-bwignore
          data-1p-ignore
          data-lpignore="true"
          [disabled]="disabled"
          [readonly]="readOnly"
          [placeholder]="spec.name"
          [(ngModel)]="value"
        />
      }
      @if (!mobile) {
        <tui-data-list *tuiDropdown>
          @for (item of items; track item) {
            @if (item.startsWith('~')) {
              <a
                tuiOption
                iconEnd="@tui.arrow-right"
                tuiFluidTypography
                [disabled]="disabledItemHandler(item)"
                [routerLink]="item.slice(1)"
              >
                {{ stringify(item) }}
              </a>
            } @else {
              <button
                tuiOption
                tuiFluidTypography
                [disabled]="disabledItemHandler(item)"
                [style.white-space]="'nowrap'"
                [value]="item"
              >
                {{ stringify(item) }}
              </button>
            }
          }
        </tui-data-list>
      }
      @if (spec | hint; as hint) {
        <tui-icon [tuiTooltip]="tooltip">
          <ng-template #tooltip>
            <div
              class="g-markdown"
              safeLinks
              [innerHTML]="hint | markdown | dompurify"
            ></div>
          </ng-template>
        </tui-icon>
      }
    </tui-textfield>
  `,
  providers: [tuiFluidTypographyOptionsProvider({ max: 1 })],
  imports: [
    MarkdownPipe,
    NgDompurifyPipe,
    SafeLinksDirective,
    FormsModule,
    RouterLink,
    TuiInput,
    TuiSelect,
    TuiDataList,
    TuiFluidTypography,
    TuiIcon,
    TuiTooltip,
    HintPipe,
    TuiChevron,
  ],
})
export class FormSelectComponent extends Control<IST.ValueSpecSelect, string> {
  private readonly router = inject(Router)
  protected readonly mobile = inject(WA_IS_MOBILE)
  protected readonly items = Object.keys(this.spec.values)
  protected readonly stringify = (item: string) => this.spec.values[item] ?? ''
  protected readonly disabledItemHandler = (item: string) =>
    Array.isArray(this.spec.disabled) && this.spec.disabled.includes(item)

  get disabled(): boolean {
    return typeof this.spec.disabled === 'string'
  }

  protected onNativeChange(item: string | null, select: NgModel) {
    if (item?.startsWith('~')) {
      select.control.setValue(this.value, { emitViewToModelChange: false })
      void this.router.navigate([item.slice(1)])
    } else {
      this.value = item
    }
  }
}
