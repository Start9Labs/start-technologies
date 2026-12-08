import { ExtendedVersion } from '@start9labs/start-core/exver'
import * as T from '@start9labs/start-core/types'
import { VersionGraph } from '../version/VersionGraph'
import { IMPOSSIBLE, VersionInfo } from '../version/VersionInfo'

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

describe('VersionGraph preview (-pre) support', () => {
  test('canMigrateFrom and canMigrateTo include <v>-pre without widening allowed ranges', () => {
    const allowed = VersionGraph.of({
      current: VersionInfo.of<'1.2.3:4'>({
        version: '1.2.3:4',
        releaseNotes: '',
        migrations: { up: async () => {}, down: async () => {} },
      }),
      other: [],
    })
    expect(allowed.canMigrateFrom().toString()).toBe('<=1.2.3:4')
    expect(allowed.canMigrateTo().toString()).toBe('<=1.2.3:4')

    const locked = VersionGraph.of({
      current: VersionInfo.of<'1.2.3:4'>({
        version: '1.2.3:4',
        releaseNotes: '',
        migrations: { up: IMPOSSIBLE, down: IMPOSSIBLE },
      }),
      other: [],
    })
    expect(locked.canMigrateFrom().toString()).toBe('=1.2.3:4-pre || =1.2.3:4')
    expect(locked.canMigrateTo().toString()).toBe('=1.2.3:4-pre || =1.2.3:4')
    expect(
      ExtendedVersion.parse('1.2.3:4-pre').satisfies(locked.canMigrateFrom()),
    ).toBe(true)
    expect(
      ExtendedVersion.parse('1.2.3:3').satisfies(locked.canMigrateFrom()),
    ).toBe(false)
  })

  test('supports upstream prereleases and flavors', () => {
    for (const [current, pre] of [
      [
        VersionInfo.of<'26.0.0-rc.1:0'>({
          version: '26.0.0-rc.1:0',
          releaseNotes: '',
          migrations: { up: IMPOSSIBLE, down: IMPOSSIBLE },
        }),
        '26.0.0-rc.1:0-pre',
      ],
      [
        VersionInfo.of<'1.0.0-pre:0'>({
          version: '1.0.0-pre:0',
          releaseNotes: '',
          migrations: { up: IMPOSSIBLE, down: IMPOSSIBLE },
        }),
        '1.0.0-pre:0-pre',
      ],
      [
        VersionInfo.of<'#knots:29.3:2'>({
          version: '#knots:29.3:2',
          releaseNotes: '',
          migrations: { up: IMPOSSIBLE, down: IMPOSSIBLE },
        }),
        '#knots:29.3:2-pre',
      ],
    ] as const) {
      const graph = VersionGraph.of({ current, other: [] })
      expect(ExtendedVersion.parse(pre).satisfies(graph.canMigrateFrom())).toBe(
        true,
      )
      expect(ExtendedVersion.parse(pre).satisfies(graph.canMigrateTo())).toBe(
        true,
      )
    }
  })

  test('preview shutdown with down: IMPOSSIBLE and upgrade to final release do not re-run up', async () => {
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
      other: [
        VersionInfo.of<'1.2.3:3'>({
          version: '1.2.3:3',
          releaseNotes: '',
          migrations: { up: async () => {}, down: IMPOSSIBLE },
        }),
      ],
    })

    const { effects, read } = store('1.2.3:3')
    await graph.init(effects)
    expect(ups).toEqual(['1.2.3:4'])
    expect(read()).toBe('1.2.3:4')

    // StartOS sends manifest.version (1.2.3:4-pre) on shutdown
    await graph.uninit(effects, ExtendedVersion.parse('1.2.3:4-pre'))
    expect(read()).toBe('1.2.3:4')

    // Next start or upgrade to final 1.2.3:4 must not re-run up
    await graph.init(effects)
    expect(ups).toEqual(['1.2.3:4'])
    expect(read()).toBe('1.2.3:4')
  })

  test('preview install with up and down IMPOSSIBLE shuts down and updates cleanly', async () => {
    const graph = VersionGraph.of({
      current: VersionInfo.of<'1.0.0:0'>({
        version: '1.0.0:0',
        releaseNotes: '',
        migrations: { up: IMPOSSIBLE, down: IMPOSSIBLE },
      }),
      other: [],
    })

    const { effects, read } = store(null)
    await graph.init(effects)
    expect(read()).toBe('1.0.0:0')

    await graph.uninit(effects, ExtendedVersion.parse('1.0.0:0-pre'))
    expect(read()).toBe('1.0.0:0')

    await graph.init(effects)
    expect(read()).toBe('1.0.0:0')

    // If a downgrade handoff left 1.0.0:0-pre on disk, init settles it to 1.0.0:0
    const handoff = store('1.0.0:0-pre')
    await graph.init(handoff.effects)
    expect(handoff.read()).toBe('1.0.0:0')
  })

  test('downgrading from <v>-pre runs down migration rather than skipping through gap range', async () => {
    const downs: string[] = []
    const graph = VersionGraph.of({
      current: VersionInfo.of<'1.2.3:4'>({
        version: '1.2.3:4',
        releaseNotes: '',
        migrations: {
          up: async () => {},
          down: async () => {
            downs.push('1.2.3:4')
          },
        },
      }),
      other: [
        VersionInfo.of<'1.2.3:3'>({
          version: '1.2.3:3',
          releaseNotes: '',
          migrations: { up: async () => {}, down: IMPOSSIBLE },
        }),
      ],
    })

    const { effects, read } = store('1.2.3:4-pre')
    await graph.uninit(effects, ExtendedVersion.parse('1.2.3:3'))
    expect(downs).toEqual(['1.2.3:4'])
    expect(read()).toBe('1.2.3:3')
  })

  test('historical version <v>-pre upgrades to newer current without re-running <v> up', async () => {
    const ups: string[] = []
    const graph = VersionGraph.of({
      current: VersionInfo.of<'1.2.3:5'>({
        version: '1.2.3:5',
        releaseNotes: '',
        migrations: {
          up: async () => {
            ups.push('1.2.3:5')
          },
          down: IMPOSSIBLE,
        },
      }),
      other: [
        VersionInfo.of<'1.2.3:4'>({
          version: '1.2.3:4',
          releaseNotes: '',
          migrations: {
            up: async () => {
              ups.push('1.2.3:4')
            },
            down: IMPOSSIBLE,
          },
        }),
      ],
    })

    const { effects, read } = store('1.2.3:4-pre')
    await graph.init(effects)
    expect(ups).toEqual(['1.2.3:5'])
    expect(read()).toBe('1.2.3:5')
  })

  test('an explicit <v>-pre entry in other keeps its declared migration', async () => {
    const ups: string[] = []
    const graph = VersionGraph.of({
      current: VersionInfo.of<'1.2.3:4'>({
        version: '1.2.3:4',
        releaseNotes: '',
        migrations: {
          up: async () => {
            ups.push('from-explicit-pre')
          },
          down: IMPOSSIBLE,
        },
      }),
      other: [
        VersionInfo.of<'1.2.3:4-pre'>({
          version: '1.2.3:4-pre',
          releaseNotes: '',
          migrations: { up: async () => {}, down: IMPOSSIBLE },
        }),
      ],
    })

    const { effects, read } = store('1.2.3:4-pre')
    await graph.init(effects)
    expect(ups).toEqual(['from-explicit-pre'])
    expect(read()).toBe('1.2.3:4')
  })

  test('flavor switch composes cleanly with <v>-pre', async () => {
    const events: string[] = []
    const knots = VersionGraph.of({
      current: VersionInfo.of<'#knots:29.3:2'>({
        version: '#knots:29.3:2',
        releaseNotes: '',
        migrations: {
          up: IMPOSSIBLE,
          down: IMPOSSIBLE,
          other: {
            '^29': {
              up: async () => {
                events.push('core->knots')
              },
              down: async () => {
                events.push('knots->core')
              },
            },
          },
        },
      }),
      other: [],
    })

    const { effects, read } = store('#knots:29.3:2-pre')
    await knots.uninit(effects, ExtendedVersion.parse('29.3:2'))
    expect(events).toEqual(['knots->core'])
    expect(read()).toBe('29.3:2')
  })

  test('canMigrateFrom and canMigrateTo cover reachable historical <v>-pre boundaries', () => {
    const graph = VersionGraph.of({
      current: VersionInfo.of<'1.2.3:5'>({
        version: '1.2.3:5',
        releaseNotes: '',
        migrations: { up: async () => {}, down: async () => {} },
      }),
      other: [
        VersionInfo.of<'1.2.3:4'>({
          version: '1.2.3:4',
          releaseNotes: '',
          migrations: { up: IMPOSSIBLE, down: IMPOSSIBLE },
        }),
      ],
    })

    expect(
      ExtendedVersion.parse('1.2.3:4-pre').satisfies(graph.canMigrateFrom()),
    ).toBe(true)
    expect(
      ExtendedVersion.parse('1.2.3:4-pre').satisfies(graph.canMigrateTo()),
    ).toBe(true)
    expect(
      ExtendedVersion.parse('1.2.3:3').satisfies(graph.canMigrateFrom()),
    ).toBe(false)
    expect(
      ExtendedVersion.parse('1.2.3:3').satisfies(graph.canMigrateTo()),
    ).toBe(false)
  })

  test('authored downstream prereleases do not synthesize a higher-sorting preview', async () => {
    const graph = VersionGraph.of({
      current: VersionInfo.of<'1.2.3:4-beta.1'>({
        version: '1.2.3:4-beta.1',
        releaseNotes: '',
        migrations: { up: IMPOSSIBLE, down: IMPOSSIBLE },
      }),
      other: [],
    })

    expect(graph.canMigrateFrom().toString()).toBe('=1.2.3:4-beta.1')
    expect(graph.canMigrateTo().toString()).toBe('=1.2.3:4-beta.1')

    const { effects } = store('1.2.3:4-beta.1-pre')
    await expect(graph.init(effects)).rejects.toThrow('no migration path')
  })

  test('upgrading older data through preview, shutting down, and promoting runs up once', async () => {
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
    await graph.uninit(effects, ExtendedVersion.parse('1.2.3:4-pre'))
    expect(read()).toBe('1.2.3:4')
    await graph.init(effects)
    expect(ups).toEqual(['1.2.3:4'])
    expect(read()).toBe('1.2.3:4')
  })
})
