import { importLegacySmtp } from '@start9labs/start-core/util'
import type { Effects } from '@start9labs/start-core/Effects'

function recorder() {
  const calls: unknown[] = []
  const effects = {
    importSmtp: async (options: unknown) => {
      calls.push(options)
      return 'SERVER'
    },
  } as unknown as Effects
  return { calls, effects }
}

const custom = (host: string, from: string, port = '587') => ({
  selection: 'custom' as const,
  value: {
    provider: {
      selection: 'gmail',
      value: {
        host,
        from,
        username: 'me',
        password: 'secret',
        security: { selection: 'starttls' as const, value: { port } },
      },
    },
  },
})

test('a custom selection imports its flattened values and provider', async () => {
  const { calls, effects } = recorder()
  await expect(
    importLegacySmtp(effects, custom('smtp.gmail.com', 'Me <me@gmail.com>')),
  ).resolves.toBe('SERVER')
  expect(calls).toEqual([
    {
      source: {
        kind: 'value',
        value: {
          host: 'smtp.gmail.com',
          port: 587,
          from: 'Me <me@gmail.com>',
          username: 'me',
          password: 'secret',
          security: 'starttls',
        },
        provider: 'gmail',
        name: null,
      },
      from: null,
    },
  ])
})

test('the system selection assigns the legacy server with its custom from', async () => {
  const { calls, effects } = recorder()
  await importLegacySmtp(effects, {
    selection: 'system',
    value: { customFrom: 'App <app@example.com>' },
  })
  expect(calls).toEqual([
    { source: { kind: 'legacySystem' }, from: 'App <app@example.com>' },
  ])
})

test('disabled, missing and incomplete selections close the window', async () => {
  for (const selection of [
    { selection: 'disabled' as const, value: {} },
    null,
    custom('', ''),
    custom('smtp.example.com', 'sender@example.com', ''),
    custom('smtp.example.com', 'sender@example.com', '65536'),
  ]) {
    const { calls, effects } = recorder()
    await importLegacySmtp(effects, selection)
    expect(calls).toEqual([{ source: { kind: 'none' }, from: null }])
  }
})

test('keepWindow leaves the window open for a later import', async () => {
  const { calls, effects } = recorder()
  await expect(
    importLegacySmtp(
      effects,
      { selection: 'disabled', value: {} },
      { keepWindow: true },
    ),
  ).resolves.toBeNull()
  expect(calls).toEqual([])
})
