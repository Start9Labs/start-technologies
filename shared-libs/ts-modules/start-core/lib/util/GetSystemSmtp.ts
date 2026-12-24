import { Effects } from '../Effects'
import * as T from '../types'
import { Watchable } from './Watchable'

/** @deprecated Declare `smtp: true` in the manifest and read {@link GetSmtp}. */
export class GetSystemSmtp extends Watchable<T.SmtpValue | null> {
  protected readonly label = 'GetSystemSmtp'

  constructor(effects: Effects) {
    super(effects)
  }

  protected fetch(callback?: () => void) {
    return this.effects.getSystemSmtp({ callback })
  }
}
