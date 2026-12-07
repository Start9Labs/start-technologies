import * as fs from 'node:fs'
import { ExtendedVersion } from '@start9labs/start-core/exver'
import * as T from '@start9labs/start-core/types'
import { Dependencies } from '../dependencies'
import { buildManifest, setupManifest } from '../manifest/setupManifest'
import { VersionGraph } from '../version/VersionGraph'
import { IMPOSSIBLE, VersionInfo } from '../version/VersionInfo'

let previewEnabled = false

jest.mock('node:fs', () => {
  const actual = jest.requireActual<typeof import('node:fs')>('node:fs')
  return {
    ...actual,
    existsSync: (path: fs.PathLike) =>
      String(path).endsWith('.startos-preview')
        ? previewEnabled
        : actual.existsSync(path),
  }
})

function store(initial: string | null) {
  let version = initial
  const effects = {
    getDataVersion: async () => version,
    setDataVersion: async ({ version: v }: { version: string | null }) => {
      version = v
      return null
    },
  } as unknown as T.Effects
  return { effects, read: () => version }
}

function withPreviewMarker<R>(enabled: boolean, fn: () => R): R {
  const previous = previewEnabled
  previewEnabled = enabled
  try {
    return fn()
  } finally {
    previewEnabled = previous
  }
}

describe('preview build version suffix', () => {
  test('appends -pre to downstream version across version shapes when the preview marker exists', () => {
    const cases = [
      [
        VersionInfo.of<'1.2.3:4'>({
          version: '1.2.3:4',
          releaseNotes: '',
          migrations: { up: async () => {}, down: IMPOSSIBLE },
        }),
        '1.2.3:4-pre',
      ],
      [
        VersionInfo.of<'26.0.0-rc.1:0'>({
          version: '26.0.0-rc.1:0',
          releaseNotes: '',
          migrations: { up: async () => {}, down: IMPOSSIBLE },
        }),
        '26.0.0-rc.1:0-pre',
      ],
      [
        VersionInfo.of<'1.0.0-pre:0'>({
          version: '1.0.0-pre:0',
          releaseNotes: '',
          migrations: { up: async () => {}, down: IMPOSSIBLE },
        }),
        '1.0.0-pre:0-pre',
      ],
      [
        VersionInfo.of<'#knots:29.3:2'>({
          version: '#knots:29.3:2',
          releaseNotes: '',
          migrations: { up: async () => {}, down: IMPOSSIBLE },
        }),
        '#knots:29.3:2-pre',
      ],
      [
        VersionInfo.of<'1.2.3:4-pre'>({
          version: '1.2.3:4-pre',
          releaseNotes: '',
          migrations: { up: async () => {}, down: IMPOSSIBLE },
        }),
        '1.2.3:4-pre',
      ],
      [
        VersionInfo.of<'1.2.3:4-beta.1'>({
          version: '1.2.3:4-beta.1',
          releaseNotes: '',
          migrations: { up: async () => {}, down: IMPOSSIBLE },
        }),
        '1.2.3:4-beta.1-pre',
      ],
    ] as const

    for (const [current, expected] of cases) {
      const graph = withPreviewMarker(true, () =>
        VersionGraph.of({ current, other: [] }),
      )
      expect(graph.current.options.version).toBe(expected)
      expect(graph.currentVersion().toString()).toBe(expected)
    }
  })

  test('leaves version unchanged without the preview marker', () => {
    const graph = withPreviewMarker(false, () =>
      VersionGraph.of({
        current: VersionInfo.of<'1.2.3:4'>({
          version: '1.2.3:4',
          releaseNotes: '',
          migrations: { up: async () => {}, down: IMPOSSIBLE },
        }),
        other: [],
      }),
    )
    expect(graph.current.options.version).toBe('1.2.3:4')
  })

  test('buildManifest aligns version and migration ranges while preserving satisfies', () => {
    const versionGraph = withPreviewMarker(true, () =>
      VersionGraph.of({
        current: VersionInfo.of<'#knots:29.3:2'>({
          version: '#knots:29.3:2',
          releaseNotes: 'Preview notes',
          migrations: { up: async () => {}, down: IMPOSSIBLE },
        }).satisfies('29.3:2'),
        other: [],
      }),
    )
    const manifest = buildManifest({
      versionGraph,
      manifest: setupManifest({
        id: 'example',
        title: 'Example',
        license: 'MIT',
        packageRepo: 'https://example.com/pkg',
        upstreamRepo: 'https://example.com/upstream',
        marketingUrl: 'https://example.com',
        donationUrl: null,
        description: { short: 'Short', long: 'Long' },
        volumes: ['main'],
        images: {},
      }),
      dependencies: Dependencies.of(),
      i18n: { defaultLang: 'en_US' },
    })

    expect(manifest.version).toBe('#knots:29.3:2-pre')
    expect(manifest.canMigrateFrom).toBe('<=#knots:29.3:2-pre')
    expect(manifest.canMigrateTo).toBe('=#knots:29.3:2-pre')
    expect(manifest.satisfies).toEqual(['29.3:2'])
  })

  test('preview install, shutdown with down: IMPOSSIBLE, and upgrade to final release', async () => {
    const previewUps: string[] = []
    const releaseUps: string[] = []

    const prevVersion = VersionInfo.of<'1.2.3:3'>({
      version: '1.2.3:3',
      releaseNotes: '',
      migrations: { up: async () => {}, down: IMPOSSIBLE },
    })

    const previewGraph = withPreviewMarker(true, () =>
      VersionGraph.of({
        current: VersionInfo.of<'1.2.3:4'>({
          version: '1.2.3:4',
          releaseNotes: '',
          migrations: {
            up: async () => {
              previewUps.push('1.2.3:4-pre')
            },
            down: IMPOSSIBLE,
          },
        }),
        other: [prevVersion],
      }),
    )

    const releaseGraph = withPreviewMarker(false, () =>
      VersionGraph.of({
        current: VersionInfo.of<'1.2.3:4'>({
          version: '1.2.3:4',
          releaseNotes: '',
          migrations: {
            up: async () => {
              releaseUps.push('1.2.3:4')
            },
            down: IMPOSSIBLE,
          },
        }),
        other: [prevVersion],
      }),
    )

    const fresh = store(null)
    await previewGraph.init(fresh.effects)
    expect(fresh.read()).toBe('1.2.3:4-pre')

    await previewGraph.uninit(
      fresh.effects,
      ExtendedVersion.parse('1.2.3:4-pre'),
    )
    expect(fresh.read()).toBe('1.2.3:4-pre')

    expect(
      ExtendedVersion.parse(fresh.read()!).satisfies(
        releaseGraph.canMigrateFrom(),
      ),
    ).toBe(true)
    await releaseGraph.init(fresh.effects)
    expect(releaseUps).toEqual(['1.2.3:4'])
    expect(fresh.read()).toBe('1.2.3:4')

    const upgraded = store('1.2.3:3')
    await previewGraph.init(upgraded.effects)
    expect(previewUps).toEqual(['1.2.3:4-pre'])
    expect(upgraded.read()).toBe('1.2.3:4-pre')
  })
})
