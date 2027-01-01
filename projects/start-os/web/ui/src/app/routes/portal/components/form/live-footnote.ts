import { InjectionToken } from '@angular/core'

/** HTML shown under a field, by control path; the provider escapes any user text. */
export const FORM_LIVE_FOOTNOTE = new InjectionToken<
  (path: readonly string[]) => string | null
>('FORM_LIVE_FOOTNOTE')
