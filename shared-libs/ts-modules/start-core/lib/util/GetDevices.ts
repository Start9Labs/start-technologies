import { Effects } from '../Effects'
import { GrantedDevice } from '../osBindings'
import { Watchable } from './Watchable'

/** Reactive device grants, including whether each granted device is connected. */
export class GetDevices extends Watchable<GrantedDevice[]> {
  protected readonly label = 'GetDevices'

  protected fetch(callback?: () => void): Promise<GrantedDevice[]> {
    return this.effects.getDevices({ callback })
  }
}

export function getDevices(effects: Effects): GetDevices {
  return new GetDevices(effects)
}
