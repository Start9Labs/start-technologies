import {
  DeviceFromApi,
  PublishedPortFromApi,
  SecurityProfile,
} from 'src/app/services/api/api.service'

/** Labels of the ports published on a profile's devices. */
export function publishedPortsOf(
  profile: SecurityProfile,
  profiles: readonly SecurityProfile[],
  devices: readonly DeviceFromApi[],
  ports: readonly PublishedPortFromApi[],
): string[] {
  const fallback = profiles.find(p => p.owns_lan)?.fullname
  const macs = new Set(
    devices
      .filter(d => (d.security_profile || fallback) === profile.fullname)
      .map(d => d.mac?.toUpperCase()),
  )
  return ports
    .filter(p => macs.has(p.device_mac.toUpperCase()))
    .map(p => p.label)
}
