import { i18nKey } from '@start9labs/shared'
import { T } from '@start9labs/start-core'

export const VOLUME_TYPES: Record<
  T.SharedVolumeSource['kind'],
  { icon: string; label: i18nKey }
> = {
  local: { icon: '@tui.folder', label: 'Local folder' },
  disk: { icon: '@tui.hard-drive', label: 'External drive' },
  cifs: { icon: '@tui.network', label: 'CIFS share' },
}

export const isStale = (checkedAt: string | null) =>
  !checkedAt || Date.now() - Date.parse(checkedAt) > 10 * 60 * 1000

export const VOLUME_STATUSES: Record<T.SharedVolumeAvailability, i18nKey> = {
  unknown: 'Unknown',
  available: 'Available',
  unavailable: 'Unavailable',
}

export const volumePath = (source: T.SharedVolumeSource) =>
  source.kind === 'local' ? '/' : `/${source.path.replace(/^\//, '')}`

export const targetName = ({
  name,
  source,
}: Pick<T.SharedVolume, 'name' | 'source'>) => {
  if (source.kind !== 'cifs') return name
  const { hostname, port } = source
  if (port == null) return hostname
  const host =
    hostname.includes(':') && !hostname.startsWith('[')
      ? `[${hostname}]`
      : hostname
  return `${host}:${port}`
}
