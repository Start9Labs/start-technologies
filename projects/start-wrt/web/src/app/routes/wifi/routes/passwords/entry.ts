import type { ProfileId, WifiPassword } from 'src/app/services/api/api.service'

export const DEFAULT_PROFILE_NAME = 'Admin'

export interface WifiPasswordEntry extends WifiPassword {
  profileName: string
}

export function wifiPasswordEntry(password: WifiPassword): WifiPasswordEntry {
  return {
    ...password,
    profileName: password.profile?.fullname ?? DEFAULT_PROFILE_NAME,
  }
}

// The Admin label represents both tagged and default assignments.
export function resolveWifiPasswordProfile(
  name: string,
  profiles: readonly ProfileId[],
  entry?: WifiPasswordEntry,
): ProfileId | null {
  if (entry && name === entry.profileName) return entry.profile
  return profiles.find(profile => profile.fullname === name) ?? null
}
