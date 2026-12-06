import { systemSmtpSpec } from '../actions/input/inputSpecConstants'
import type { Effects } from '../Effects'

test('the legacy SMTP form preserves a flat SES host and sender', async () => {
  const { validator } = await systemSmtpSpec.build({
    effects: {} as Effects,
    prefill: null,
  })
  const settings = {
    provider: {
      selection: 'ses',
      value: {
        host: 'email-smtp.eu-west-1.amazonaws.com',
        security: { selection: 'starttls', value: { port: '587' } },
        from: 'News <news@example.com>',
        username: 'me',
        password: null,
      },
    },
  }
  expect(validator.parse(settings)).toEqual(settings)
})
