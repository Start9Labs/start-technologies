import { ExtendedVersion } from '@start9labs/start-core/exver'
import { VersionGraph } from '../version/VersionGraph'
import { IMPOSSIBLE, VersionInfo } from '../version/VersionInfo'

function store(initial: string | null) {
  let stored = initial
  return {
    effects: {
      getDataVersion: async () => stored,
      setDataVersion: async ({ version }: { version: string | null }) => {
        stored = version
      },
    } as any,
    read: () => stored,
  }
}

describe('VersionGraph preview (-pre) support', () => {
  test('previewPackageVersion suffixes plain downstream revisions and preserves upstream prereleases and flavors', () => {
    for (const [version, expected] of [
      ['1.2.3:4', '1.2.3:4-pre'],
      ['26.0.0-rc.1:0', '26.0.0-rc.1:0-pre'],
      ['1.0.0-pre:0', '1.0.0-pre:0-pre'],
      ['#knots:29.3:2', '#knots:29.3:2-pre'],
    ] as const) {
      const graph = VersionGraph.of({
        current: VersionInfo.of({
          version,
          releaseNotes: '',
          migrations: { up: IMPOSSIBLE, down: IMPOSSIBLE },
        }),
        other: [],
      })
      const preview = graph.previewPackageVersion()
      expect(preview).toBe(expected)
      expect(
        ExtendedVersion.parse(preview!).compareForSort(
          ExtendedVersion.parse(version),
        ),
      ).toBeLessThan(0)
    }
  })

  test('previewPackageVersion returns null for authored downstream prereleases and explicit <v>-pre declarations', () => {
    const authoredDownstreamPre = VersionGraph.of({
      current: VersionInfo.of<'1.2.3:4-beta.1'>({
        version: '1.2.3:4-beta.1',
        releaseNotes: '',
        migrations: { up: IMPOSSIBLE, down: IMPOSSIBLE },
      }),
      other: [],
    })
    expect(authoredDownstreamPre.previewPackageVersion()).toBeNull()

    const explicitCurrentPre = VersionGraph.of({
      current: VersionInfo.of<'1.2.3:4-pre'>({
        version: '1.2.3:4-pre',
        releaseNotes: '',
        migrations: { up: IMPOSSIBLE, down: IMPOSSIBLE },
      }),
      other: [],
    })
    expect(explicitCurrentPre.previewPackageVersion()).toBeNull()

    const explicitOtherPre = VersionGraph.of({
      current: VersionInfo.of<'1.2.3:4'>({
        version: '1.2.3:4',
        releaseNotes: '',
        migrations: { up: async () => {}, down: IMPOSSIBLE },
      }),
      other: [
        VersionInfo.of<'1.2.3:4-pre'>({
          version: '1.2.3:4-pre',
          releaseNotes: '',
          migrations: { up: async () => {}, down: IMPOSSIBLE },
        }),
      ],
    })
    expect(explicitOtherPre.previewPackageVersion()).toBeNull()
  })

  test('canMigrateFrom and canMigrateTo stay exact and do not advertise <v>-pre when locked', () => {
    const locked = VersionGraph.of({
      current: VersionInfo.of<'1.2.3:4'>({
        version: '1.2.3:4',
        releaseNotes: '',
        migrations: { up: IMPOSSIBLE, down: IMPOSSIBLE },
      }),
      other: [],
    })
    expect(locked.canMigrateFrom().toString()).toBe('=1.2.3:4')
    expect(locked.canMigrateTo().toString()).toBe('=1.2.3:4')
  })

  test('a separately authored 1.2.3:4-pre stored on disk still runs 1.2.3:4 up when not listed in other', async () => {
    const ups: string[] = []
    const graph = VersionGraph.of({
      current: VersionInfo.of<'1.2.3:4'>({
        version: '1.2.3:4',
        releaseNotes: '',
        migrations: {
          up: async () => {
            ups.push('1.2.3:4')
          },
          down: IMPOSSIBLE,
        },
      }),
      other: [],
    })

    const { effects, read } = store('1.2.3:4-pre')
    await graph.init(effects)
    expect(ups).toEqual(['1.2.3:4'])
    expect(read()).toBe('1.2.3:4')
  })

  test('upgrading older data through preview, shutting down at dataVersion, and promoting runs up once', async () => {
    const ups: string[] = []
    const graph = VersionGraph.of({
      current: VersionInfo.of<'1.2.3:4'>({
        version: '1.2.3:4',
        releaseNotes: '',
        migrations: {
          up: async () => {
            ups.push('1.2.3:4')
          },
          down: IMPOSSIBLE,
        },
      }),
      other: [],
    })

    const { effects, read } = store('1.2.3:3')
    await graph.init(effects)
    expect(read()).toBe('1.2.3:4')
    await graph.uninit(effects, ExtendedVersion.parse('1.2.3:4'))
    expect(read()).toBe('1.2.3:4')
    await graph.init(effects)
    expect(ups).toEqual(['1.2.3:4'])
    expect(read()).toBe('1.2.3:4')
  })
})
