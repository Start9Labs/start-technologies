import { Effects } from '../Effects'
import * as T from '../types'
import { Watchable } from './Watchable'

/** The SMTP server the user assigned this service, or `null` for none. */
export class GetSmtp extends Watchable<T.SmtpValue | null> {
  protected readonly label = 'GetSmtp'

  constructor(effects: Effects) {
    super(effects)
  }

  protected fetch(callback?: () => void) {
    return this.effects.getSmtp({ callback })
  }
}
