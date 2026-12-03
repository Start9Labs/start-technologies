import type { SmtpSelection } from '../actions/input/inputSpecConstants'
import { Effects } from '../Effects'

/**
 * Moves a selection stored by the deprecated `smtpInputSpec` into the server's SMTP servers,
 * assigning the result to this service. Call from the `up` migration of the first version that
 * declares `smtp: true`. A retry returns the current assignment's id or `null`.
 *
 * `disabled` closes the import window, unless `keepWindow` leaves it open for a later
 * `effects.importSmtp` from settings the service reads itself.
 */
export async function importLegacySmtp(
  effects: Effects,
  selection: SmtpSelection | null | undefined,
  options: { from?: string | null; keepWindow?: boolean } = {},
): Promise<string | null> {
  if (selection?.selection === 'system') {
    return effects.importSmtp({
      source: { kind: 'legacySystem' },
      from: selection.value.customFrom || options.from || null,
    })
  }
  if (selection?.selection === 'custom') {
    const { selection: provider, value } = selection.value.provider
    const port = Number(value.security.value.port)
    if (
      value.host &&
      value.from &&
      Number.isInteger(port) &&
      port > 0 &&
      port <= 65535
    ) {
      return effects.importSmtp({
        source: {
          kind: 'value',
          value: {
            host: value.host,
            port,
            from: value.from,
            username: value.username,
            password: value.password || null,
            security: value.security.selection,
          },
          provider: provider === 'other' ? null : provider,
          name: null,
        },
        from: options.from || null,
      })
    }
  }
  if (options.keepWindow) return null
  return effects.importSmtp({ source: { kind: 'none' }, from: null })
}
